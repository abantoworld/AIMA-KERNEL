#[path = "../../AIMA-1.0.0-RC1/src/afpm/entry.rs"]
pub mod entry;

use crate::common::{portable_ctz64, Pfn};
use crate::error::{AimaError, AimaResult};
pub use entry::{
    AfpmFrameEntry, FrameState, MemoryZone, FRAME_FLAG_COALESCED, FRAME_FLAG_COW_SHARED,
    FRAME_FLAG_PINNED, FRAME_FLAG_ZEROED, MAX_INLINE_REFCOUNT, MAX_INLINE_SPAN,
};

/// Static #![no_std] AFPM physical frame table combining AIMA's tagged 8-byte `AfpmFrameEntry`
/// descriptors with a two-level radix bitmatrix (`l1_summary` + `leaf_free`).
/// All fields are zero-initialized in `const fn new()` so static instances reside in `.bss`.
pub struct AfpmFrameTable<const MAX_FRAMES: usize, const LEAF_WORDS: usize, const L1_WORDS: usize> {
    entries: [AfpmFrameEntry; MAX_FRAMES],
    leaf_free: [u64; LEAF_WORDS],
    l1_summary: [u64; L1_WORDS],
    reserved_floor: usize,
    free_frames: usize,
    used_frames: usize,
    quarantined_frames: usize,
    alloc_ops: u64,
    free_ops: u64,
    coalesce_ops: u64,
    split_ops: u64,
    corruption_events: u64,
}

