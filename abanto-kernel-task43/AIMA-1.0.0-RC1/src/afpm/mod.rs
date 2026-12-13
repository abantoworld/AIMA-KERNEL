//! AFPM — Abanto Frame & Page Manager
//! Contiguous physical extent allocator with O(1) coalescing, 64-ary Radix Bitmatrix,
//! packed 8-byte metadata entries, reserved frame protection, refcounting, and quarantine.

pub mod bitmatrix;
pub mod discovery;
pub mod entry;

use std::collections::BTreeMap;
use std::ops::BitOr;

use crate::common::{NumaNodeId, PAGE_SIZE, Pfn, PhysAddr};
use crate::error::{AimaError, AimaResult};
use crate::hal::{AimaHal, PhysMemoryDescriptor, PhysMemoryKind};

pub use bitmatrix::RadixBitmatrix;
pub use discovery::{CleanedPhysRegion, PhysicalRegionSweep};
pub use entry::{
    AfpmFrameEntry, FrameState, MAX_INLINE_REFCOUNT, MAX_INLINE_SPAN, MemoryZone,
    OVERFLOW_REFCOUNT_SENTINEL, OVERFLOW_SPAN_SENTINEL, FRAME_FLAG_COALESCED, FRAME_FLAG_PINNED,
    FRAME_FLAG_ZEROED,
};

/// Allocation behavior flags for AFPM extent allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AfpmAllocFlags(pub u8);

impl AfpmAllocFlags {
    pub const NONE: Self = Self(0);
    pub const ZEROED: Self = Self(1 << 0);
    pub const PINNED: Self = Self(1 << 1);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl BitOr for AfpmAllocFlags {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

/// Allocated contiguous physical extent descriptor returned by `AfpmArena`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AfpmExtent {
    pub base_pfn: Pfn,
    pub frame_count: usize,
    pub node_id: NumaNodeId,
    pub zone: MemoryZone,
}

impl AfpmExtent {
    #[inline]
    pub const fn base_phys(self) -> PhysAddr {
        self.base_pfn.to_phys()
    }

    #[inline]
    pub const fn size_bytes(self) -> usize {
        self.frame_count * PAGE_SIZE
    }
}

/// Runtime accounting and metadata overhead summary for an AFPM arena.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AfpmStats {
    pub total_frames: usize,
    pub free_frames: usize,
    pub allocated_frames: usize,
    pub reserved_frames: usize,
    pub quarantined_frames: usize,
    pub corrupted_frames: usize,
    pub alloc_count: u64,
    pub free_count: u64,
    pub coalesce_count: u64,
    pub split_count: u64,
    pub metadata_bytes: usize,
    pub metadata_overhead_pct: f64,
}

/// Contiguous physical frame arena managing a range `[base_pfn, base_pfn + entries.len())`.
#[derive(Debug)]
pub struct AfpmArena {
    base_pfn: Pfn,
    node_id: NumaNodeId,
    default_zone: MemoryZone,
    entries: Vec<AfpmFrameEntry>,
    bitmatrix: RadixBitmatrix,
    overflow_spans: BTreeMap<u64, usize>,
    overflow_refcounts: BTreeMap<u64, u64>,
    alloc_hint: usize,
    allocated_frames: usize,
    reserved_frames: usize,
    quarantined_frames: usize,
    corrupted_frames: usize,
    alloc_count: u64,
    free_count: u64,
    coalesce_count: u64,
    split_count: u64,
}

impl AfpmArena {
    /// Constructs a homogeneous usable arena covering `[base_pfn, base_pfn + frame_count)`.
    pub fn new_contiguous(
        base_pfn: Pfn,
        frame_count: usize,
        node_id: NumaNodeId,
        zone: MemoryZone,
    ) -> AimaResult<Self> {
        if frame_count == 0 {
            return Err(AimaError::InvalidSize);
        }
        let mut entries = Vec::with_capacity(frame_count);
        for off in 0..frame_count {
            let pfn = base_pfn.0 + (off as u64);
            entries.push(AfpmFrameEntry::encode(
                pfn,
                FrameState::FreeBody,
                zone,
                node_id.0 as u8,
                0,
                0,
                0,
            ));
        }

        let mut bitmatrix = RadixBitmatrix::new(frame_count);
        bitmatrix.set_range(0, frame_count, true);

        let mut arena = Self {
            base_pfn,
            node_id,
            default_zone: zone,
            entries,
            bitmatrix,
            overflow_spans: BTreeMap::new(),
            overflow_refcounts: BTreeMap::new(),
            alloc_hint: 0,
            allocated_frames: 0,
            reserved_frames: 0,
            quarantined_frames: 0,
            corrupted_frames: 0,
            alloc_count: 0,
            free_count: 0,
            coalesce_count: 0,
            split_count: 0,
        };
        arena.update_free_run_endpoints(0, frame_count);
        Ok(arena)
    }

