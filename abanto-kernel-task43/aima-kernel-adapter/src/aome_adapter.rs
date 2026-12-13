#[path = "../../AIMA-1.0.0-RC1/src/aome/size_class.rs"]
pub mod size_class;

use crate::common::{portable_ctz64, PAGE_SIZE};
use crate::error::{AimaError, AimaResult};
use crate::smm_adapter::{SafetyDiagnosticRing, SafetyViolationKind, SmmCanaryEngine, SubsystemTag};
pub use size_class::{
    select_size_class, select_size_class_with_canary, slab_geometry_for_class, MAX_SLOTS_PER_SLAB,
    PHYSICAL_CANARY_BYTES, SIZE_CLASSES,
};

pub const ALLOC_FLAG_ZERO_ON_ALLOC: u32 = 1 << 0;
pub const ALLOC_FLAG_CANARY_GUARD: u32 = 1 << 1;
pub const ALLOC_FLAG_ZERO_ON_FREE: u32 = 1 << 2;
pub const ALLOC_FLAG_POISON_ON_FREE: u32 = 1 << 3;
pub const ALLOC_FLAG_QUARANTINE_ON_FREE: u32 = 1 << 4;

pub const POISON_BYTE: u8 = 0xDE;

/// Physical extent backing contract for `KernelAomePool` with NUMA node ownership.
pub trait KernelFrameBacking {
    unsafe fn alloc_extent(&mut self, frames: usize, align_frames: usize) -> Option<usize>;
    unsafe fn free_extent(&mut self, phys: usize, frames: usize);

    unsafe fn alloc_extent_on_node(
        &mut self,
        frames: usize,
        align_frames: usize,
        preferred_node: u8,
    ) -> Option<(usize, u8)> {
        self.alloc_extent(frames, align_frames)
            .map(|phys| (phys, preferred_node))
    }
}

#[derive(Clone, Copy)]
pub struct AomeSlabMeta {
    pub head_phys: u64,
    pub class_idx: u16,
    pub frame_count: u16,
    pub total_slots: u16,
    pub free_slots: u16,
    pub node_id: u8,
    pub used_bitmap: [u64; 4],
    pub quarantine_bitmap: [u64; 4],
    pub canary_bitmap: [u64; 4],
    pub poison_bitmap: [u64; 4],
    pub quarantine_flag_bitmap: [u64; 4],
    pub epoch: u64,
}

impl AomeSlabMeta {
    pub const EMPTY: Self = Self {
        head_phys: 0,
        class_idx: 0,
        frame_count: 0,
        total_slots: 0,
        free_slots: 0,
        node_id: 0,
        used_bitmap: [0; 4],
        quarantine_bitmap: [0; 4],
        canary_bitmap: [0; 4],
        poison_bitmap: [0; 4],
        quarantine_flag_bitmap: [0; 4],
        epoch: 0,
    };

    #[inline]
    fn bit_is_set(map: &[u64; 4], slot: usize) -> bool {
        (map[slot / 64] & (1u64 << (slot % 64))) != 0
    }

    #[inline]
    fn set_bit(map: &mut [u64; 4], slot: usize) {
        map[slot / 64] |= 1u64 << (slot % 64);
    }

    #[inline]
    fn clear_bit(map: &mut [u64; 4], slot: usize) {
        map[slot / 64] &= !(1u64 << (slot % 64));
    }

    fn quarantined_count(&self) -> usize {
        let mut total = 0usize;
        for w in 0..4 {
            total += self.quarantine_bitmap[w].count_ones() as usize;
        }
        total
    }

    fn find_free_slot(&self) -> Option<usize> {
        let total = self.total_slots as usize;
        for w in 0..4 {
            let occupied = self.used_bitmap[w] | self.quarantine_bitmap[w];
            let free_bits = !occupied;
            if free_bits != 0 {
                let bit = portable_ctz64(free_bits) as usize;
                let slot = w * 64 + bit;
                if slot < total {
                    return Some(slot);
                }
            }
        }
        None
    }
}

#[derive(Clone, Copy)]
pub struct AomeLargeMeta {
    pub base_phys: u64,
    pub frames: u32,
    pub requested_bytes: u32,
    pub flags: u32,
    pub node_id: u8,
    pub quarantined: bool,
}