impl<const MAX_FRAMES: usize, const LEAF_WORDS: usize, const L1_WORDS: usize>
    AfpmFrameTable<MAX_FRAMES, LEAF_WORDS, L1_WORDS>
{
    pub const fn new() -> Self {
        Self {
            entries: [AfpmFrameEntry(0); MAX_FRAMES],
            leaf_free: [0; LEAF_WORDS],
            l1_summary: [0; L1_WORDS],
            reserved_floor: 0,
            free_frames: 0,
            used_frames: 0,
            quarantined_frames: 0,
            alloc_ops: 0,
            free_ops: 0,
            coalesce_ops: 0,
            split_ops: 0,
            corruption_events: 0,
        }
    }

    #[inline]
    fn set_free_bit(&mut self, idx: usize) {
        let w = idx / 64;
        let b = idx % 64;
        self.leaf_free[w] |= 1u64 << b;
        self.l1_summary[w / 64] |= 1u64 << (w % 64);
    }

    #[inline]
    fn clear_free_bit(&mut self, idx: usize) {
        let w = idx / 64;
        let b = idx % 64;
        self.leaf_free[w] &= !(1u64 << b);
        if self.leaf_free[w] == 0 {
            self.l1_summary[w / 64] &= !(1u64 << (w % 64));
        }
    }

    #[inline]
    fn rebuild_l1_summary(&mut self) {
        for l1 in 0..L1_WORDS {
            let mut summary = 0u64;
            let base = l1 * 64;
            for bit in 0..64 {
                let w = base + bit;
                if w >= LEAF_WORDS {
                    break;
                }
                if self.leaf_free[w] != 0 {
                    summary |= 1u64 << bit;
                }
            }
            self.l1_summary[l1] = summary;
        }
    }

    pub fn init_reserved_low(&mut self, reserved_floor: usize) {
        let floor = reserved_floor.min(MAX_FRAMES);
        self.reserved_floor = floor;
        self.used_frames = 0;
        self.quarantined_frames = 0;
        self.free_frames = MAX_FRAMES.saturating_sub(floor);
        self.alloc_ops = 0;
        self.free_ops = 0;
        self.coalesce_ops = 0;
        self.split_ops = 0;
        self.corruption_events = 0;

        for w in 0..LEAF_WORDS {
            self.leaf_free[w] = 0;
        }
        for l in 0..L1_WORDS {
            self.l1_summary[l] = 0;
        }

        for pfn in 0..floor {
            self.entries[pfn] = AfpmFrameEntry::encode(
                pfn as u64,
                FrameState::Reserved,
                MemoryZone::LowDma,
                0,
                1,
                0,
                0,
            );
        }

        for pfn in floor..MAX_FRAMES {
            self.entries[pfn] = AfpmFrameEntry::encode(
                pfn as u64,
                FrameState::FreeHead,
                MemoryZone::Standard,
                0,
                1,
                0,
                0,
            );
            self.set_free_bit(pfn);
        }
    }

    pub fn assign_frame_node(&mut self, idx: usize, node_id: u8) {
        if idx >= MAX_FRAMES {
            return;
        }
        let cur = self.entries[idx];
        let zone = if idx < 4096 {
            MemoryZone::LowDma
        } else {
            MemoryZone::Standard
        };
        self.entries[idx] = AfpmFrameEntry::encode(
            idx as u64,
            cur.state(),
            zone,
            node_id & 0x3F,
            cur.span_or_offset(),
            cur.inline_refcount(),
            cur.flags(),
        );
    }

    #[inline]
    pub fn is_free(&self, idx: usize) -> bool {
        if idx >= MAX_FRAMES {
            return false;
        }
        (self.leaf_free[idx / 64] & (1u64 << (idx % 64))) != 0
    }

    #[inline]
    pub fn node_owner(&self, idx: usize) -> u8 {
        if idx < MAX_FRAMES {
            self.entries[idx].node_id()
        } else {
            0
        }
    }

    #[inline]
    pub fn entry(&self, idx: usize) -> Option<AfpmFrameEntry> {
        if idx < MAX_FRAMES {
            Some(self.entries[idx])
        } else {
            None
        }
    }

    #[inline]
    pub fn used_total_frames(&self) -> usize {
        self.reserved_floor + self.used_frames
    }

    #[inline]
    pub fn free_frames_count(&self) -> usize {
        self.free_frames
    }

    #[inline]
    pub fn alloc_count(&self) -> u64 {
        self.alloc_ops
    }

    #[inline]
    pub fn metrics(&self) -> (usize, usize, usize, u64, u64, u64, u64, u64) {
        (
            self.free_frames,
            self.used_frames,
            self.quarantined_frames,
            self.alloc_ops,
            self.free_ops,
            self.coalesce_ops,
            self.split_ops,
            self.corruption_events,
        )
    }

    /// Splits any enclosing coalesced free runs at the left (`start`) and right (`start + count`)
    /// boundaries before `[start .. start + count)` is marked allocated or quarantined.
    fn split_out_free_range(&mut self, start: usize, count: usize) {
        let mut did_split = false;

        // 1. Preserve right remainder if `tail = start + count` was a FreeBody inside a larger free run.
        let tail = start + count;
        if tail < MAX_FRAMES && self.is_free(tail) && self.entries[tail].state() == FrameState::FreeBody {
            let orig_off = self.entries[tail].span_or_offset() as usize;
            let orig_head = tail.saturating_sub(orig_off);
            let orig_span = (self.entries[orig_head].span_or_offset() as usize).max(orig_off + 1);
            let orig_end = (orig_head + orig_span).min(MAX_FRAMES);
            let right_span = orig_end.saturating_sub(tail);
            if right_span >= 1 {
                let te = self.entries[tail];
                self.entries[tail] = AfpmFrameEntry::encode(
                    tail as u64,
                    FrameState::FreeHead,
                    te.zone(),
                    te.node_id(),
                    right_span as u32,
                    0,
                    0,
                );
                for r_off in 1..right_span {
                    let b = tail + r_off;
                    let be = self.entries[b];
                    self.entries[b] = AfpmFrameEntry::encode(
                        b as u64,
                        FrameState::FreeBody,
                        be.zone(),
                        be.node_id(),
                        r_off as u32,
                        0,
                        0,
                    );
                }
                did_split = true;
            }
        }

        // 2. Preserve left remainder if `start` was a FreeBody inside a preceding free run.
        if start < MAX_FRAMES && self.entries[start].state() == FrameState::FreeBody {
            let off = self.entries[start].span_or_offset() as usize;
            let left_head = start.saturating_sub(off);
            if off > 0 && self.is_free(left_head) {
                let le = self.entries[left_head];
                self.entries[left_head] = AfpmFrameEntry::encode(
                    left_head as u64,
                    FrameState::FreeHead,
                    le.zone(),
                    le.node_id(),
                    off as u32,
                    0,
                    0,
                );
                did_split = true;
            }
        }

        if did_split {
            self.split_ops += 1;
        }
    }

    pub fn allocate_one_on_node(&mut self, node: u8, min_pfn: usize) -> Option<usize> {
        let floor = min_pfn.max(self.reserved_floor);
        let start_w = floor / 64;
        for l1 in (start_w / 64)..L1_WORDS {
            let mut l1_bits = self.l1_summary[l1];
            while l1_bits != 0 {
                let l1_bit = portable_ctz64(l1_bits) as usize;
                l1_bits &= l1_bits - 1;
                let w = l1 * 64 + l1_bit;
                if w < start_w || w >= LEAF_WORDS {
                    continue;
                }
                let mut word = self.leaf_free[w];
                if w == start_w {
                    let mask = !((1u64 << (floor % 64)) - 1);
                    word &= mask;
                }
                while word != 0 {
                    let b = portable_ctz64(word) as usize;
                    word &= word - 1;
                    let idx = w * 64 + b;
                    if idx >= MAX_FRAMES {
                        break;
                    }
                    let e = self.entries[idx];
                    if e.node_id() == node && e.verify_tag(idx as u64) {
                        self.split_out_free_range(idx, 1);
                        self.clear_free_bit(idx);
                        self.entries[idx] = AfpmFrameEntry::encode(
                            idx as u64,
                            FrameState::AllocatedHead,
                            e.zone(),
                            node,
                            1,
                            1,
                            0,
                        );
                        self.free_frames = self.free_frames.saturating_sub(1);
                        self.used_frames += 1;
                        self.alloc_ops += 1;
                        return Some(idx);
                    }
                }
            }
        }
        None
    }

    pub fn allocate_one_any(&mut self, min_pfn: usize) -> Option<(usize, u8)> {
        let floor = min_pfn.max(self.reserved_floor);
        let start_w = floor / 64;
        for l1 in (start_w / 64)..L1_WORDS {
            let mut l1_bits = self.l1_summary[l1];
            while l1_bits != 0 {
                let l1_bit = portable_ctz64(l1_bits) as usize;
                l1_bits &= l1_bits - 1;
                let w = l1 * 64 + l1_bit;
                if w < start_w || w >= LEAF_WORDS {
                    continue;
                }
                let mut word = self.leaf_free[w];
                if w == start_w {
                    word &= !((1u64 << (floor % 64)) - 1);
                }
                while word != 0 {
                    let b = portable_ctz64(word) as usize;
                    word &= word - 1;
                    let idx = w * 64 + b;
                    if idx >= MAX_FRAMES {
                        break;
                    }
                    let e = self.entries[idx];
                    if e.verify_tag(idx as u64) {
                        let owner = e.node_id();
                        self.split_out_free_range(idx, 1);
                        self.clear_free_bit(idx);
                        self.entries[idx] = AfpmFrameEntry::encode(
                            idx as u64,
                            FrameState::AllocatedHead,
                            e.zone(),
                            owner,
                            1,
                            1,
                            0,
                        );
                        self.free_frames = self.free_frames.saturating_sub(1);
                        self.used_frames += 1;
                        self.alloc_ops += 1;
                        return Some((idx, owner));
                    }
                }
            }
        }
        None
    }

    pub fn allocate_contiguous(
        &mut self,
        count: usize,
        align_frames: usize,
        min_pfn: usize,
        preferred_node: Option<u8>,
    ) -> AimaResult<(Pfn, u8)> {
        if count == 0 || count > MAX_INLINE_SPAN as usize || count > MAX_FRAMES {
            return Err(AimaError::InvalidSize);
        }
        if align_frames == 0 || !align_frames.is_power_of_two() {
            return Err(AimaError::InvalidAlignment);
        }
        let start_min = min_pfn.max(self.reserved_floor);
        let align_mask = align_frames - 1;
        let mut pfn = (start_min + align_mask) & !align_mask;

        while pfn + count <= MAX_FRAMES {
            let mut run_ok = true;
            let mut fail_idx = pfn;
            for i in 0..count {
                let idx = pfn + i;
                if !self.is_free(idx) {
                    run_ok = false;
                    fail_idx = idx;
                    break;
                }
                let e = self.entries[idx];
                if !e.verify_tag(idx as u64) {
                    self.corruption_events += 1;
                    run_ok = false;
                    fail_idx = idx;
                    break;
                }
                if let Some(req_node) = preferred_node {
                    if e.node_id() != req_node {
                        run_ok = false;
                        fail_idx = idx;
                        break;
                    }
                }
            }
            if run_ok {
                let head_e = self.entries[pfn];
                let owner = head_e.node_id();
                self.split_out_free_range(pfn, count);
                for i in 0..count {
                    let idx = pfn + i;
                    self.clear_free_bit(idx);
                    let cur_e = self.entries[idx];
                    if i == 0 {
                        self.entries[idx] = AfpmFrameEntry::encode(
                            idx as u64,
                            FrameState::AllocatedHead,
                            cur_e.zone(),
                            cur_e.node_id(),
                            count as u32,
                            1,
                            0,
                        );
                    } else {
                        self.entries[idx] = AfpmFrameEntry::encode(
                            idx as u64,
                            FrameState::AllocatedBody,
                            cur_e.zone(),
                            cur_e.node_id(),
                            i as u32,
                            0,
                            0,
                        );
                    }
                }
                self.free_frames = self.free_frames.saturating_sub(count);
                self.used_frames += count;
                self.alloc_ops += 1;
                return Ok((Pfn(pfn as u64), owner));
            }
            let next = fail_idx + 1;
            pfn = (next + align_mask) & !align_mask;
        }
        Err(AimaError::OutOfMemory)
    }

    pub fn deallocate_pfn(&mut self, pfn: Pfn) -> AimaResult<(usize, u8)> {
        let start = pfn.0 as usize;
        if start < self.reserved_floor || start >= MAX_FRAMES {
            return Err(AimaError::InvalidRange);
        }
        let head = self.entries[start];
        if !head.verify_tag(pfn.0) {
            self.corruption_events += 1;
            return Err(AimaError::CorruptionDetected);
        }
        match head.state() {
            FrameState::FreeHead | FrameState::FreeBody => return Err(AimaError::DoubleFree),
            FrameState::Quarantined => return Err(AimaError::Quarantined),
            FrameState::AllocatedBody => return Err(AimaError::InvalidAddress),
            FrameState::Reserved | FrameState::Unusable | FrameState::Corrupted => {
                return Err(AimaError::InvalidRange);
            }
            FrameState::AllocatedHead => {}
        }

        let owner = head.node_id();
        let refc = head.inline_refcount();
        if refc > 1 {
            let next_ref = refc - 1;
            self.entries[start] = AfpmFrameEntry::encode(
                start as u64,
                FrameState::AllocatedHead,
                head.zone(),
                owner,
                head.span_or_offset(),
                next_ref,
                head.flags(),
            );
            return Ok((0, owner));
        }

        let span = (head.span_or_offset() as usize).max(1);
        if start + span > MAX_FRAMES {
            self.corruption_events += 1;
            return Err(AimaError::CorruptionDetected);
        }

        for i in 0..span {
            let idx = start + i;
            let e = self.entries[idx];
            self.entries[idx] = AfpmFrameEntry::encode(
                idx as u64,
                if i == 0 {
                    FrameState::FreeHead
                } else {
                    FrameState::FreeBody
                },
                e.zone(),
                e.node_id(),
                if i == 0 { span as u32 } else { i as u32 },
                0,
                0,
            );
            self.set_free_bit(idx);
        }

        // Coalesce with immediate right-neighbor free run on the same node if present.
        let right = start + span;
        if right < MAX_FRAMES {
            let re = self.entries[right];
            if re.state() == FrameState::FreeHead && re.verify_tag(right as u64) && re.node_id() == owner {
                let r_span = (re.span_or_offset() as usize).max(1);
                let combined = span + r_span;
                if combined <= MAX_INLINE_SPAN as usize {
                    self.entries[start] = AfpmFrameEntry::encode(
                        start as u64,
                        FrameState::FreeHead,
                        head.zone(),
                        owner,
                        combined as u32,
                        0,
                        FRAME_FLAG_COALESCED,
                    );
                    for off in 1..combined {
                        let idx = start + off;
                        let ce = self.entries[idx];
                        self.entries[idx] = AfpmFrameEntry::encode(
                            idx as u64,
                            FrameState::FreeBody,
                            ce.zone(),
                            ce.node_id(),
                            off as u32,
                            0,
                            FRAME_FLAG_COALESCED,
                        );
                    }
                    self.coalesce_ops += 1;
                }
            }
        }

        self.used_frames = self.used_frames.saturating_sub(span);
        self.free_frames += span;
        self.free_ops += 1;
        Ok((span, owner))
    }

    pub fn inc_refcount(&mut self, pfn: Pfn) -> AimaResult<u16> {
        let idx = pfn.0 as usize;
        if idx < self.reserved_floor || idx >= MAX_FRAMES {
            return Err(AimaError::InvalidRange);
        }
        let e = self.entries[idx];
        if !e.verify_tag(pfn.0) {
            return Err(AimaError::CorruptionDetected);
        }
        if e.state() != FrameState::AllocatedHead {
            return Err(AimaError::InvalidRange);
        }
        let cur = e.inline_refcount();
        if cur >= MAX_INLINE_REFCOUNT {
            return Err(AimaError::RefcountOverflow);
        }
        let next = cur + 1;
        self.entries[idx] = AfpmFrameEntry::encode(
            pfn.0,
            e.state(),
            e.zone(),
            e.node_id(),
            e.span_or_offset(),
            next,
            e.flags() | FRAME_FLAG_COW_SHARED,
        );
        Ok(next)
    }

    pub fn quarantine_pfn(&mut self, pfn: Pfn) -> AimaResult<()> {
        let idx = pfn.0 as usize;
        if idx < self.reserved_floor || idx >= MAX_FRAMES {
            return Err(AimaError::InvalidRange);
        }
        let e = self.entries[idx];
        if !e.verify_tag(pfn.0) {
            return Err(AimaError::CorruptionDetected);
        }
        if e.state() == FrameState::FreeHead || e.state() == FrameState::FreeBody {
            self.split_out_free_range(idx, 1);
            self.clear_free_bit(idx);
            self.free_frames = self.free_frames.saturating_sub(1);
        } else if e.state() == FrameState::AllocatedHead {
            self.used_frames = self.used_frames.saturating_sub(1);
        } else if e.state() == FrameState::Quarantined {
            return Ok(());
        } else {
            return Err(AimaError::InvalidRange);
        }
        self.entries[idx] = AfpmFrameEntry::encode(
            pfn.0,
            FrameState::Quarantined,
            e.zone(),
            e.node_id(),
            1,
            0,
            0,
        );
        self.quarantined_frames += 1;
        Ok(())
    }

    pub fn audit_range(&mut self, start_pfn: usize, end_pfn: usize) -> AimaResult<usize> {
        let end = end_pfn.min(MAX_FRAMES);
        let mut checked = 0usize;
        for idx in start_pfn..end {
            let e = self.entries[idx];
            if !e.verify_tag(idx as u64) {
                self.corruption_events += 1;
                return Err(AimaError::CorruptionDetected);
            }
            let bit_free = self.is_free(idx);
            let st_free = matches!(e.state(), FrameState::FreeHead | FrameState::FreeBody);
            if bit_free != st_free {
                self.corruption_events += 1;
                return Err(AimaError::CorruptionDetected);
            }
            checked += 1;
        }
        Ok(checked)
    }

    pub fn corrupt_tag_for_test(&mut self, pfn: Pfn, mask: u64) {
        let idx = pfn.0 as usize;
        if idx < MAX_FRAMES {
            self.entries[idx] = self.entries[idx].corrupt_bits_for_test(mask);
        }
    }

    pub fn snapshot_leaf_free(&self, out: &mut [u64; LEAF_WORDS]) {
        *out = self.leaf_free;
    }

    pub fn leaf_free_matches(&self, expected: &[u64; LEAF_WORDS]) -> bool {
        self.leaf_free == *expected
    }

    pub fn mask_node_free_for_test(&mut self, target_node: u8, min_pfn: usize) {
        let start = min_pfn.max(self.reserved_floor);
        for idx in start..MAX_FRAMES {
            if self.is_free(idx) && self.entries[idx].node_id() == target_node {
                self.clear_free_bit(idx);
                self.free_frames = self.free_frames.saturating_sub(1);
            }
        }
    }

    pub fn assign_range_node(&mut self, start_pfn: usize, end_pfn: usize, node_id: u8) {
        let start = start_pfn.max(self.reserved_floor);
        let end = end_pfn.min(MAX_FRAMES);
        for idx in start..end {
            self.assign_frame_node(idx, node_id);
        }
    }

    pub fn is_range_evacuable(&self, start_pfn: usize, end_pfn: usize) -> AimaResult<()> {
        if start_pfn >= end_pfn || start_pfn < self.reserved_floor || end_pfn > MAX_FRAMES {
            return Err(AimaError::InvalidRange);
        }
        for idx in start_pfn..end_pfn {
            let e = self.entries[idx];
            if !e.verify_tag(idx as u64) {
                return Err(AimaError::CorruptionDetected);
            }
            if !matches!(e.state(), FrameState::FreeHead | FrameState::FreeBody)
                || !self.is_free(idx)
            {
                return Err(AimaError::PermissionDenied);
            }
        }
        Ok(())
    }

    pub fn offline_free_range(&mut self, start_pfn: usize, end_pfn: usize) -> AimaResult<usize> {
        self.is_range_evacuable(start_pfn, end_pfn)?;
        let count = end_pfn - start_pfn;
        self.split_out_free_range(start_pfn, count);
        for idx in start_pfn..end_pfn {
            let e = self.entries[idx];
            self.clear_free_bit(idx);
            self.entries[idx] = AfpmFrameEntry::encode(
                idx as u64,
                FrameState::Unusable,
                e.zone(),
                e.node_id(),
                1,
                0,
                0,
            );
            self.free_frames = self.free_frames.saturating_sub(1);
        }
        Ok(count)
    }

    pub fn online_range(
        &mut self,
        start_pfn: usize,
        end_pfn: usize,
        node_id: u8,
    ) -> AimaResult<usize> {
        if start_pfn >= end_pfn || start_pfn < self.reserved_floor || end_pfn > MAX_FRAMES {
            return Err(AimaError::InvalidRange);
        }
        for idx in start_pfn..end_pfn {
            let e = self.entries[idx];
            if !e.verify_tag(idx as u64) {
                return Err(AimaError::CorruptionDetected);
            }
            if !matches!(
                e.state(),
                FrameState::Unusable | FrameState::FreeHead | FrameState::FreeBody
            ) {
                return Err(AimaError::PermissionDenied);
            }
        }
        let mut brought_online = 0usize;
        for idx in start_pfn..end_pfn {
            let e = self.entries[idx];
            let was_unusable = e.state() == FrameState::Unusable;
            let zone = if idx < 4096 {
                MemoryZone::LowDma
            } else {
                MemoryZone::Standard
            };
            self.entries[idx] = AfpmFrameEntry::encode(
                idx as u64,
                FrameState::FreeHead,
                zone,
                node_id & 0x3F,
                1,
                0,
                0,
            );
            if was_unusable {
                self.set_free_bit(idx);
                self.free_frames += 1;
                brought_online += 1;
            }
        }
        Ok(brought_online)
    }

    pub fn recount_node_frames(&self, min_pfn: usize, node_count: usize) -> ([usize; 8], [usize; 8]) {
        let mut total = [0usize; 8];
        let mut free = [0usize; 8];
        let n_cnt = node_count.clamp(1, 8);
        let floor = min_pfn.max(self.reserved_floor);
        for idx in floor..MAX_FRAMES {
            let e = self.entries[idx];
            if e.state() == FrameState::Unusable {
                continue;
            }
            let nid = (e.node_id() as usize).min(n_cnt - 1);
            total[nid] += 1;
            if self.is_free(idx) {
                free[nid] += 1;
            }
        }
        (total, free)
    }

    pub fn allocate_contiguous_with_fallback(
        &mut self,
        count: usize,
        align_frames: usize,
        min_pfn: usize,
        preferred_node: u8,
        remote_candidates: &[u8],
    ) -> AimaResult<(Pfn, u8, bool)> {
        if let Ok((pfn, owner)) =
            self.allocate_contiguous(count, align_frames, min_pfn, Some(preferred_node))
        {
            return Ok((pfn, owner, false));
        }
        for &cand in remote_candidates {
            if cand != preferred_node {
                if let Ok((pfn, owner)) =
                    self.allocate_contiguous(count, align_frames, min_pfn, Some(cand))
                {
                    return Ok((pfn, owner, true));
                }
            }
        }
        let (pfn, owner) = self.allocate_contiguous(count, align_frames, min_pfn, None)?;
        Ok((pfn, owner, owner != preferred_node))
    }

    pub fn restore_after_remote_fallback_test(
        &mut self,
        allocated_pfn: Option<Pfn>,
        bak_leaf: &[u64; LEAF_WORDS],
        saved_used_frames: usize,
        saved_free_frames: usize,
        saved_alloc_ops: u64,
    ) {
        if let Some(pfn) = allocated_pfn {
            let idx = pfn.0 as usize;
            if idx < MAX_FRAMES {
                let e = self.entries[idx];
                self.entries[idx] = AfpmFrameEntry::encode(
                    idx as u64,
                    FrameState::FreeHead,
                    e.zone(),
                    e.node_id(),
                    1,
                    0,
                    0,
                );
            }
        }
        self.leaf_free = *bak_leaf;
        self.rebuild_l1_summary();
        self.used_frames = saved_used_frames;
        self.free_frames = saved_free_frames;
        self.alloc_ops = saved_alloc_ops;
    }
}