    /// Constructs an arena directly from cleaned firmware descriptors via `PhysicalRegionSweep`.
    pub fn from_hal_descriptors(
        descriptors: &[PhysMemoryDescriptor],
        node_filter: Option<NumaNodeId>,
    ) -> AimaResult<Self> {
        let regions = PhysicalRegionSweep::sweep(descriptors);
        let filtered: Vec<CleanedPhysRegion> = regions
            .into_iter()
            .filter(|r| node_filter.map_or(true, |n| r.node_id == n))
            .collect();

        if filtered.is_empty() {
            return Err(AimaError::OutOfMemory);
        }

        let min_pfn = filtered.iter().map(|r| r.base_pfn.0).min().unwrap_or(0);
        let max_pfn = filtered.iter().map(|r| r.end_pfn()).max().unwrap_or(0);
        if max_pfn <= min_pfn {
            return Err(AimaError::InvalidRange);
        }
        let total_frames = usize::try_from(max_pfn - min_pfn).map_err(|_| AimaError::InvalidRange)?;
        let node_id = node_filter.unwrap_or(filtered[0].node_id);

        // Initialize all holes as Reserved first so unbacked gaps can never be allocated.
        let mut entries = Vec::with_capacity(total_frames);
        for idx in 0..total_frames {
            let pfn = min_pfn + (idx as u64);
            entries.push(AfpmFrameEntry::encode(
                pfn,
                FrameState::Reserved,
                MemoryZone::DeviceReserved,
                node_id.0 as u8,
                0,
                0,
                0,
            ));
        }

        let bitmatrix = RadixBitmatrix::new(total_frames);
        let mut arena = Self {
            base_pfn: Pfn(min_pfn),
            node_id,
            default_zone: MemoryZone::Standard,
            entries,
            bitmatrix,
            overflow_spans: BTreeMap::new(),
            overflow_refcounts: BTreeMap::new(),
            alloc_hint: 0,
            allocated_frames: 0,
            reserved_frames: total_frames,
            quarantined_frames: 0,
            corrupted_frames: 0,
            alloc_count: 0,
            free_count: 0,
            coalesce_count: 0,
            split_count: 0,
        };

        for reg in filtered {
            let rel_start = (reg.base_pfn.0 - min_pfn) as usize;
            let len = reg.frame_count as usize;
            let zone = match reg.kind {
                PhysMemoryKind::CxlMemory => MemoryZone::CxlPool,
                PhysMemoryKind::PersistentMemory => MemoryZone::Persistent,
                PhysMemoryKind::Usable => MemoryZone::Standard,
                _ => MemoryZone::DeviceReserved,
            };

            if reg.is_usable() {
                arena.bitmatrix.set_range(rel_start, len, true);
                arena.reserved_frames -= len;
                for off in 0..len {
                    let idx = rel_start + off;
                    let pfn = min_pfn + (idx as u64);
                    arena.entries[idx] = AfpmFrameEntry::encode(
                        pfn,
                        FrameState::FreeBody,
                        zone,
                        reg.node_id.0 as u8,
                        0,
                        0,
                        0,
                    );
                }
                arena.update_free_run_endpoints(rel_start, len);
            } else {
                let state = if matches!(reg.kind, PhysMemoryKind::BadMemory) {
                    FrameState::Unusable
                } else {
                    FrameState::Reserved
                };
                for off in 0..len {
                    let idx = rel_start + off;
                    let pfn = min_pfn + (idx as u64);
                    arena.entries[idx] = AfpmFrameEntry::encode(
                        pfn,
                        state,
                        zone,
                        reg.node_id.0 as u8,
                        0,
                        0,
                        0,
                    );
                }
            }
        }

        if arena.bitmatrix.free_count() == 0 {
            return Err(AimaError::OutOfMemory);
        }
        Ok(arena)
    }

    #[inline]
    pub fn base_pfn(&self) -> Pfn {
        self.base_pfn
    }