impl AomeLargeMeta {
    pub const EMPTY: Self = Self {
        base_phys: 0,
        frames: 0,
        requested_bytes: 0,
        flags: 0,
        node_id: 0,
        quarantined: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AomePoolStats {
    pub active_slabs: usize,
    pub active_small_objects: usize,
    pub active_large_objects: usize,
    pub quarantined_objects: usize,
    pub total_allocs: u64,
    pub total_frees: u64,
}

/// Static #![no_std] node-aware AOME slab + large-extent allocator pool backed by AFPM frames.
pub struct KernelAomePool<const MAX_SLABS: usize, const MAX_LARGE: usize> {
    slabs: [AomeSlabMeta; MAX_SLABS],
    large: [AomeLargeMeta; MAX_LARGE],
    next_epoch: u64,
    total_allocs: u64,
    total_frees: u64,
}

impl<const MAX_SLABS: usize, const MAX_LARGE: usize> KernelAomePool<MAX_SLABS, MAX_LARGE> {
    pub const fn new() -> Self {
        Self {
            slabs: [AomeSlabMeta::EMPTY; MAX_SLABS],
            large: [AomeLargeMeta::EMPTY; MAX_LARGE],
            next_epoch: 1,
            total_allocs: 0,
            total_frees: 0,
        }
    }

    pub unsafe fn kmalloc<B: KernelFrameBacking, const DIAG_CAP: usize>(
        &mut self,
        backing: &mut B,
        bytes: usize,
        align: usize,
        flags: u32,
        canary_eng: &SmmCanaryEngine,
        diag: &mut SafetyDiagnosticRing<DIAG_CAP>,
        tick: u64,
    ) -> AimaResult<usize> {
        let (phys, _owner) = self.kmalloc_on_node(
            backing,
            bytes,
            align,
            flags,
            0,
            canary_eng,
            diag,
            tick,
        )?;
        Ok(phys)
    }

    pub unsafe fn kmalloc_on_node<B: KernelFrameBacking, const DIAG_CAP: usize>(
        &mut self,
        backing: &mut B,
        bytes: usize,
        align: usize,
        flags: u32,
        preferred_node: u8,
        canary_eng: &SmmCanaryEngine,
        _diag: &mut SafetyDiagnosticRing<DIAG_CAP>,
        _tick: u64,
    ) -> AimaResult<(usize, u8)> {
        if bytes == 0 {
            return Err(AimaError::InvalidSize);
        }
        if align == 0 || !align.is_power_of_two() {
            return Err(AimaError::InvalidAlignment);
        }
        let with_canary = (flags & ALLOC_FLAG_CANARY_GUARD) != 0;
        let cls_opt = select_size_class_with_canary(bytes, align, with_canary)?;

        if let Some(cls_idx) = cls_opt {
            let slot_size = SIZE_CLASSES[cls_idx];
            // 1. Prefer an active slab pinned to `preferred_node`.
            let mut target_slab: Option<usize> = None;
            for i in 0..MAX_SLABS {
                let s = &self.slabs[i];
                if s.head_phys != 0
                    && s.node_id == preferred_node
                    && s.class_idx as usize == cls_idx
                    && s.free_slots > 0
                    && s.find_free_slot().is_some()
                {
                    target_slab = Some(i);
                    break;
                }
            }

            let slab_idx = match target_slab {
                Some(i) => i,
                None => {
                    if let Some(empty_idx) = (0..MAX_SLABS).find(|&i| self.slabs[i].head_phys == 0)
                    {
                        let (frames, slots) = slab_geometry_for_class(cls_idx);
                        let (phys, actual_node) = backing
                            .alloc_extent_on_node(frames, 1, preferred_node)
                            .ok_or(AimaError::OutOfMemory)?;
                        self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
                        self.slabs[empty_idx] = AomeSlabMeta {
                            head_phys: phys as u64,
                            class_idx: cls_idx as u16,
                            frame_count: frames as u16,
                            total_slots: slots as u16,
                            free_slots: slots as u16,
                            node_id: actual_node,
                            used_bitmap: [0; 4],
                            quarantine_bitmap: [0; 4],
                            canary_bitmap: [0; 4],
                            poison_bitmap: [0; 4],
                            quarantine_flag_bitmap: [0; 4],
                            epoch: self.next_epoch,
                        };
                        empty_idx
                    } else {
                        // Slab table full: fall back to any matching slab with free slots.
                        (0..MAX_SLABS)
                            .find(|&i| {
                                let s = &self.slabs[i];
                                s.head_phys != 0
                                    && s.class_idx as usize == cls_idx
                                    && s.free_slots > 0
                                    && s.find_free_slot().is_some()
                            })
                            .ok_or(AimaError::CapacityExceeded)?
                    }
                }
            };

            let s = &mut self.slabs[slab_idx];
            let owner_node = s.node_id;
            let slot = s.find_free_slot().ok_or(AimaError::OutOfMemory)?;
            let slot_phys = (s.head_phys as usize) + slot * slot_size;

            AomeSlabMeta::set_bit(&mut s.used_bitmap, slot);
            s.free_slots = s.free_slots.saturating_sub(1);

            if (flags & ALLOC_FLAG_ZERO_ON_ALLOC) != 0 {
                core::ptr::write_bytes(slot_phys as *mut u8, 0, slot_size);
            }
            if with_canary {
                AomeSlabMeta::set_bit(&mut s.canary_bitmap, slot);
                let canary_val =
                    canary_eng.compute_canary(slot_phys as u64, cls_idx as u64, s.epoch);
                let tail_ptr = (slot_phys + slot_size - PHYSICAL_CANARY_BYTES) as *mut u8;
                core::ptr::copy_nonoverlapping(
                    canary_val.to_le_bytes().as_ptr(),
                    tail_ptr,
                    PHYSICAL_CANARY_BYTES,
                );
            } else {
                AomeSlabMeta::clear_bit(&mut s.canary_bitmap, slot);
            }
            if (flags & ALLOC_FLAG_POISON_ON_FREE) != 0 || (flags & ALLOC_FLAG_ZERO_ON_FREE) != 0 {
                AomeSlabMeta::set_bit(&mut s.poison_bitmap, slot);
            } else {
                AomeSlabMeta::clear_bit(&mut s.poison_bitmap, slot);
            }
            if (flags & ALLOC_FLAG_QUARANTINE_ON_FREE) != 0 {
                AomeSlabMeta::set_bit(&mut s.quarantine_flag_bitmap, slot);
            } else {
                AomeSlabMeta::clear_bit(&mut s.quarantine_flag_bitmap, slot);
            }

            self.total_allocs += 1;
            Ok((slot_phys, owner_node))
        } else {
            let empty_idx = (0..MAX_LARGE)
                .find(|&i| self.large[i].base_phys == 0)
                .ok_or(AimaError::CapacityExceeded)?;
            let aligned_bytes = bytes.checked_add(PAGE_SIZE - 1).ok_or(AimaError::InvalidSize)?;
            let frames = aligned_bytes / PAGE_SIZE;
            let frames_u32 = u32::try_from(frames).map_err(|_| AimaError::InvalidSize)?;
            let req_bytes_u32 = u32::try_from(bytes).map_err(|_| AimaError::InvalidSize)?;
            let zero_bytes = frames.checked_mul(PAGE_SIZE).ok_or(AimaError::InvalidSize)?;
            let aligned_align = align.checked_add(PAGE_SIZE - 1).ok_or(AimaError::InvalidAlignment)?;
            let align_frames = (aligned_align / PAGE_SIZE).max(1);
            let (phys, actual_node) = backing
                .alloc_extent_on_node(frames, align_frames, preferred_node)
                .ok_or(AimaError::OutOfMemory)?;
            if (flags & ALLOC_FLAG_ZERO_ON_ALLOC) != 0 {
                core::ptr::write_bytes(phys as *mut u8, 0, zero_bytes);
            }
            self.large[empty_idx] = AomeLargeMeta {
                base_phys: phys as u64,
                frames: frames_u32,
                requested_bytes: req_bytes_u32,
                flags,
                node_id: actual_node,
                quarantined: false,
            };
            self.total_allocs += 1;
            Ok((phys, actual_node))
        }
    }

    pub unsafe fn kfree<B: KernelFrameBacking, const DIAG_CAP: usize>(
        &mut self,
        backing: &mut B,
        phys: usize,
        canary_eng: &SmmCanaryEngine,
        diag: &mut SafetyDiagnosticRing<DIAG_CAP>,
        tick: u64,
    ) -> AimaResult<usize> {
        let (bytes, _node) =
            self.kfree_with_flags_node(backing, phys, 0, canary_eng, diag, tick)?;
        Ok(bytes)
    }

    pub unsafe fn kfree_on_node<B: KernelFrameBacking, const DIAG_CAP: usize>(
        &mut self,
        backing: &mut B,
        phys: usize,
        canary_eng: &SmmCanaryEngine,
        diag: &mut SafetyDiagnosticRing<DIAG_CAP>,
        tick: u64,
    ) -> AimaResult<(usize, u8)> {
        self.kfree_with_flags_node(backing, phys, 0, canary_eng, diag, tick)
    }

    pub unsafe fn kfree_with_flags<B: KernelFrameBacking, const DIAG_CAP: usize>(
        &mut self,
        backing: &mut B,
        phys: usize,
        extra_flags: u32,
        canary_eng: &SmmCanaryEngine,
        diag: &mut SafetyDiagnosticRing<DIAG_CAP>,
        tick: u64,
    ) -> AimaResult<usize> {
        let (bytes, _node) =
            self.kfree_with_flags_node(backing, phys, extra_flags, canary_eng, diag, tick)?;
        Ok(bytes)
    }

    pub unsafe fn kfree_with_flags_node<B: KernelFrameBacking, const DIAG_CAP: usize>(
        &mut self,
        backing: &mut B,
        phys: usize,
        extra_flags: u32,
        canary_eng: &SmmCanaryEngine,
        diag: &mut SafetyDiagnosticRing<DIAG_CAP>,
        tick: u64,
    ) -> AimaResult<(usize, u8)> {
        if phys == 0 {
            return Err(AimaError::InvalidAddress);
        }

        // 1. Check small-object slabs first.
        for i in 0..MAX_SLABS {
            let s = &self.slabs[i];
            if s.head_phys == 0 {
                continue;
            }
            let start = s.head_phys as usize;
            let total_bytes = (s.frame_count as usize) * PAGE_SIZE;
            let slab_end = start.saturating_add(total_bytes);
            if phys >= start && phys < slab_end {
                let slot_size = SIZE_CLASSES[s.class_idx as usize];
                let off = phys - start;
                if (off % slot_size) != 0 {
                    diag.record(
                        SafetyViolationKind::BoundsViolation,
                        SubsystemTag::Aome,
                        phys as u64,
                        tick,
                    );
                    return Err(AimaError::InvalidAddress);
                }
                let slot = off / slot_size;
                if slot >= s.total_slots as usize {
                    return Err(AimaError::InvalidAddress);
                }
                if AomeSlabMeta::bit_is_set(&s.quarantine_bitmap, slot) {
                    diag.record(
                        SafetyViolationKind::UseAfterFree,
                        SubsystemTag::Smm,
                        phys as u64,
                        tick,
                    );
                    return Err(AimaError::UseAfterFree);
                }
                if !AomeSlabMeta::bit_is_set(&s.used_bitmap, slot) {
                    diag.record(
                        SafetyViolationKind::DoubleFree,
                        SubsystemTag::Aome,
                        phys as u64,
                        tick,
                    );
                    return Err(AimaError::DoubleFree);
                }

                if AomeSlabMeta::bit_is_set(&s.canary_bitmap, slot) {
                    let mut buf = [0u8; PHYSICAL_CANARY_BYTES];
                    let tail_ptr = (phys + slot_size - PHYSICAL_CANARY_BYTES) as *const u8;
                    core::ptr::copy_nonoverlapping(tail_ptr, buf.as_mut_ptr(), PHYSICAL_CANARY_BYTES);
                    let observed = u64::from_le_bytes(buf);
                    if canary_eng
                        .verify_canary(observed, phys as u64, s.class_idx as u64, s.epoch)
                        .is_err()
                    {
                        diag.record(
                            SafetyViolationKind::CanaryMismatch,
                            SubsystemTag::Smm,
                            phys as u64,
                            tick,
                        );
                        return Err(AimaError::CanaryMismatch);
                    }
                }

                let owner_node = s.node_id;
                let s_mut = &mut self.slabs[i];
                AomeSlabMeta::clear_bit(&mut s_mut.used_bitmap, slot);
                if (extra_flags & ALLOC_FLAG_POISON_ON_FREE) != 0 {
                    core::ptr::write_bytes(phys as *mut u8, POISON_BYTE, slot_size);
                } else if AomeSlabMeta::bit_is_set(&s_mut.poison_bitmap, slot)
                    || (extra_flags & ALLOC_FLAG_ZERO_ON_FREE) != 0
                {
                    core::ptr::write_bytes(phys as *mut u8, 0, slot_size);
                }

                if AomeSlabMeta::bit_is_set(&s_mut.quarantine_flag_bitmap, slot)
                    || (extra_flags & ALLOC_FLAG_QUARANTINE_ON_FREE) != 0
                {
                    AomeSlabMeta::clear_bit(&mut s_mut.quarantine_flag_bitmap, slot);
                    AomeSlabMeta::set_bit(&mut s_mut.quarantine_bitmap, slot);
                } else {
                    s_mut.free_slots += 1;
                }

                self.total_frees += 1;

                if s_mut.free_slots == s_mut.total_slots && s_mut.quarantined_count() == 0 {
                    let slab_phys = s_mut.head_phys as usize;
                    let slab_frames = s_mut.frame_count as usize;
                    *s_mut = AomeSlabMeta::EMPTY;
                    backing.free_extent(slab_phys, slab_frames);
                }
                return Ok((slot_size, owner_node));
            }
        }

        // 2. Check large-object extents.
        for i in 0..MAX_LARGE {
            let l = &mut self.large[i];
            if l.base_phys as usize == phys {
                if l.quarantined {
                    diag.record(
                        SafetyViolationKind::UseAfterFree,
                        SubsystemTag::Smm,
                        phys as u64,
                        tick,
                    );
                    return Err(AimaError::UseAfterFree);
                }
                let eff_flags = l.flags | extra_flags;
                let bytes = l.requested_bytes as usize;
                let frames = l.frames as usize;
                let span_bytes = frames.checked_mul(PAGE_SIZE).ok_or(AimaError::InvalidSize)?;
                let owner_node = l.node_id;
                if (eff_flags & ALLOC_FLAG_POISON_ON_FREE) != 0 {
                    core::ptr::write_bytes(phys as *mut u8, POISON_BYTE, span_bytes);
                } else if (eff_flags & ALLOC_FLAG_ZERO_ON_FREE) != 0 {
                    core::ptr::write_bytes(phys as *mut u8, 0, span_bytes);
                }
                self.total_frees += 1;
                if (eff_flags & ALLOC_FLAG_QUARANTINE_ON_FREE) != 0 {
                    l.quarantined = true;
                } else {
                    *l = AomeLargeMeta::EMPTY;
                    backing.free_extent(phys, frames);
                }
                return Ok((bytes, owner_node));
            }
        }

        diag.record(
            SafetyViolationKind::DoubleFree,
            SubsystemTag::Aome,
            phys as u64,
            tick,
        );
        Err(AimaError::DoubleFree)
    }

    pub unsafe fn reclaim_quarantine<B: KernelFrameBacking>(&mut self, backing: &mut B) -> usize {
        let mut reclaimed = 0usize;
        for i in 0..MAX_SLABS {
            let s = &mut self.slabs[i];
            if s.head_phys == 0 {
                continue;
            }
            for w in 0..4 {
                let q = s.quarantine_bitmap[w];
                if q != 0 {
                    let cnt = q.count_ones() as usize;
                    s.quarantine_bitmap[w] = 0;
                    s.free_slots += cnt as u16;
                    reclaimed += cnt;
                }
            }
            if s.free_slots == s.total_slots && s.quarantined_count() == 0 {
                let phys = s.head_phys as usize;
                let frames = s.frame_count as usize;
                *s = AomeSlabMeta::EMPTY;
                backing.free_extent(phys, frames);
            }
        }
        for i in 0..MAX_LARGE {
            let l = &mut self.large[i];
            if l.base_phys != 0 && l.quarantined {
                let phys = l.base_phys as usize;
                let frames = l.frames as usize;
                *l = AomeLargeMeta::EMPTY;
                backing.free_extent(phys, frames);
                reclaimed += 1;
            }
        }
        reclaimed
    }

    pub fn stats(&self) -> AomePoolStats {
        let mut active_slabs = 0usize;
        let mut active_small_objects = 0usize;
        let mut quarantined_objects = 0usize;
        for s in &self.slabs {
            if s.head_phys != 0 {
                active_slabs += 1;
                for w in 0..4 {
                    active_small_objects += s.used_bitmap[w].count_ones() as usize;
                }
                quarantined_objects += s.quarantined_count();
            }
        }
        let mut active_large_objects = 0usize;
        for l in &self.large {
            if l.base_phys != 0 {
                if l.quarantined {
                    quarantined_objects += 1;
                } else {
                    active_large_objects += 1;
                }
            }
        }
        AomePoolStats {
            active_slabs,
            active_small_objects,
            active_large_objects,
            quarantined_objects,
            total_allocs: self.total_allocs,
            total_frees: self.total_frees,
        }
    }

    pub fn slab_node_for_addr(&self, phys: usize) -> Option<u8> {
        for s in &self.slabs {
            if s.head_phys != 0 {
                let start = s.head_phys as usize;
                let len = (s.frame_count as usize) * PAGE_SIZE;
                if phys >= start && phys < start + len {
                    return Some(s.node_id);
                }
            }
        }
        for l in &self.large {
            if l.base_phys as usize == phys {
                return Some(l.node_id);
            }
        }
        None
    }
}