    #[inline]
    pub fn total_frames(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn free_frames(&self) -> usize {
        self.bitmatrix.free_count()
    }

    #[inline]
    pub fn node_id(&self) -> NumaNodeId {
        self.node_id
    }

    #[inline]
    fn idx_of(&self, pfn: Pfn) -> AimaResult<usize> {
        if pfn.0 < self.base_pfn.0 {
            return Err(AimaError::InvalidAddress);
        }
        let diff = (pfn.0 - self.base_pfn.0) as usize;
        if diff >= self.entries.len() {
            return Err(AimaError::InvalidAddress);
        }
        Ok(diff)
    }

    #[inline]
    fn encode_span_with_overflow(&mut self, idx: usize, span: usize) -> u32 {
        let pfn = self.base_pfn.0 + (idx as u64);
        if span <= MAX_INLINE_SPAN as usize {
            if !self.overflow_spans.is_empty() {
                self.overflow_spans.remove(&pfn);
            }
            span as u32
        } else {
            self.overflow_spans.insert(pfn, span);
            OVERFLOW_SPAN_SENTINEL
        }
    }

    #[inline]
    fn decode_span(&self, idx: usize) -> usize {
        let inline_val = self.entries[idx].span_or_offset();
        if inline_val == OVERFLOW_SPAN_SENTINEL {
            let pfn = self.base_pfn.0 + (idx as u64);
            self.overflow_spans.get(&pfn).copied().unwrap_or(0)
        } else {
            inline_val as usize
        }
    }

    /// O(1) endpoint tagging for a free run `[start, start + len)`.
    /// Leaves interior `FreeBody(span=0)` entries untouched!
    #[inline]
    fn update_free_run_endpoints(&mut self, start: usize, len: usize) {
        if len == 0 {
            return;
        }
        let zone = self.entries[start].zone();
        let node = self.entries[start].node_id();
        let enc_span = self.encode_span_with_overflow(start, len);
        let head_pfn = self.base_pfn.0 + (start as u64);
        self.entries[start] = AfpmFrameEntry::encode(
            head_pfn,
            FrameState::FreeHead,
            zone,
            node,
            enc_span,
            0,
            0,
        );

        if len >= 2 {
            let tail = start + len - 1;
            let tail_zone = self.entries[tail].zone();
            let tail_node = self.entries[tail].node_id();
            let tail_enc_span = self.encode_span_with_overflow(tail, len);
            let tail_pfn = self.base_pfn.0 + (tail as u64);
            self.entries[tail] = AfpmFrameEntry::encode(
                tail_pfn,
                FrameState::FreeBody,
                tail_zone,
                tail_node,
                tail_enc_span,
                0,
                0,
            );
        }
    }

    #[inline]
    fn find_enclosing_free_run_bounds(&self, idx: usize) -> (usize, usize) {
        // Walk left boundary strictly in O(1): inspect `idx` or scan only if corrupted.
        // Because every free run maintains `FreeHead(len)` at `start` and `FreeBody(len)` at `end - 1`,
        // when allocating `k` frames starting at `s`:
        // - If `entries[s].state() == FreeHead`, then `start = s`, `total_len = decode_span(s)`.
        // - If `entries[s].state() == FreeBody`, its left run header starts before `s`! Wait:
        //   When searching aligned inside a middle of a free run `[left_start .. right_end)`,
        //   where does `left_start` live? Remember `[left_start .. right_end)` has `FreeBody(span=0)` in the interior!
        //   Wait: if `entries[s]` has `span == 0`, how do we locate `left_start` in O(1) or O(walk)?
        //   Only when splitting an aligned hole INSIDE a huge free run! Even better: let's track backwards to FreeHead
        //   OR store `FreeHead` check with `entries[s - 1]` / backwards step until `FreeHead`. Note for the overwhelmingly
        //   common case `s == run_start` (`entries[s].state() == FreeHead`), it is pure O(1)!
        if self.entries[idx].state() == FrameState::FreeHead {
            let len = self.decode_span(idx);
            return (idx, idx + len);
        }
        // Check tail shortcut first (if `idx` happens to be tail of a run).
        let direct_span = self.decode_span(idx);
        if direct_span >= 2 && idx + 1 >= direct_span {
            let cand_start = idx + 1 - direct_span;
            if self.entries[cand_start].state() == FrameState::FreeHead {
                return (cand_start, cand_start + direct_span);
            }
        }
        // Aligned interior split: step backward until `FreeHead`.
        let mut cur = idx;
        while cur > 0 {
            cur -= 1;
            if self.entries[cur].state() == FrameState::FreeHead {
                let len = self.decode_span(cur);
                return (cur, cur + len);
            }
        }
        (idx, idx + 1)
    }

    /// Allocates `frame_count` contiguous frames aligned to `align_frames`.
    pub fn allocate(
        &mut self,
        frame_count: usize,
        align_frames: usize,
        zone_req: Option<MemoryZone>,
        flags: AfpmAllocFlags,
        hal: Option<&dyn AimaHal>,
    ) -> AimaResult<AfpmExtent> {
        if frame_count == 0 {
            return Err(AimaError::InvalidSize);
        }
        let align = align_frames.max(1);
        if !align.is_power_of_two() {
            return Err(AimaError::InvalidAlignment);
        }
        if frame_count > self.bitmatrix.free_count() {
            return Err(AimaError::OutOfMemory);
        }

        let align_offset = (self.base_pfn.0 as usize) & (align - 1);
        let start = self
            .bitmatrix
            .find_contiguous_run(frame_count, align, align_offset, Some(self.alloc_hint))
            .ok_or(AimaError::OutOfMemory)?;

        // Check zone compatibility if specifically requested.
        if let Some(req) = zone_req {
            if self.entries[start].zone() != req {
                return Err(AimaError::UnsupportedZone);
            }
        }

        let (enclosing_start, enclosing_end) = self.find_enclosing_free_run_bounds(start);

        // Clear bits in RadixBitmatrix.
        self.bitmatrix.set_range(start, frame_count, false);

        let left_len = start - enclosing_start;
        let right_start = start + frame_count;
        let right_len = enclosing_end.saturating_sub(right_start);

        if left_len > 0 || right_len > 0 {
            self.split_count += 1;
        }

        // Retag ONLY the endpoints of remaining free left and right runs in O(1)!
        if left_len > 0 {
            self.update_free_run_endpoints(enclosing_start, left_len);
        }
        if right_len > 0 {
            self.update_free_run_endpoints(right_start, right_len);
        }

        let zone = self.entries[start].zone();
        let node = self.entries[start].node_id();
        let entry_flags = (if flags.contains(AfpmAllocFlags::ZEROED) {
            FRAME_FLAG_ZEROED
        } else {
            0
        }) | (if flags.contains(AfpmAllocFlags::PINNED) {
            FRAME_FLAG_PINNED
        } else {
            0
        });

        let head_span = self.encode_span_with_overflow(start, frame_count);
        let head_pfn = self.base_pfn.0 + (start as u64);
        self.entries[start] = AfpmFrameEntry::encode(
            head_pfn,
            FrameState::AllocatedHead,
            zone,
            node,
            head_span,
            1,
            entry_flags,
        );

        for off in 1..frame_count {
            let idx = start + off;
            let pfn = self.base_pfn.0 + (idx as u64);
            let enc_off = self.encode_span_with_overflow(idx, off);
            self.entries[idx] = AfpmFrameEntry::encode(
                pfn,
                FrameState::AllocatedBody,
                zone,
                node,
                enc_off,
                1,
                entry_flags,
            );
        }

        if flags.contains(AfpmAllocFlags::ZEROED) {
            if let Some(h) = hal {
                for off in 0..frame_count {
                    h.phys_zero_frame(Pfn(head_pfn + (off as u64)))?;
                }
            }
        }

        self.allocated_frames += frame_count;
        self.alloc_count += 1;
        let next_hint = start + frame_count;
        self.alloc_hint = if next_hint >= self.entries.len() {
            0
        } else {
            next_hint
        };

        Ok(AfpmExtent {
            base_pfn: Pfn(head_pfn),
            frame_count,
            node_id: NumaNodeId(node as u32),
            zone,
        })
    }

    /// Deallocates an entire contiguous extent starting at `base_pfn` and coalesces
    /// with left and right adjacent free runs in O(1) endpoint updates.
    pub fn deallocate(&mut self, base_pfn: Pfn) -> AimaResult<usize> {
        let idx = self.idx_of(base_pfn)?;
        let entry = self.entries[idx];

        if !entry.verify_tag(base_pfn.0) || entry.state() == FrameState::Corrupted {
            return Err(AimaError::CorruptionDetected);
        }
        match entry.state() {
            FrameState::AllocatedHead => {}
            FrameState::FreeHead | FrameState::FreeBody => return Err(AimaError::DoubleFree),
            FrameState::Quarantined => return Err(AimaError::Quarantined),
            FrameState::AllocatedBody => return Err(AimaError::InvalidAddress),
            FrameState::Reserved | FrameState::Unusable | FrameState::Corrupted => {
                return Err(AimaError::PermissionDenied)
            }
        }

        let span = self.decode_span(idx);
        if span == 0 || idx + span > self.entries.len() {
            return Err(AimaError::CorruptionDetected);
        }

        let rc = self.effective_refcount(idx);
        if rc > 1 {
            // Decrement reference count cleanly; caller shares extent.
            self.set_effective_refcount(idx, rc - 1)?;
            return Ok(0);
        }

        if !self.overflow_refcounts.is_empty() {
            self.overflow_refcounts.remove(&base_pfn.0);
        }

        let zone = entry.zone();
        let node = entry.node_id();
        self.free_and_coalesce_slice(idx, span, zone, node);
        self.free_count += 1;
        Ok(span)
    }

    /// Internal O(1)-endpoint coalescing helper used by both `deallocate` and `shrink_extent`.
    fn free_and_coalesce_slice(&mut self, idx: usize, span: usize, zone: MemoryZone, node: u8) {
        self.allocated_frames -= span;

        // Clear freed slice entries to `FreeBody(span=0)` before merging endpoints.
        for off in 0..span {
            let cur = idx + off;
            let pfn = self.base_pfn.0 + (cur as u64);
            if !self.overflow_spans.is_empty() {
                self.overflow_spans.remove(&pfn);
            }
            self.entries[cur] = AfpmFrameEntry::encode(
                pfn,
                FrameState::FreeBody,
                zone,
                node,
                0,
                0,
                FRAME_FLAG_COALESCED,
            );
        }
        self.bitmatrix.set_range(idx, span, true);

        // Check left adjacent neighbor for O(1) backward merge.
        let mut new_start = idx;
        if idx > 0 {
            let left_tail = idx - 1;
            let left_entry = self.entries[left_tail];
            if left_entry.verify_tag(self.base_pfn.0 + (left_tail as u64))
                && matches!(left_entry.state(), FrameState::FreeHead | FrameState::FreeBody)
                && left_entry.node_id() == node
                && left_entry.zone() == zone
            {
                let left_len = if left_entry.state() == FrameState::FreeHead {
                    1
                } else {
                    self.decode_span(left_tail)
                };
                if left_len > 0 && left_tail + 1 >= left_len {
                    let left_head = left_tail + 1 - left_len;
                    if self.entries[left_head].state() == FrameState::FreeHead {
                        new_start = left_head;
                        // Demote old left tail (if length >= 2) to interior `FreeBody(0)`.
                        if left_len >= 2 {
                            let pfn = self.base_pfn.0 + (left_tail as u64);
                            self.entries[left_tail] = AfpmFrameEntry::encode(
                                pfn,
                                FrameState::FreeBody,
                                zone,
                                node,
                                0,
                                0,
                                FRAME_FLAG_COALESCED,
                            );
                        }
                        self.coalesce_count += 1;
                    }
                }
            }
        }

        // Check right adjacent neighbor for O(1) forward merge.
        let mut new_end = idx + span;
        if new_end < self.entries.len() {
            let right_head = new_end;
            let right_entry = self.entries[right_head];
            if right_entry.verify_tag(self.base_pfn.0 + (right_head as u64))
                && right_entry.state() == FrameState::FreeHead
                && right_entry.node_id() == node
                && right_entry.zone() == zone
            {
                let right_len = self.decode_span(right_head);
                if right_len > 0 && right_head + right_len <= self.entries.len() {
                    new_end += right_len;
                    // Demote old right head to interior `FreeBody(0)` (when merged leftwards).
                    let pfn = self.base_pfn.0 + (right_head as u64);
                    self.entries[right_head] = AfpmFrameEntry::encode(
                        pfn,
                        FrameState::FreeBody,
                        zone,
                        node,
                        0,
                        0,
                        FRAME_FLAG_COALESCED,
                    );
                    self.coalesce_count += 1;
                }
            }
        }

        let new_len = new_end - new_start;
        self.update_free_run_endpoints(new_start, new_len);
        if new_start < self.alloc_hint {
            self.alloc_hint = new_start;
        }
    }

    /// Shrinks an allocated extent `[base_pfn, base_pfn + old_frames)` down to `new_frames` in place,
    /// releasing and coalescing the trailing tail `[base_pfn + new_frames .. base_pfn + old_frames)`.
    pub fn shrink_extent(&mut self, base_pfn: Pfn, new_frames: usize) -> AimaResult<AfpmExtent> {
        if new_frames == 0 {
            return Err(AimaError::InvalidSize);
        }
        let idx = self.idx_of(base_pfn)?;
        let head = self.entries[idx];
        if !head.verify_tag(base_pfn.0) || head.state() != FrameState::AllocatedHead {
            return Err(AimaError::InvalidAddress);
        }
        let old_frames = self.decode_span(idx);
        if new_frames >= old_frames {
            return if new_frames == old_frames {
                Ok(AfpmExtent {
                    base_pfn,
                    frame_count: old_frames,
                    node_id: NumaNodeId(head.node_id() as u32),
                    zone: head.zone(),
                })
            } else {
                Err(AimaError::InvalidSize)
            };
        }
        if self.effective_refcount(idx) > 1 {
            return Err(AimaError::PermissionDenied);
        }

        let zone = head.zone();
        let node = head.node_id();
        let flags = head.flags();
        let rc = head.inline_refcount();
        let enc_new_span = self.encode_span_with_overflow(idx, new_frames);
        self.entries[idx] = AfpmFrameEntry::encode(
            base_pfn.0,
            FrameState::AllocatedHead,
            zone,
            node,
            enc_new_span,
            rc,
            flags,
        );

        let tail_start = idx + new_frames;
        let tail_len = old_frames - new_frames;
        self.split_count += 1;
        self.free_and_coalesce_slice(tail_start, tail_len, zone, node);

        Ok(AfpmExtent {
            base_pfn,
            frame_count: new_frames,
            node_id: NumaNodeId(node as u32),
            zone,
        })
    }

    /// Relocates an allocated extent to satisfy a stricter alignment via HAL physical frame copy.
    pub fn relocate_extent(
        &mut self,
        base_pfn: Pfn,
        new_align_frames: usize,
        hal: &dyn AimaHal,
    ) -> AimaResult<AfpmExtent> {
        let idx = self.idx_of(base_pfn)?;
        let head = self.entries[idx];
        if !head.verify_tag(base_pfn.0) || head.state() != FrameState::AllocatedHead {
            return Err(AimaError::InvalidAddress);
        }
        if self.effective_refcount(idx) > 1 {
            return Err(AimaError::PermissionDenied);
        }
        let count = self.decode_span(idx);
        let zone = head.zone();
        let dst = self.allocate(count, new_align_frames, Some(zone), AfpmAllocFlags::NONE, None)?;

        let mut page_buf = vec![0u8; PAGE_SIZE];
        for i in 0..count {
            let src_addr = Pfn(base_pfn.0 + (i as u64)).to_phys();
            let dst_addr = Pfn(dst.base_pfn.0 + (i as u64)).to_phys();
            hal.phys_read(src_addr, &mut page_buf)?;
            hal.phys_write(dst_addr, &page_buf)?;
        }

        let _ = self.deallocate(base_pfn)?;
        Ok(dst)
    }

    #[inline]
    fn effective_refcount(&self, idx: usize) -> u64 {
        let inline_rc = self.entries[idx].inline_refcount();
        if inline_rc == OVERFLOW_REFCOUNT_SENTINEL {
            let pfn = self.base_pfn.0 + (idx as u64);
            self.overflow_refcounts.get(&pfn).copied().unwrap_or(MAX_INLINE_REFCOUNT as u64 + 1)
        } else {
            inline_rc as u64
        }
    }

    fn set_effective_refcount(&mut self, idx: usize, new_rc: u64) -> AimaResult<()> {
        let e = self.entries[idx];
        let pfn = self.base_pfn.0 + (idx as u64);
        let inline_rc = if new_rc <= MAX_INLINE_REFCOUNT as u64 {
            if !self.overflow_refcounts.is_empty() {
                self.overflow_refcounts.remove(&pfn);
            }
            new_rc as u16
        } else {
            self.overflow_refcounts.insert(pfn, new_rc);
            OVERFLOW_REFCOUNT_SENTINEL
        };
        self.entries[idx] = AfpmFrameEntry::encode(
            pfn,
            e.state(),
            e.zone(),
            e.node_id(),
            e.span_or_offset(),
            inline_rc,
            e.flags(),
        );
        Ok(())
    }

    pub fn inc_ref(&mut self, base_pfn: Pfn) -> AimaResult<u64> {
        let idx = self.idx_of(base_pfn)?;
        let e = self.entries[idx];
        if !e.verify_tag(base_pfn.0) || e.state() != FrameState::AllocatedHead {
            return Err(AimaError::InvalidAddress);
        }
        let cur = self.effective_refcount(idx);
        let next = cur.checked_add(1).ok_or(AimaError::RefcountOverflow)?;
        if next > 1_000_000_000 {
            return Err(AimaError::RefcountOverflow);
        }
        self.set_effective_refcount(idx, next)?;
        Ok(next)
    }

    pub fn dec_ref(&mut self, base_pfn: Pfn) -> AimaResult<u64> {
        let idx = self.idx_of(base_pfn)?;
        let e = self.entries[idx];
        if !e.verify_tag(base_pfn.0) || e.state() != FrameState::AllocatedHead {
            return Err(AimaError::InvalidAddress);
        }
        let cur = self.effective_refcount(idx);
        if cur == 0 {
            return Err(AimaError::RefcountUnderflow);
        }
        let next = cur - 1;
        if next == 0 {
            self.set_effective_refcount(idx, 1)?;
            let _ = self.deallocate(base_pfn)?;
            Ok(0)
        } else {
            self.set_effective_refcount(idx, next)?;
            Ok(next)
        }
    }

    pub fn refcount(&self, base_pfn: Pfn) -> AimaResult<u64> {
        let idx = self.idx_of(base_pfn)?;
        Ok(self.effective_refcount(idx))
    }

    /// Permanently isolates a frame into `Quarantined` state so it is never re-allocated.
    pub fn quarantine_frame(&mut self, pfn: Pfn) -> AimaResult<()> {
        let idx = self.idx_of(pfn)?;
        let e = self.entries[idx];
        if matches!(e.state(), FrameState::FreeHead | FrameState::FreeBody) {
            self.bitmatrix.set_bit(idx, false);
        }
        if e.state() != FrameState::Quarantined {
            self.quarantined_frames += 1;
        }
        self.entries[idx] = AfpmFrameEntry::encode(
            pfn.0,
            FrameState::Quarantined,
            e.zone(),
            e.node_id(),
            0,
            0,
            e.flags(),
        );
        Ok(())
    }

    /// Injects metadata corruption on a frame for fault-tolerance audit testing.
    pub fn inject_corruption_for_test(&mut self, pfn: Pfn) -> AimaResult<()> {
        let idx = self.idx_of(pfn)?;
        self.entries[idx] = self.entries[idx].corrupt_bits_for_test(1u64 << 55);
        Ok(())
    }

    /// Scans frame entries and RadixBitmatrix consistency, quarantining corrupted entries.
    pub fn audit(&mut self) -> AimaResult<usize> {
        let mut issues = 0usize;
        for idx in 0..self.entries.len() {
            let pfn = self.base_pfn.0 + (idx as u64);
            let e = self.entries[idx];
            if !e.verify_tag(pfn) {
                issues += 1;
                if matches!(e.state(), FrameState::FreeHead | FrameState::FreeBody) {
                    self.bitmatrix.set_bit(idx, false);
                }
                self.corrupted_frames += 1;
                self.entries[idx] = AfpmFrameEntry::encode(
                    pfn,
                    FrameState::Corrupted,
                    self.default_zone,
                    self.node_id.0 as u8,
                    0,
                    0,
                    0,
                );
            } else {
                let is_free_entry = matches!(e.state(), FrameState::FreeHead | FrameState::FreeBody);
                if is_free_entry != self.bitmatrix.is_free(idx) {
                    issues += 1;
                }
            }
        }
        if self.bitmatrix.recompute_free_count_for_audit() != self.bitmatrix.free_count() {
            issues += 1;
        }
        if issues > 0 {
            Err(AimaError::CorruptionDetected)
        } else {
            Ok(self.entries.len())
        }
    }

    pub fn frame_state(&self, pfn: Pfn) -> AimaResult<FrameState> {
        let idx = self.idx_of(pfn)?;
        Ok(self.entries[idx].state())
    }

    pub fn stats(&self) -> AfpmStats {
        let entries_bytes = self.entries.len() * core::mem::size_of::<AfpmFrameEntry>();
        let bitmatrix_bytes = self.bitmatrix.metadata_bytes();
        let metadata_bytes = entries_bytes + bitmatrix_bytes;
        let managed_bytes = self.entries.len() * PAGE_SIZE;
        let overhead_pct = if managed_bytes == 0 {
            0.0
        } else {
            (metadata_bytes as f64) * 100.0 / (managed_bytes as f64)
        };
        AfpmStats {
            total_frames: self.entries.len(),
            free_frames: self.bitmatrix.free_count(),
            allocated_frames: self.allocated_frames,
            reserved_frames: self.reserved_frames,
            quarantined_frames: self.quarantined_frames,
            corrupted_frames: self.corrupted_frames,
            alloc_count: self.alloc_count,
            free_count: self.free_count,
            coalesce_count: self.coalesce_count,
            split_count: self.split_count,
            metadata_bytes,
            metadata_overhead_pct: overhead_pct,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hal::HostSimulatedHal;

    #[test]
    fn test_afpm_split_coalesce_shrink_and_relocate() {
        let hal = HostSimulatedHal::new_uma(1024 * PAGE_SIZE as u64, 2);
        let mut arena =
            AfpmArena::new_contiguous(Pfn(0), 1024, NumaNodeId(0), MemoryZone::Standard).unwrap();

        let e1 = arena
            .allocate(8, 1, None, AfpmAllocFlags::ZEROED, Some(&hal))
            .unwrap();
        let e2 = arena
            .allocate(8, 1, None, AfpmAllocFlags::NONE, None)
            .unwrap();
        let e3 = arena
            .allocate(8, 1, None, AfpmAllocFlags::NONE, None)
            .unwrap();
        assert_eq!(e1.base_pfn, Pfn(0));
        assert_eq!(e2.base_pfn, Pfn(8));
        assert_eq!(e3.base_pfn, Pfn(16));

        // Free e1 and e3 first -> non-adjacent; then free e2 -> O(1) bidirectional coalesce to full 24+999!
        arena.deallocate(e1.base_pfn).unwrap();
        arena.deallocate(e3.base_pfn).unwrap();
        arena.deallocate(e2.base_pfn).unwrap();
        assert_eq!(arena.free_frames(), 1024);

        // Shrink & Relocate
        let ex = arena.allocate(16, 1, None, AfpmAllocFlags::NONE, None).unwrap();
        let shrunk = arena.shrink_extent(ex.base_pfn, 4).unwrap();
        assert_eq!(shrunk.frame_count, 4);
        assert_eq!(arena.free_frames(), 1020);

        hal.phys_write_u64(shrunk.base_phys(), 0xCAFE_BABE_1234_5678).unwrap();
        let reloc = arena.relocate_extent(shrunk.base_pfn, 64, &hal).unwrap();
        assert_eq!(reloc.base_pfn.0 % 64, 0);
        assert_eq!(hal.phys_read_u64(reloc.base_phys()).unwrap(), 0xCAFE_BABE_1234_5678);
        arena.deallocate(reloc.base_pfn).unwrap();
        assert_eq!(arena.audit().unwrap(), 1024);
    }

    #[test]
    fn test_afpm_double_free_refcount_and_corruption_audit() {
        let mut arena =
            AfpmArena::new_contiguous(Pfn(100), 64, NumaNodeId(0), MemoryZone::Standard).unwrap();
        let ex = arena.allocate(2, 1, None, AfpmAllocFlags::NONE, None).unwrap();
        assert_eq!(arena.inc_ref(ex.base_pfn).unwrap(), 2);
        // First deallocate decrements refcount from 2 -> 1 without freeing frames.
        assert_eq!(arena.deallocate(ex.base_pfn).unwrap(), 0);
        assert_eq!(arena.free_frames(), 62);
        // Second deallocate frees.
        assert_eq!(arena.deallocate(ex.base_pfn).unwrap(), 2);
        assert_eq!(arena.free_frames(), 64);
        // Third triggers DoubleFree.
        assert_eq!(arena.deallocate(ex.base_pfn), Err(AimaError::DoubleFree));

        arena.inject_corruption_for_test(Pfn(110)).unwrap();
        assert_eq!(arena.audit(), Err(AimaError::CorruptionDetected));
        assert_eq!(arena.frame_state(Pfn(110)).unwrap(), FrameState::Corrupted);
    }
}
