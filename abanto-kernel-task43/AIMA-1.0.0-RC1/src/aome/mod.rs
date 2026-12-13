//! AOME — Abanto Object Memory Engine
//! Typed & sized object allocator with out-of-band bitmaps, sharded per-CPU
//! magazines & active slabs, O(1) generational quarantine, physical + out-of-band
//! salted boundary canaries, and NUMA-aware AFPM large objects.

pub mod size_class;

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::ops::BitOr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::afpm::{AfpmAllocFlags, AfpmArena, AfpmExtent};
use crate::anme::{AnmeEngine, PlacementPolicy};
use crate::common::{portable_ctz64, splitmix64, CpuId, NumaNodeId, PAGE_SIZE, PhysAddr};
use crate::error::{AimaError, AimaResult};
use crate::hal::AimaHal;
use crate::smp::{IrqTicketLock, IrqTicketLockStats};

pub use size_class::{
    MAX_SLOTS_PER_SLAB, PHYSICAL_CANARY_BYTES, SIZE_CLASSES, select_size_class,
    select_size_class_with_canary, slab_geometry_for_class,
};

const POISON_PATTERN_BYTE: u8 = 0xA5;
const ZERO_PAGE_BUF: [u8; PAGE_SIZE] = [0u8; PAGE_SIZE];
const POISON_PAGE_BUF: [u8; PAGE_SIZE] = [POISON_PATTERN_BYTE; PAGE_SIZE];
const DIR_SHARD_COUNT: usize = 64;

/// Behavioral flags for AOME object allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AomeObjectFlags(pub u8);

impl AomeObjectFlags {
    pub const NONE: Self = Self(0);
    pub const ZERO_ON_ALLOC: Self = Self(1 << 0);
    pub const POISON_ON_FREE: Self = Self(1 << 1);
    pub const CANARY_GUARD: Self = Self(1 << 2);
    pub const QUARANTINE_ON_FREE: Self = Self(1 << 3);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl BitOr for AomeObjectFlags {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

/// Handle representing an allocated AOME object (small slab or large AFPM extent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AomeObjectHandle {
    pub id: u64,
    pub size_class: Option<u8>,
    pub requested_bytes: usize,
    pub allocated_bytes: usize,
    pub backing_phys: PhysAddr,
    pub slab_id: u32,
    pub slot_idx: u16,
    pub node_id: NumaNodeId,
    pub flags: AomeObjectFlags,
}

/// Quantitative fragmentation & usage report for AOME pools.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AomeFragmentationReport {
    pub total_slab_bytes: usize,
    pub used_payload_bytes: usize,
    pub internal_waste_bytes: usize,
    pub external_free_slab_bytes: usize,
    pub internal_fragmentation_pct: f64,
    pub external_fragmentation_pct: f64,
    pub active_slabs: usize,
    pub active_small_objects: usize,
    pub active_large_objects: usize,
    pub quarantined_slots: usize,
}

#[derive(Debug, Clone, Copy)]
struct QuarantineSlot {
    slab_id: u32,
    slot_idx: u16,
}

impl QuarantineSlot {
    #[inline]
    const fn lookup_key(slab_id: u32, slot_idx: u16) -> u64 {
        ((slab_id as u64) << 16) | (slot_idx as u64)
    }
}

/// Bounded O(1) FIFO Generational Quarantine with companion `HashSet` membership check.
#[derive(Debug)]
pub struct GenerationalQuarantine {
    capacity: usize,
    ring: VecDeque<QuarantineSlot>,
    lookup: HashSet<u64>,
    total_quarantined: u64,
    total_evicted: u64,
}

impl GenerationalQuarantine {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            ring: VecDeque::with_capacity(capacity),
            lookup: HashSet::with_capacity(capacity),
            total_quarantined: 0,
            total_evicted: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ring.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    #[inline]
    pub fn is_quarantined(&self, slab_id: u32, slot_idx: u16) -> bool {
        self.lookup
            .contains(&QuarantineSlot::lookup_key(slab_id, slot_idx))
    }

    /// Pushes a slot into quarantine, optionally evicting the oldest if at capacity.
    fn push(&mut self, slot: QuarantineSlot) -> Option<QuarantineSlot> {
        if self.capacity == 0 {
            return Some(slot);
        }
        let evicted = if self.ring.len() >= self.capacity {
            self.ring.pop_front().inspect(|old| {
                self.lookup
                    .remove(&QuarantineSlot::lookup_key(old.slab_id, old.slot_idx));
                self.total_evicted += 1;
            })
        } else {
            None
        };
        self.lookup
            .insert(QuarantineSlot::lookup_key(slot.slab_id, slot.slot_idx));
        self.ring.push_back(slot);
        self.total_quarantined += 1;
        evicted
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.total_quarantined, self.total_evicted)
    }
}

#[derive(Debug)]
struct SlabPage {
    class_idx: u8,
    obj_size: usize,
    capacity: usize,
    extent: AfpmExtent,
    /// Out-of-band bitmap (`1` = currently available for alloc, `0` = allocated, quarantined, or cached).
    free_bitmap: [u64; 4],
    allocated_bitmap: [u64; 4],
    quarantined_bitmap: [u64; 4],
    refcounts: Vec<u16>,
    expected_canaries: Vec<u64>,
    object_ids: Vec<u64>,
    requested_sizes: Vec<usize>,
    flags_per_slot: Vec<AomeObjectFlags>,
    in_use: usize,
    quarantined: usize,
    in_magazine: usize,
    reclaimed: bool,
    free_hint: u8,
}

impl SlabPage {
    fn new(class_idx: u8, extent: AfpmExtent) -> Self {
        let obj_size = SIZE_CLASSES[class_idx as usize];
        let (_, capacity) = slab_geometry_for_class(class_idx as usize);
        let mut free_bitmap = [0u64; 4];
        for slot in 0..capacity {
            free_bitmap[slot >> 6] |= 1u64 << (slot & 63);
        }
        Self {
            class_idx,
            obj_size,
            capacity,
            extent,
            free_bitmap,
            allocated_bitmap: [0u64; 4],
            quarantined_bitmap: [0u64; 4],
            refcounts: vec![0; capacity],
            expected_canaries: vec![0; capacity],
            object_ids: vec![0; capacity],
            requested_sizes: vec![0; capacity],
            flags_per_slot: vec![AomeObjectFlags::NONE; capacity],
            in_use: 0,
            quarantined: 0,
            in_magazine: 0,
            reclaimed: false,
            free_hint: 0,
        }
    }

    #[inline]
    fn slot_phys(&self, slot_idx: u16) -> PhysAddr {
        PhysAddr(self.extent.base_phys().0 + (slot_idx as u64) * (self.obj_size as u64))
    }

    #[inline]
    fn is_allocated(&self, slot_idx: u16) -> bool {
        let s = slot_idx as usize;
        s < self.capacity && (self.allocated_bitmap[s >> 6] & (1u64 << (s & 63))) != 0
    }

    #[inline]
    fn is_quarantined(&self, slot_idx: u16) -> bool {
        let s = slot_idx as usize;
        s < self.capacity && (self.quarantined_bitmap[s >> 6] & (1u64 << (s & 63))) != 0
    }

    #[inline]
    fn alloc_free_slot(&mut self) -> Option<u16> {
        let start_w = (self.free_hint as usize) >> 6;
        for step in 0..4 {
            let w = (start_w + step) & 3;
            let word = self.free_bitmap[w];
            if word != 0 {
                let b = portable_ctz64(word) as usize;
                let slot = (w << 6) | b;
                if slot < self.capacity {
                    let mask = 1u64 << b;
                    self.free_bitmap[w] &= !mask;
                    self.allocated_bitmap[w] |= mask;
                    self.in_use += 1;
                    self.free_hint = ((slot + 1) % self.capacity) as u8;
                    return Some(slot as u16);
                }
            }
        }
        None
    }

    #[inline]
    fn activate_magazine_slot(&mut self, slot_idx: u16) -> bool {
        let s = slot_idx as usize;
        if self.reclaimed || s >= self.capacity {
            return false;
        }
        let w = s >> 6;
        let mask = 1u64 << (s & 63);
        if (self.allocated_bitmap[w] & mask) != 0 || (self.quarantined_bitmap[w] & mask) != 0 {
            return false;
        }
        self.free_bitmap[w] &= !mask;
        self.allocated_bitmap[w] |= mask;
        self.in_use += 1;
        self.in_magazine = self.in_magazine.saturating_sub(1);
        true
    }

    #[inline]
    fn mark_freed(&mut self, slot_idx: u16, put_quarantine: bool, reserve_for_magazine: bool) {
        let s = slot_idx as usize;
        let w = s >> 6;
        let mask = 1u64 << (s & 63);
        self.allocated_bitmap[w] &= !mask;
        self.refcounts[s] = 0;
        self.requested_sizes[s] = 0;
        self.flags_per_slot[s] = AomeObjectFlags::NONE;
        self.in_use -= 1;
        if put_quarantine {
            self.quarantined_bitmap[w] |= mask;
            self.quarantined += 1;
        } else if reserve_for_magazine {
            self.in_magazine += 1;
        } else {
            self.free_bitmap[w] |= mask;
        }
    }

    #[inline]
    fn release_from_quarantine(&mut self, slot_idx: u16) {
        let s = slot_idx as usize;
        let w = s >> 6;
        let mask = 1u64 << (s & 63);
        self.quarantined_bitmap[w] &= !mask;
        self.free_bitmap[w] |= mask;
        self.quarantined = self.quarantined.saturating_sub(1);
    }
}

#[derive(Debug, Clone)]
struct PerCpuMagazine {
    caches: Vec<Vec<(u32, u16)>>,
    limit_per_class: usize,
    hits: u64,
    misses: u64,
}

impl PerCpuMagazine {
    fn new(limit_per_class: usize) -> Self {
        Self {
            caches: vec![Vec::with_capacity(limit_per_class.min(32)); SIZE_CLASSES.len()],
            limit_per_class,
            hits: 0,
            misses: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct LargeObjectMeta {
    extent: AfpmExtent,
    requested_bytes: usize,
    canary: u64,
    flags: AomeObjectFlags,
    refcount: u64,
}

#[inline]
const fn compute_canary(salt: u64, phys: PhysAddr, class_marker: u64, obj_id: u64) -> u64 {
    let mixed = phys.0 ^ (class_marker.wrapping_shl(40)) ^ obj_id.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    splitmix64(salt ^ mixed)
}

#[inline]
fn compute_large_geometry(bytes: usize, align: usize, with_canary: bool) -> AimaResult<(usize, usize)> {
    if bytes == 0 {
        return Err(AimaError::InvalidSize);
    }
    let eff_align = align.max(1);
    if !eff_align.is_power_of_two() {
        return Err(AimaError::InvalidAlignment);
    }
    let total_bytes = if with_canary {
        bytes
            .checked_add(PHYSICAL_CANARY_BYTES)
            .ok_or(AimaError::InvalidSize)?
    } else {
        bytes
    };
    let frames = total_bytes
        .checked_add(PAGE_SIZE - 1)
        .ok_or(AimaError::InvalidSize)?
        / PAGE_SIZE;
    let align_bytes = eff_align.max(PAGE_SIZE);
    let align_frames = align_bytes / PAGE_SIZE;
    Ok((frames, align_frames))
}

#[inline]
fn init_slot_physical_memory(
    hal: &dyn AimaHal,
    phys: PhysAddr,
    requested_bytes: usize,
    canary: u64,
    flags: AomeObjectFlags,
) -> AimaResult<()> {
    if flags.contains(AomeObjectFlags::ZERO_ON_ALLOC) {
        hal.phys_write(phys, &ZERO_PAGE_BUF[..requested_bytes])?;
    }
    if flags.contains(AomeObjectFlags::CANARY_GUARD) {
        hal.phys_write_u64(PhysAddr(phys.0 + requested_bytes as u64), canary)?;
    }
    Ok(())
}

#[inline]
fn verify_physical_canary(
    hal: &dyn AimaHal,
    phys: PhysAddr,
    requested_bytes: usize,
    expected: u64,
) -> AimaResult<()> {
    let observed = hal.phys_read_u64(PhysAddr(phys.0 + requested_bytes as u64))?;
    if observed != expected {
        return Err(AimaError::CanaryMismatch);
    }
    Ok(())
}

/// Standalone single-owner AOME engine coordinating per-CPU caches, slabs, quarantine,
/// physical + out-of-band boundary canaries, and large AFPM extents.
#[derive(Debug)]
pub struct AomeEngine {
    slabs: Vec<Option<SlabPage>>,
    class_slabs: Vec<Vec<u32>>,
    large_objects: BTreeMap<u64, LargeObjectMeta>,
    cpu_magazines: Vec<PerCpuMagazine>,
    quarantine: GenerationalQuarantine,
    canary_salt: u64,
    next_id: u64,
    total_allocs: u64,
    total_frees: u64,
    active_small_objects: usize,
}

impl AomeEngine {
    pub fn new(cpu_count: usize, quarantine_capacity: usize, canary_salt: u64) -> Self {
        let cpus = cpu_count.max(1);
        let mut cpu_magazines = Vec::with_capacity(cpus);
        for _ in 0..cpus {
            cpu_magazines.push(PerCpuMagazine::new(32));
        }
        Self {
            slabs: Vec::new(),
            class_slabs: vec![Vec::new(); SIZE_CLASSES.len()],
            large_objects: BTreeMap::new(),
            cpu_magazines,
            quarantine: GenerationalQuarantine::new(quarantine_capacity),
            canary_salt,
            next_id: 1,
            total_allocs: 0,
            total_frees: 0,
            active_small_objects: 0,
        }
    }

    #[inline]
    const fn compute_canary(salt: u64, phys: PhysAddr, class_marker: u64, obj_id: u64) -> u64 {
        compute_canary(salt, phys, class_marker, obj_id)
    }

    #[inline]
    fn cpu_slot(&self, cpu: CpuId) -> usize {
        (cpu.0 as usize) % self.cpu_magazines.len()
    }

    /// Allocates an object of `bytes` with `align` power-of-two alignment from a single `AfpmArena`.
    pub fn alloc(
        &mut self,
        arena: &mut AfpmArena,
        hal: &dyn AimaHal,
        cpu: CpuId,
        bytes: usize,
        align: usize,
        flags: AomeObjectFlags,
    ) -> AimaResult<AomeObjectHandle> {
        let with_canary = flags.contains(AomeObjectFlags::CANARY_GUARD);
        let class_opt = select_size_class_with_canary(bytes, align, with_canary)?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);

        let Some(class_idx) = class_opt else {
            let (frames, align_frames) = compute_large_geometry(bytes, align, with_canary)?;
            let afpm_flags = if flags.contains(AomeObjectFlags::ZERO_ON_ALLOC) {
                AfpmAllocFlags::ZEROED
            } else {
                AfpmAllocFlags::NONE
            };
            let extent = arena.allocate(frames, align_frames, None, afpm_flags, Some(hal))?;
            let canary = Self::compute_canary(self.canary_salt, extent.base_phys(), 0xFF, id);
            if with_canary {
                if let Err(e) = hal.phys_write_u64(
                    PhysAddr(extent.base_phys().0 + bytes as u64),
                    canary,
                ) {
                    let _ = arena.deallocate(extent.base_pfn);
                    return Err(e);
                }
            }
            self.large_objects.insert(
                id,
                LargeObjectMeta {
                    extent,
                    requested_bytes: bytes,
                    canary,
                    flags,
                    refcount: 1,
                },
            );
            self.total_allocs += 1;
            return Ok(AomeObjectHandle {
                id,
                size_class: None,
                requested_bytes: bytes,
                allocated_bytes: extent.size_bytes(),
                backing_phys: extent.base_phys(),
                slab_id: u32::MAX,
                slot_idx: 0,
                node_id: extent.node_id,
                flags,
            });
        };

        let cpu_idx = self.cpu_slot(cpu);
        let obj_size = SIZE_CLASSES[class_idx];

        // 1. Check per-CPU magazine fast path first.
        if let Some((cached_slab, cached_slot)) = self.cpu_magazines[cpu_idx].caches[class_idx].pop()
        {
            if let Some(Some(slab)) = self.slabs.get_mut(cached_slab as usize) {
                if slab.activate_magazine_slot(cached_slot) {
                    let s = cached_slot as usize;
                    let phys = slab.slot_phys(cached_slot);
                    let canary = Self::compute_canary(self.canary_salt, phys, class_idx as u64, id);
                    slab.refcounts[s] = 1;
                    slab.object_ids[s] = id;
                    slab.requested_sizes[s] = bytes;
                    slab.flags_per_slot[s] = flags;
                    slab.expected_canaries[s] = canary;
                    let node_id = slab.extent.node_id;

                    self.cpu_magazines[cpu_idx].hits += 1;
                    self.total_allocs += 1;
                    self.active_small_objects += 1;

                    init_slot_physical_memory(hal, phys, bytes, canary, flags)?;
                    return Ok(AomeObjectHandle {
                        id,
                        size_class: Some(class_idx as u8),
                        requested_bytes: bytes,
                        allocated_bytes: obj_size,
                        backing_phys: phys,
                        slab_id: cached_slab,
                        slot_idx: cached_slot,
                        node_id,
                        flags,
                    });
                }
            }
        }
        self.cpu_magazines[cpu_idx].misses += 1;

        // 2. Allocate from existing partial slab in this size class.
        let mut chosen: Option<(u32, u16, PhysAddr, NumaNodeId, u64)> = None;
        for &sid in &self.class_slabs[class_idx] {
            if let Some(Some(slab)) = self.slabs.get_mut(sid as usize) {
                if let Some(slot) = slab.alloc_free_slot() {
                    let s = slot as usize;
                    let phys = slab.slot_phys(slot);
                    let canary =
                        Self::compute_canary(self.canary_salt, phys, class_idx as u64, id);
                    slab.refcounts[s] = 1;
                    slab.object_ids[s] = id;
                    slab.requested_sizes[s] = bytes;
                    slab.flags_per_slot[s] = flags;
                    slab.expected_canaries[s] = canary;
                    chosen = Some((sid, slot, phys, slab.extent.node_id, canary));
                    break;
                }
            }
        }

        // 3. Grow a fresh slab from AFPM if all existing slabs are full.
        let (slab_id, slot_idx, phys, node_id, canary) = match chosen {
            Some(v) => v,
            None => {
                let (frames, _) = slab_geometry_for_class(class_idx);
                let extent = arena.allocate(frames, 1, None, AfpmAllocFlags::NONE, None)?;
                let mut slab = SlabPage::new(class_idx as u8, extent);
                let slot = slab.alloc_free_slot().ok_or(AimaError::OutOfMemory)?;
                let s = slot as usize;
                let phys = slab.slot_phys(slot);
                let canary = Self::compute_canary(self.canary_salt, phys, class_idx as u64, id);
                slab.refcounts[s] = 1;
                slab.object_ids[s] = id;
                slab.requested_sizes[s] = bytes;
                slab.flags_per_slot[s] = flags;
                slab.expected_canaries[s] = canary;
                let sid = self.slabs.len() as u32;
                let node_id = slab.extent.node_id;
                self.slabs.push(Some(slab));
                self.class_slabs[class_idx].push(sid);
                (sid, slot, phys, node_id, canary)
            }
        };

        init_slot_physical_memory(hal, phys, bytes, canary, flags)?;
        self.total_allocs += 1;
        self.active_small_objects += 1;

        Ok(AomeObjectHandle {
            id,
            size_class: Some(class_idx as u8),
            requested_bytes: bytes,
            allocated_bytes: obj_size,
            backing_phys: phys,
            slab_id,
            slot_idx,
            node_id,
            flags,
        })
    }

    /// Frees an AOME object handle, validating double-free, UAF quarantine, and physical + out-of-band canary integrity.
    pub fn free(
        &mut self,
        arena: &mut AfpmArena,
        hal: &dyn AimaHal,
        cpu: CpuId,
        handle: &AomeObjectHandle,
    ) -> AimaResult<()> {
        let Some(class_u8) = handle.size_class else {
            let (expected, req_bytes, check_phys_canary, base_phys, decref_only) = {
                let meta = self
                    .large_objects
                    .get_mut(&handle.id)
                    .ok_or(AimaError::DoubleFree)?;
                let expected = Self::compute_canary(
                    self.canary_salt,
                    meta.extent.base_phys(),
                    0xFF,
                    handle.id,
                );
                if meta.canary != expected {
                    return Err(AimaError::CanaryMismatch);
                }
                let check_phys = (meta.flags | handle.flags).contains(AomeObjectFlags::CANARY_GUARD);
                let decref_only = meta.refcount > 1;
                (
                    expected,
                    meta.requested_bytes,
                    check_phys,
                    meta.extent.base_phys(),
                    decref_only,
                )
            };
            if check_phys_canary {
                verify_physical_canary(hal, base_phys, req_bytes, expected)?;
            }
            if decref_only {
                if let Some(meta) = self.large_objects.get_mut(&handle.id) {
                    meta.refcount -= 1;
                }
                return Ok(());
            }
            let removed = self.large_objects.remove(&handle.id).ok_or(AimaError::DoubleFree)?;
            let _ = arena.deallocate(removed.extent.base_pfn)?;
            self.total_frees += 1;
            return Ok(());
        };

        let class_idx = class_u8 as usize;
        if class_idx >= SIZE_CLASSES.len() {
            return Err(AimaError::InvalidAddress);
        }

        if self.quarantine.is_quarantined(handle.slab_id, handle.slot_idx) {
            return Err(AimaError::UseAfterFree);
        }

        let (phys, obj_size, req_bytes, stored_flags, expected_canary, obj_refcount) = {
            let slab = self
                .slabs
                .get(handle.slab_id as usize)
                .and_then(|s| s.as_ref())
                .ok_or(AimaError::InvalidAddress)?;

            let s = handle.slot_idx as usize;
            if s >= slab.capacity || slab.class_idx != class_u8 {
                return Err(AimaError::InvalidAddress);
            }
            if !slab.is_allocated(handle.slot_idx) {
                return Err(AimaError::DoubleFree);
            }
            if slab.object_ids[s] != handle.id {
                return Err(AimaError::UseAfterFree);
            }

            let phys = slab.slot_phys(handle.slot_idx);
            let expected = Self::compute_canary(self.canary_salt, phys, class_idx as u64, handle.id);
            if slab.expected_canaries[s] != expected {
                return Err(AimaError::CanaryMismatch);
            }
            (
                phys,
                slab.obj_size,
                slab.requested_sizes[s],
                slab.flags_per_slot[s],
                expected,
                slab.refcounts[s],
            )
        };

        if (stored_flags | handle.flags).contains(AomeObjectFlags::CANARY_GUARD) {
            verify_physical_canary(hal, phys, req_bytes, expected_canary)?;
        }

        if obj_refcount > 1 {
            if let Some(Some(slab)) = self.slabs.get_mut(handle.slab_id as usize) {
                slab.refcounts[handle.slot_idx as usize] -= 1;
            }
            return Ok(());
        }

        let put_quarantine = (stored_flags | handle.flags).contains(AomeObjectFlags::QUARANTINE_ON_FREE)
            && self.quarantine.capacity > 0;
        let cpu_idx = self.cpu_slot(cpu);
        let can_cache = !put_quarantine
            && self.cpu_magazines[cpu_idx].caches[class_idx].len()
                < self.cpu_magazines[cpu_idx].limit_per_class;

        if let Some(Some(slab)) = self.slabs.get_mut(handle.slab_id as usize) {
            slab.mark_freed(handle.slot_idx, put_quarantine, can_cache);
        }
        self.active_small_objects -= 1;
        self.total_frees += 1;

        if (stored_flags | handle.flags).contains(AomeObjectFlags::POISON_ON_FREE) {
            hal.phys_write(phys, &POISON_PAGE_BUF[..obj_size])?;
        }

        if put_quarantine {
            if let Some(evicted) = self.quarantine.push(QuarantineSlot {
                slab_id: handle.slab_id,
                slot_idx: handle.slot_idx,
            }) {
                if let Some(Some(ev_slab)) = self.slabs.get_mut(evicted.slab_id as usize) {
                    ev_slab.release_from_quarantine(evicted.slot_idx);
                }
            }
            return Ok(());
        }

        if can_cache {
            self.cpu_magazines[cpu_idx].caches[class_idx].push((handle.slab_id, handle.slot_idx));
        }

        Ok(())
    }

    /// Writes user payload safely inside bounds and verifies live handle + physical canary first.
    pub fn write_payload(
        &self,
        hal: &dyn AimaHal,
        handle: &AomeObjectHandle,
        offset: usize,
        data: &[u8],
    ) -> AimaResult<()> {
        let end = offset.checked_add(data.len()).ok_or(AimaError::InvalidRange)?;
        if end > handle.requested_bytes {
            return Err(AimaError::InvalidRange);
        }
        self.verify_live_handle_with_hal(hal, handle)?;
        hal.phys_write(PhysAddr(handle.backing_phys.0 + (offset as u64)), data)
    }

    pub fn read_payload(
        &self,
        hal: &dyn AimaHal,
        handle: &AomeObjectHandle,
        offset: usize,
        dst: &mut [u8],
    ) -> AimaResult<()> {
        let end = offset.checked_add(dst.len()).ok_or(AimaError::InvalidRange)?;
        if end > handle.requested_bytes {
            return Err(AimaError::InvalidRange);
        }
        self.verify_live_handle_with_hal(hal, handle)?;
        hal.phys_read(PhysAddr(handle.backing_phys.0 + (offset as u64)), dst)
    }

    pub fn verify_live_handle(&self, handle: &AomeObjectHandle) -> AimaResult<()> {
        self.verify_live_handle_inner(None, handle)
    }

    pub fn verify_live_handle_with_hal(
        &self,
        hal: &dyn AimaHal,
        handle: &AomeObjectHandle,
    ) -> AimaResult<()> {
        self.verify_live_handle_inner(Some(hal), handle)
    }

    fn verify_live_handle_inner(
        &self,
        hal: Option<&dyn AimaHal>,
        handle: &AomeObjectHandle,
    ) -> AimaResult<()> {
        if let Some(class_u8) = handle.size_class {
            if self.quarantine.is_quarantined(handle.slab_id, handle.slot_idx) {
                return Err(AimaError::UseAfterFree);
            }
            let slab = self
                .slabs
                .get(handle.slab_id as usize)
                .and_then(|s| s.as_ref())
                .ok_or(AimaError::InvalidAddress)?;
            if !slab.is_allocated(handle.slot_idx) {
                return Err(AimaError::UseAfterFree);
            }
            let s = handle.slot_idx as usize;
            if slab.object_ids[s] != handle.id {
                return Err(AimaError::UseAfterFree);
            }
            let phys = slab.slot_phys(handle.slot_idx);
            let expected = Self::compute_canary(
                self.canary_salt,
                phys,
                class_u8 as u64,
                handle.id,
            );
            if slab.expected_canaries[s] != expected {
                return Err(AimaError::CanaryMismatch);
            }
            if let Some(h) = hal {
                if (slab.flags_per_slot[s] | handle.flags).contains(AomeObjectFlags::CANARY_GUARD) {
                    verify_physical_canary(h, phys, slab.requested_sizes[s], expected)?;
                }
            }
        } else {
            let meta = self
                .large_objects
                .get(&handle.id)
                .ok_or(AimaError::UseAfterFree)?;
            let expected = Self::compute_canary(
                self.canary_salt,
                meta.extent.base_phys(),
                0xFF,
                handle.id,
            );
            if meta.canary != expected {
                return Err(AimaError::CanaryMismatch);
            }
            if let Some(h) = hal {
                if (meta.flags | handle.flags).contains(AomeObjectFlags::CANARY_GUARD) {
                    verify_physical_canary(
                        h,
                        meta.extent.base_phys(),
                        meta.requested_bytes,
                        expected,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Scans every live small and large object's out-of-band & physical boundary canaries.
    pub fn audit_canaries(&self, hal: &dyn AimaHal) -> AimaResult<usize> {
        let mut checked = 0usize;
        for slab_opt in &self.slabs {
            if let Some(slab) = slab_opt {
                for s in 0..slab.capacity {
                    if slab.is_allocated(s as u16) {
                        let phys = slab.slot_phys(s as u16);
                        let expected = Self::compute_canary(
                            self.canary_salt,
                            phys,
                            slab.class_idx as u64,
                            slab.object_ids[s],
                        );
                        if slab.expected_canaries[s] != expected {
                            return Err(AimaError::CanaryMismatch);
                        }
                        if slab.flags_per_slot[s].contains(AomeObjectFlags::CANARY_GUARD) {
                            verify_physical_canary(h_or(hal), phys, slab.requested_sizes[s], expected)?;
                        }
                        checked += 1;
                    }
                }
            }
        }
        for (&id, meta) in &self.large_objects {
            let expected =
                Self::compute_canary(self.canary_salt, meta.extent.base_phys(), 0xFF, id);
            if meta.canary != expected {
                return Err(AimaError::CanaryMismatch);
            }
            if meta.flags.contains(AomeObjectFlags::CANARY_GUARD) {
                verify_physical_canary(hal, meta.extent.base_phys(), meta.requested_bytes, expected)?;
            }
            checked += 1;
        }
        Ok(checked)
    }

    pub fn inc_ref(&mut self, handle: &AomeObjectHandle) -> AimaResult<u64> {
        if handle.size_class.is_some() {
            let slab = self
                .slabs
                .get_mut(handle.slab_id as usize)
                .and_then(|s| s.as_mut())
                .ok_or(AimaError::InvalidAddress)?;
            let s = handle.slot_idx as usize;
            if !slab.is_allocated(handle.slot_idx) || slab.object_ids[s] != handle.id {
                return Err(AimaError::UseAfterFree);
            }
            slab.refcounts[s] = slab.refcounts[s]
                .checked_add(1)
                .ok_or(AimaError::RefcountOverflow)?;
            Ok(slab.refcounts[s] as u64)
        } else {
            let meta = self
                .large_objects
                .get_mut(&handle.id)
                .ok_or(AimaError::UseAfterFree)?;
            meta.refcount = meta.refcount.checked_add(1).ok_or(AimaError::RefcountOverflow)?;
            Ok(meta.refcount)
        }
    }

    pub fn inject_canary_corruption_for_test(&mut self, handle: &AomeObjectHandle) -> AimaResult<()> {
        if handle.size_class.is_some() {
            let slab = self
                .slabs
                .get_mut(handle.slab_id as usize)
                .and_then(|s| s.as_mut())
                .ok_or(AimaError::InvalidAddress)?;
            let s = handle.slot_idx as usize;
            slab.expected_canaries[s] ^= 0xDEAD_0001;
        } else {
            let meta = self
                .large_objects
                .get_mut(&handle.id)
                .ok_or(AimaError::InvalidAddress)?;
            meta.canary ^= 0xDEAD_0001;
        }
        Ok(())
    }

    /// Drains all cached per-CPU objects back into their slab bitmaps (safe CPU offline / migration).
    pub fn drain_cpu_magazine(&mut self, cpu: CpuId) -> usize {
        let cpu_idx = self.cpu_slot(cpu);
        let mut drained = 0usize;
        for vec in &mut self.cpu_magazines[cpu_idx].caches {
            while let Some((sid, slot)) = vec.pop() {
                if let Some(Some(slab)) = self.slabs.get_mut(sid as usize) {
                    let s = slot as usize;
                    slab.free_bitmap[s >> 6] |= 1u64 << (s & 63);
                    slab.in_magazine = slab.in_magazine.saturating_sub(1);
                    drained += 1;
                }
            }
        }
        drained
    }

    /// Drains all CPU magazines and returns completely empty, unquarantined slabs to a single `AfpmArena`.
    pub fn reclaim_empty_slabs(&mut self, arena: &mut AfpmArena) -> AimaResult<usize> {
        let cpu_count = self.cpu_magazines.len();
        for c in 0..cpu_count {
            let _ = self.drain_cpu_magazine(CpuId(c as u32));
        }

        let mut freed_frames = 0usize;
        for sid in 0..self.slabs.len() {
            let should_reclaim = match &self.slabs[sid] {
                Some(slab) => slab.in_use == 0 && slab.quarantined == 0 && slab.in_magazine == 0,
                None => false,
            };
            if should_reclaim {
                if let Some(slab) = self.slabs[sid].take() {
                    let class_idx = slab.class_idx as usize;
                    self.class_slabs[class_idx].retain(|&id| id != sid as u32);
                    freed_frames += arena.deallocate(slab.extent.base_pfn)?;
                }
            }
        }
        Ok(freed_frames)
    }

    /// NUMA-aware reclamation returning each empty slab directly to its owning `AnmeEngine` node arena.
    pub fn reclaim_empty_slabs_anme(&mut self, anme: &mut AnmeEngine) -> AimaResult<usize> {
        let cpu_count = self.cpu_magazines.len();
        for c in 0..cpu_count {
            let _ = self.drain_cpu_magazine(CpuId(c as u32));
        }

        let mut freed_frames = 0usize;
        for sid in 0..self.slabs.len() {
            let should_reclaim = match &self.slabs[sid] {
                Some(slab) => slab.in_use == 0 && slab.quarantined == 0 && slab.in_magazine == 0,
                None => false,
            };
            if should_reclaim {
                if let Some(slab) = self.slabs[sid].take() {
                    let class_idx = slab.class_idx as usize;
                    self.class_slabs[class_idx].retain(|&id| id != sid as u32);
                    freed_frames += anme.deallocate_extent(slab.extent)?;
                }
            }
        }
        Ok(freed_frames)
    }

    pub fn quarantine_stats(&self) -> (usize, u64, u64) {
        let (q, e) = self.quarantine.stats();
        (self.quarantine.len(), q, e)
    }

    pub fn magazine_stats(&self, cpu: CpuId) -> (u64, u64) {
        let m = &self.cpu_magazines[self.cpu_slot(cpu)];
        (m.hits, m.misses)
    }

    pub fn total_ops(&self) -> (u64, u64) {
        (self.total_allocs, self.total_frees)
    }

    pub fn fragmentation_report(&self) -> AomeFragmentationReport {
        let mut total_slab_bytes = 0usize;
        let mut used_payload_bytes = 0usize;
        let mut used_slot_bytes = 0usize;
        let mut active_slabs = 0usize;

        for slab_opt in &self.slabs {
            if let Some(slab) = slab_opt {
                active_slabs += 1;
                total_slab_bytes += slab.capacity * slab.obj_size;
                used_slot_bytes += slab.in_use * slab.obj_size;
                for (i, &req) in slab.requested_sizes.iter().enumerate() {
                    if (slab.allocated_bitmap[i >> 6] & (1u64 << (i & 63))) != 0 {
                        used_payload_bytes += req;
                    }
                }
            }
        }

        for meta in self.large_objects.values() {
            total_slab_bytes += meta.extent.size_bytes();
            used_slot_bytes += meta.extent.size_bytes();
            used_payload_bytes += meta.requested_bytes;
        }

        let internal_waste_bytes = used_slot_bytes.saturating_sub(used_payload_bytes);
        let external_free_slab_bytes = total_slab_bytes.saturating_sub(used_slot_bytes);
        let internal_fragmentation_pct = if used_slot_bytes == 0 {
            0.0
        } else {
            (internal_waste_bytes as f64) * 100.0 / (used_slot_bytes as f64)
        };
        let external_fragmentation_pct = if total_slab_bytes == 0 {
            0.0
        } else {
            (external_free_slab_bytes as f64) * 100.0 / (total_slab_bytes as f64)
        };

        AomeFragmentationReport {
            total_slab_bytes,
            used_payload_bytes,
            internal_waste_bytes,
            external_free_slab_bytes,
            internal_fragmentation_pct,
            external_fragmentation_pct,
            active_slabs,
            active_small_objects: self.active_small_objects,
            active_large_objects: self.large_objects.len(),
            quarantined_slots: self.quarantine.len(),
        }
    }
}

#[inline]
const fn h_or(hal: &dyn AimaHal) -> &dyn AimaHal {
    hal
}

// =============================================================================
// Concurrent Sharded AOME Engine (F-04, F-05, F-06)
// =============================================================================
// Fair mutual-exclusion via narrowly scoped cache-line-aligned per-CPU shards
// (`IrqTicketLock<ShardedCpuState>`), per-slab locks, and 64 directory shards.
// NOTE: `IrqTicketLock` provides fair FIFO mutual exclusion (NOT lock-free).
// Fast-path small-object allocations & frees avoid acquiring the outer `AnmeEngine`
// lock entirely unless a slab refill, large AFPM extent, or slab reclamation occurs.

#[derive(Clone)]
struct CachedSlabSlot {
    slab_id: u32,
    slot_idx: u16,
    slab: Arc<IrqTicketLock<SlabPage>>,
}

struct ShardedCpuState {
    cpu_idx: usize,
    caches: Vec<Vec<CachedSlabSlot>>,
    active_slabs: Vec<Option<(u32, Arc<IrqTicketLock<SlabPage>>)>>,
    limit_per_class: usize,
    next_obj_seq: u64,
    next_slab_seq: u32,
    hits: u64,
    misses: u64,
    total_allocs: u64,
    total_frees: u64,
}

impl ShardedCpuState {
    fn new(cpu_idx: usize, limit_per_class: usize) -> Self {
        Self {
            cpu_idx,
            caches: vec![Vec::with_capacity(limit_per_class); SIZE_CLASSES.len()],
            active_slabs: vec![None; SIZE_CLASSES.len()],
            limit_per_class,
            next_obj_seq: 1,
            next_slab_seq: 0,
            hits: 0,
            misses: 0,
            total_allocs: 0,
            total_frees: 0,
        }
    }

    #[inline]
    fn alloc_obj_id(&mut self) -> u64 {
        let seq = self.next_obj_seq;
        self.next_obj_seq = self.next_obj_seq.wrapping_add(1).max(1);
        (((self.cpu_idx as u64) + 1) << 44) | (seq & 0x0FFF_FFFF_FFFF)
    }

    #[inline]
    fn alloc_slab_id(&mut self) -> u32 {
        let seq = self.next_slab_seq;
        self.next_slab_seq = self.next_slab_seq.wrapping_add(1);
        let low = (self.cpu_idx as u32) & 63;
        let hi = ((self.cpu_idx as u32) >> 6) & 63;
        low | (hi << 6) | (seq.wrapping_shl(12))
    }
}

/// Concurrent sharded AOME engine with per-CPU magazines, per-slab locks, and NUMA-owning reclamation.
pub struct ShardedAomeEngine {
    cpu_shards: Vec<IrqTicketLock<ShardedCpuState>>,
    dir_shards: Vec<IrqTicketLock<Vec<(u32, Arc<IrqTicketLock<SlabPage>>)>>>,
    class_partials: Vec<IrqTicketLock<Vec<(u32, Arc<IrqTicketLock<SlabPage>>)>>>,
    large_objects: IrqTicketLock<BTreeMap<u64, LargeObjectMeta>>,
    quarantine: IrqTicketLock<GenerationalQuarantine>,
    quarantine_capacity: usize,
    canary_salt: u64,
    large_next_id: AtomicU64,
}

impl ShardedAomeEngine {
    pub fn new(cpu_count: usize, quarantine_capacity: usize, canary_salt: u64) -> Self {
        let cpus = cpu_count.max(1);
        let mut cpu_shards = Vec::with_capacity(cpus);
        for c in 0..cpus {
            cpu_shards.push(IrqTicketLock::new(ShardedCpuState::new(c, 32)));
        }
        let mut dir_shards = Vec::with_capacity(DIR_SHARD_COUNT);
        for _ in 0..DIR_SHARD_COUNT {
            dir_shards.push(IrqTicketLock::new(Vec::new()));
        }
        let mut class_partials = Vec::with_capacity(SIZE_CLASSES.len());
        for _ in 0..SIZE_CLASSES.len() {
            class_partials.push(IrqTicketLock::new(Vec::new()));
        }
        Self {
            cpu_shards,
            dir_shards,
            class_partials,
            large_objects: IrqTicketLock::new(BTreeMap::new()),
            quarantine: IrqTicketLock::new(GenerationalQuarantine::new(quarantine_capacity)),
            quarantine_capacity,
            canary_salt,
            large_next_id: AtomicU64::new(1u64 << 60),
        }
    }

    #[inline]
    fn cpu_slot(&self, cpu: CpuId) -> usize {
        (cpu.0 as usize) % self.cpu_shards.len()
    }

    #[inline]
    fn dir_shard_idx(slab_id: u32) -> usize {
        (slab_id as usize) & (DIR_SHARD_COUNT - 1)
    }

    fn lookup_slab(&self, slab_id: u32) -> Option<Arc<IrqTicketLock<SlabPage>>> {
        let d = self.dir_shards[Self::dir_shard_idx(slab_id)].lock();
        d.iter()
            .find(|(sid, _)| *sid == slab_id)
            .map(|(_, arc)| Arc::clone(arc))
    }

    /// Allocates an object cleanly using per-CPU shards on fast path and locking `anme` only on
    /// slab refill or large AFPM allocation.
    pub fn alloc(
        &self,
        anme: &IrqTicketLock<AnmeEngine>,
        hal: &dyn AimaHal,
        cpu: CpuId,
        bytes: usize,
        align: usize,
        flags: AomeObjectFlags,
    ) -> AimaResult<AomeObjectHandle> {
        let with_canary = flags.contains(AomeObjectFlags::CANARY_GUARD);
        let class_opt = select_size_class_with_canary(bytes, align, with_canary)?;

        let Some(class_idx) = class_opt else {
            let (frames, align_frames) = compute_large_geometry(bytes, align, with_canary)?;
            let id = self.large_next_id.fetch_add(1, Ordering::Relaxed);
            let afpm_flags = if flags.contains(AomeObjectFlags::ZERO_ON_ALLOC) {
                AfpmAllocFlags::ZEROED
            } else {
                AfpmAllocFlags::NONE
            };
            let extent = anme.lock().allocate_extent(
                hal,
                cpu,
                frames,
                align_frames,
                None,
                afpm_flags,
                PlacementPolicy::LocalFirst,
            )?;
            let canary = compute_canary(self.canary_salt, extent.base_phys(), 0xFF, id);
            if with_canary {
                if let Err(e) = hal.phys_write_u64(
                    PhysAddr(extent.base_phys().0 + bytes as u64),
                    canary,
                ) {
                    let _ = anme.lock().deallocate_extent(extent);
                    return Err(e);
                }
            }
            self.large_objects.lock().insert(
                id,
                LargeObjectMeta {
                    extent,
                    requested_bytes: bytes,
                    canary,
                    flags,
                    refcount: 1,
                },
            );
            let cpu_idx = self.cpu_slot(cpu);
            self.cpu_shards[cpu_idx].lock().total_allocs += 1;
            return Ok(AomeObjectHandle {
                id,
                size_class: None,
                requested_bytes: bytes,
                allocated_bytes: extent.size_bytes(),
                backing_phys: extent.base_phys(),
                slab_id: u32::MAX,
                slot_idx: 0,
                node_id: extent.node_id,
                flags,
            });
        };

        let cpu_idx = self.cpu_slot(cpu);
        let obj_size = SIZE_CLASSES[class_idx];

        // 1. Pop from local CPU magazine / active slab handle under per-CPU shard lock ONLY.
        let (id, mag_hit, active_slab) = {
            let mut shard = self.cpu_shards[cpu_idx].lock();
            let id = shard.alloc_obj_id();
            if let Some(cached) = shard.caches[class_idx].pop() {
                shard.hits += 1;
                shard.total_allocs += 1;
                (id, Some(cached), None)
            } else {
                shard.misses += 1;
                let active = shard.active_slabs[class_idx].clone();
                (id, None, active)
            }
        };

        // 1b. Fast magazine hit path (at most 1 slab lock held, never touches ANME).
        if let Some(cached) = mag_hit {
            let ok_info = {
                let mut slab = cached.slab.lock();
                if slab.activate_magazine_slot(cached.slot_idx) {
                    let s = cached.slot_idx as usize;
                    let phys = slab.slot_phys(cached.slot_idx);
                    let canary = compute_canary(self.canary_salt, phys, class_idx as u64, id);
                    slab.refcounts[s] = 1;
                    slab.object_ids[s] = id;
                    slab.requested_sizes[s] = bytes;
                    slab.flags_per_slot[s] = flags;
                    slab.expected_canaries[s] = canary;
                    Some((phys, slab.extent.node_id, canary))
                } else {
                    None
                }
            };
            if let Some((phys, node_id, canary)) = ok_info {
                init_slot_physical_memory(hal, phys, bytes, canary, flags)?;
                return Ok(AomeObjectHandle {
                    id,
                    size_class: Some(class_idx as u8),
                    requested_bytes: bytes,
                    allocated_bytes: obj_size,
                    backing_phys: phys,
                    slab_id: cached.slab_id,
                    slot_idx: cached.slot_idx,
                    node_id,
                    flags,
                });
            }
        }

        // 2. Try this CPU's dedicated active slab for `class_idx` (no global ANME lock).
        if let Some((sid, slab_arc)) = active_slab {
            let got = {
                let mut slab = slab_arc.lock();
                if !slab.reclaimed {
                    slab.alloc_free_slot().map(|slot| {
                        let s = slot as usize;
                        let phys = slab.slot_phys(slot);
                        let canary = compute_canary(self.canary_salt, phys, class_idx as u64, id);
                        slab.refcounts[s] = 1;
                        slab.object_ids[s] = id;
                        slab.requested_sizes[s] = bytes;
                        slab.flags_per_slot[s] = flags;
                        slab.expected_canaries[s] = canary;
                        (slot, phys, slab.extent.node_id, canary)
                    })
                } else {
                    None
                }
            };
            if let Some((slot_idx, phys, node_id, canary)) = got {
                self.cpu_shards[cpu_idx].lock().total_allocs += 1;
                init_slot_physical_memory(hal, phys, bytes, canary, flags)?;
                return Ok(AomeObjectHandle {
                    id,
                    size_class: Some(class_idx as u8),
                    requested_bytes: bytes,
                    allocated_bytes: obj_size,
                    backing_phys: phys,
                    slab_id: sid,
                    slot_idx,
                    node_id,
                    flags,
                });
            }
        }

        // 3. Try claiming a partial slab from `class_partials[class_idx]`.
        loop {
            let cand = {
                let mut pool = self.class_partials[class_idx].lock();
                pool.pop()
            };
            let Some((sid, slab_arc)) = cand else {
                break;
            };
            let got = {
                let mut slab = slab_arc.lock();
                if !slab.reclaimed {
                    slab.alloc_free_slot().map(|slot| {
                        let s = slot as usize;
                        let phys = slab.slot_phys(slot);
                        let canary = compute_canary(self.canary_salt, phys, class_idx as u64, id);
                        slab.refcounts[s] = 1;
                        slab.object_ids[s] = id;
                        slab.requested_sizes[s] = bytes;
                        slab.flags_per_slot[s] = flags;
                        slab.expected_canaries[s] = canary;
                        let has_more =
                            (slab.in_use + slab.quarantined + slab.in_magazine) < slab.capacity;
                        (slot, phys, slab.extent.node_id, canary, has_more)
                    })
                } else {
                    None
                }
            };
            if let Some((slot_idx, phys, node_id, canary, has_more)) = got {
                {
                    let mut shard = self.cpu_shards[cpu_idx].lock();
                    shard.total_allocs += 1;
                    if has_more {
                        shard.active_slabs[class_idx] = Some((sid, slab_arc));
                    }
                }
                init_slot_physical_memory(hal, phys, bytes, canary, flags)?;
                return Ok(AomeObjectHandle {
                    id,
                    size_class: Some(class_idx as u8),
                    requested_bytes: bytes,
                    allocated_bytes: obj_size,
                    backing_phys: phys,
                    slab_id: sid,
                    slot_idx,
                    node_id,
                    flags,
                });
            }
        }

        // 4. Slow refill path: lock `anme` briefly with `LocalFirst` NUMA fallback policy.
        let (frames, _) = slab_geometry_for_class(class_idx);
        let extent = anme.lock().allocate_extent(
            hal,
            cpu,
            frames,
            1,
            None,
            AfpmAllocFlags::NONE,
            PlacementPolicy::LocalFirst,
        )?;

        let mut slab = SlabPage::new(class_idx as u8, extent);
        let slot_idx = slab.alloc_free_slot().ok_or(AimaError::OutOfMemory)?;
        let s = slot_idx as usize;
        let phys = slab.slot_phys(slot_idx);
        let canary = compute_canary(self.canary_salt, phys, class_idx as u64, id);
        slab.refcounts[s] = 1;
        slab.object_ids[s] = id;
        slab.requested_sizes[s] = bytes;
        slab.flags_per_slot[s] = flags;
        slab.expected_canaries[s] = canary;
        let node_id = slab.extent.node_id;
        let has_more = slab.capacity > 1;
        let slab_arc = Arc::new(IrqTicketLock::new(slab));

        let sid = {
            let mut shard = self.cpu_shards[cpu_idx].lock();
            shard.total_allocs += 1;
            shard.alloc_slab_id()
        };

        self.dir_shards[Self::dir_shard_idx(sid)]
            .lock()
            .push((sid, Arc::clone(&slab_arc)));

        let displaced = if has_more {
            let mut shard = self.cpu_shards[cpu_idx].lock();
            shard.active_slabs[class_idx].replace((sid, slab_arc))
        } else {
            None
        };
        if let Some((old_sid, old_arc)) = displaced {
            self.class_partials[class_idx].lock().push((old_sid, old_arc));
        }

        init_slot_physical_memory(hal, phys, bytes, canary, flags)?;
        Ok(AomeObjectHandle {
            id,
            size_class: Some(class_idx as u8),
            requested_bytes: bytes,
            allocated_bytes: obj_size,
            backing_phys: phys,
            slab_id: sid,
            slot_idx,
            node_id,
            flags,
        })
    }

    pub fn free(
        &self,
        anme: &IrqTicketLock<AnmeEngine>,
        hal: &dyn AimaHal,
        cpu: CpuId,
        handle: &AomeObjectHandle,
    ) -> AimaResult<()> {
        let Some(class_u8) = handle.size_class else {
            let (expected, req_bytes, check_phys, base_phys, decref_only) = {
                let lg = self.large_objects.lock();
                let meta = lg.get(&handle.id).ok_or(AimaError::DoubleFree)?;
                let expected =
                    compute_canary(self.canary_salt, meta.extent.base_phys(), 0xFF, handle.id);
                if meta.canary != expected {
                    return Err(AimaError::CanaryMismatch);
                }
                let check_phys = (meta.flags | handle.flags).contains(AomeObjectFlags::CANARY_GUARD);
                (
                    expected,
                    meta.requested_bytes,
                    check_phys,
                    meta.extent.base_phys(),
                    meta.refcount > 1,
                )
            };
            if check_phys {
                verify_physical_canary(hal, base_phys, req_bytes, expected)?;
            }
            if decref_only {
                let mut lg = self.large_objects.lock();
                if let Some(meta) = lg.get_mut(&handle.id) {
                    meta.refcount -= 1;
                }
                return Ok(());
            }
            let removed = self
                .large_objects
                .lock()
                .remove(&handle.id)
                .ok_or(AimaError::DoubleFree)?;
            let _ = anme.lock().deallocate_extent(removed.extent)?;
            self.cpu_shards[self.cpu_slot(cpu)].lock().total_frees += 1;
            return Ok(());
        };

        let class_idx = class_u8 as usize;
        if class_idx >= SIZE_CLASSES.len() {
            return Err(AimaError::InvalidAddress);
        }

        let slab_arc = self
            .lookup_slab(handle.slab_id)
            .ok_or(AimaError::InvalidAddress)?;

        // Phase 1: Validate metadata under slab lock without holding CPU shard lock.
        let (phys, obj_size, req_bytes, stored_flags, expected_canary, refcount) = {
            let slab = slab_arc.lock();
            if slab.reclaimed {
                return Err(AimaError::InvalidAddress);
            }
            let s = handle.slot_idx as usize;
            if s >= slab.capacity || slab.class_idx != class_u8 {
                return Err(AimaError::InvalidAddress);
            }
            if slab.is_quarantined(handle.slot_idx) {
                return Err(AimaError::UseAfterFree);
            }
            if !slab.is_allocated(handle.slot_idx) {
                return Err(AimaError::DoubleFree);
            }
            if slab.object_ids[s] != handle.id {
                return Err(AimaError::UseAfterFree);
            }
            let phys = slab.slot_phys(handle.slot_idx);
            let expected = compute_canary(self.canary_salt, phys, class_idx as u64, handle.id);
            if slab.expected_canaries[s] != expected {
                return Err(AimaError::CanaryMismatch);
            }
            (
                phys,
                slab.obj_size,
                slab.requested_sizes[s],
                slab.flags_per_slot[s],
                expected,
                slab.refcounts[s],
            )
        };

        // Phase 2: Check physical trailing canary outside slab lock if CANARY_GUARD active.
        if (stored_flags | handle.flags).contains(AomeObjectFlags::CANARY_GUARD) {
            verify_physical_canary(hal, phys, req_bytes, expected_canary)?;
        }

        if refcount > 1 {
            let mut slab = slab_arc.lock();
            if slab.is_allocated(handle.slot_idx) && slab.object_ids[handle.slot_idx as usize] == handle.id {
                slab.refcounts[handle.slot_idx as usize] -= 1;
            }
            return Ok(());
        }

        let put_quarantine = (stored_flags | handle.flags)
            .contains(AomeObjectFlags::QUARANTINE_ON_FREE)
            && self.quarantine_capacity > 0;

        // Phase 3: Poison physical payload before returning slot if requested.
        if (stored_flags | handle.flags).contains(AomeObjectFlags::POISON_ON_FREE) {
            hal.phys_write(phys, &POISON_PAGE_BUF[..obj_size])?;
        }

        // Transition slot under slab lock; if non-quarantined, reserve in_magazine=1 optimistically.
        {
            let mut slab = slab_arc.lock();
            if slab.is_quarantined(handle.slot_idx) {
                return Err(AimaError::UseAfterFree);
            }
            if !slab.is_allocated(handle.slot_idx) {
                return Err(AimaError::DoubleFree);
            }
            if slab.object_ids[handle.slot_idx as usize] != handle.id {
                return Err(AimaError::UseAfterFree);
            }
            slab.mark_freed(handle.slot_idx, put_quarantine, !put_quarantine);
        }

        if put_quarantine {
            let evicted = self.quarantine.lock().push(QuarantineSlot {
                slab_id: handle.slab_id,
                slot_idx: handle.slot_idx,
            });
            if let Some(ev) = evicted {
                if let Some(ev_arc) = self.lookup_slab(ev.slab_id) {
                    ev_arc.lock().release_from_quarantine(ev.slot_idx);
                }
            }
            self.cpu_shards[self.cpu_slot(cpu)].lock().total_frees += 1;
            return Ok(());
        }

        // Try caching in CPU local magazine.
        let cached_ok = {
            let cpu_idx = self.cpu_slot(cpu);
            let mut shard = self.cpu_shards[cpu_idx].lock();
            shard.total_frees += 1;
            if shard.caches[class_idx].len() < shard.limit_per_class {
                shard.caches[class_idx].push(CachedSlabSlot {
                    slab_id: handle.slab_id,
                    slot_idx: handle.slot_idx,
                    slab: Arc::clone(&slab_arc),
                });
                true
            } else {
                false
            }
        };

        if !cached_ok {
            // Magazine full -> release slot back into slab free_bitmap and offer slab to partials.
            {
                let mut slab = slab_arc.lock();
                let s = handle.slot_idx as usize;
                slab.free_bitmap[s >> 6] |= 1u64 << (s & 63);
                slab.in_magazine = slab.in_magazine.saturating_sub(1);
            }
            self.class_partials[class_idx]
                .lock()
                .push((handle.slab_id, slab_arc));
        }

        Ok(())
    }

    pub fn write_payload(
        &self,
        hal: &dyn AimaHal,
        handle: &AomeObjectHandle,
        offset: usize,
        data: &[u8],
    ) -> AimaResult<()> {
        let end = offset.checked_add(data.len()).ok_or(AimaError::InvalidRange)?;
        if end > handle.requested_bytes {
            return Err(AimaError::InvalidRange);
        }
        self.verify_live_handle_with_hal(hal, handle)?;
        hal.phys_write(PhysAddr(handle.backing_phys.0 + (offset as u64)), data)
    }

    pub fn read_payload(
        &self,
        hal: &dyn AimaHal,
        handle: &AomeObjectHandle,
        offset: usize,
        dst: &mut [u8],
    ) -> AimaResult<()> {
        let end = offset.checked_add(dst.len()).ok_or(AimaError::InvalidRange)?;
        if end > handle.requested_bytes {
            return Err(AimaError::InvalidRange);
        }
        self.verify_live_handle_with_hal(hal, handle)?;
        hal.phys_read(PhysAddr(handle.backing_phys.0 + (offset as u64)), dst)
    }

    pub fn verify_live_handle_with_hal(
        &self,
        hal: &dyn AimaHal,
        handle: &AomeObjectHandle,
    ) -> AimaResult<()> {
        if let Some(class_u8) = handle.size_class {
            let slab_arc = self
                .lookup_slab(handle.slab_id)
                .ok_or(AimaError::InvalidAddress)?;
            let (phys, req_bytes, expected, check_phys) = {
                let slab = slab_arc.lock();
                if slab.reclaimed {
                    return Err(AimaError::UseAfterFree);
                }
                if slab.is_quarantined(handle.slot_idx) {
                    return Err(AimaError::UseAfterFree);
                }
                if !slab.is_allocated(handle.slot_idx) {
                    return Err(AimaError::UseAfterFree);
                }
                let s = handle.slot_idx as usize;
                if slab.object_ids[s] != handle.id {
                    return Err(AimaError::UseAfterFree);
                }
                let phys = slab.slot_phys(handle.slot_idx);
                let expected = compute_canary(self.canary_salt, phys, class_u8 as u64, handle.id);
                if slab.expected_canaries[s] != expected {
                    return Err(AimaError::CanaryMismatch);
                }
                let check_phys = (slab.flags_per_slot[s] | handle.flags)
                    .contains(AomeObjectFlags::CANARY_GUARD);
                (phys, slab.requested_sizes[s], expected, check_phys)
            };
            if check_phys {
                verify_physical_canary(hal, phys, req_bytes, expected)?;
            }
        } else {
            let (base_phys, req_bytes, expected, check_phys) = {
                let lg = self.large_objects.lock();
                let meta = lg.get(&handle.id).ok_or(AimaError::UseAfterFree)?;
                let expected =
                    compute_canary(self.canary_salt, meta.extent.base_phys(), 0xFF, handle.id);
                if meta.canary != expected {
                    return Err(AimaError::CanaryMismatch);
                }
                let check_phys = (meta.flags | handle.flags).contains(AomeObjectFlags::CANARY_GUARD);
                (meta.extent.base_phys(), meta.requested_bytes, expected, check_phys)
            };
            if check_phys {
                verify_physical_canary(hal, base_phys, req_bytes, expected)?;
            }
        }
        Ok(())
    }

    pub fn inc_ref(&self, handle: &AomeObjectHandle) -> AimaResult<u64> {
        if handle.size_class.is_some() {
            let slab_arc = self
                .lookup_slab(handle.slab_id)
                .ok_or(AimaError::InvalidAddress)?;
            let mut slab = slab_arc.lock();
            let s = handle.slot_idx as usize;
            if !slab.is_allocated(handle.slot_idx) || slab.object_ids[s] != handle.id {
                return Err(AimaError::UseAfterFree);
            }
            slab.refcounts[s] = slab.refcounts[s]
                .checked_add(1)
                .ok_or(AimaError::RefcountOverflow)?;
            Ok(slab.refcounts[s] as u64)
        } else {
            let mut lg = self.large_objects.lock();
            let meta = lg.get_mut(&handle.id).ok_or(AimaError::UseAfterFree)?;
            meta.refcount = meta
                .refcount
                .checked_add(1)
                .ok_or(AimaError::RefcountOverflow)?;
            Ok(meta.refcount)
        }
    }

    pub fn audit_canaries(&self, hal: &dyn AimaHal) -> AimaResult<usize> {
        let mut checked = 0usize;
        let mut all_slabs = Vec::new();
        for d in &self.dir_shards {
            let guard = d.lock();
            for (_, arc) in guard.iter() {
                all_slabs.push(Arc::clone(arc));
            }
        }
        for slab_arc in all_slabs {
            let mut checks = Vec::new();
            {
                let slab = slab_arc.lock();
                if slab.reclaimed {
                    continue;
                }
                for s in 0..slab.capacity {
                    if slab.is_allocated(s as u16) {
                        let phys = slab.slot_phys(s as u16);
                        let expected = compute_canary(
                            self.canary_salt,
                            phys,
                            slab.class_idx as u64,
                            slab.object_ids[s],
                        );
                        if slab.expected_canaries[s] != expected {
                            return Err(AimaError::CanaryMismatch);
                        }
                        if slab.flags_per_slot[s].contains(AomeObjectFlags::CANARY_GUARD) {
                            checks.push((phys, slab.requested_sizes[s], expected));
                        }
                        checked += 1;
                    }
                }
            }
            for (phys, req_bytes, expected) in checks {
                verify_physical_canary(hal, phys, req_bytes, expected)?;
            }
        }

        let large_checks: Vec<(PhysAddr, usize, u64, bool)> = {
            let lg = self.large_objects.lock();
            let mut out = Vec::with_capacity(lg.len());
            for (&id, meta) in lg.iter() {
                let expected =
                    compute_canary(self.canary_salt, meta.extent.base_phys(), 0xFF, id);
                if meta.canary != expected {
                    return Err(AimaError::CanaryMismatch);
                }
                out.push((
                    meta.extent.base_phys(),
                    meta.requested_bytes,
                    expected,
                    meta.flags.contains(AomeObjectFlags::CANARY_GUARD),
                ));
            }
            out
        };
        for (phys, req_bytes, expected, check_phys) in large_checks {
            if check_phys {
                verify_physical_canary(hal, phys, req_bytes, expected)?;
            }
            checked += 1;
        }

        Ok(checked)
    }

    pub fn drain_cpu_magazine(&self, cpu: CpuId) -> usize {
        let cpu_idx = self.cpu_slot(cpu);
        let (drained_items, released_active) = {
            let mut shard = self.cpu_shards[cpu_idx].lock();
            let mut items = Vec::new();
            for vec in &mut shard.caches {
                items.extend(vec.drain(..));
            }
            let mut active = Vec::new();
            for slot in &mut shard.active_slabs {
                if let Some((sid, arc)) = slot.take() {
                    active.push((sid, arc));
                }
            }
            (items, active)
        };
        let mut drained = 0usize;
        for item in drained_items {
            let mut slab = item.slab.lock();
            if !slab.reclaimed {
                let s = item.slot_idx as usize;
                slab.free_bitmap[s >> 6] |= 1u64 << (s & 63);
                slab.in_magazine = slab.in_magazine.saturating_sub(1);
                drained += 1;
            }
        }
        for (sid, arc) in released_active {
            let class_idx = arc.lock().class_idx as usize;
            self.class_partials[class_idx].lock().push((sid, arc));
        }
        drained
    }

    /// Reclaims all empty, unquarantined, uncached slabs back to each slab's owning NUMA node arena in `anme`.
    pub fn reclaim_empty_slabs(&self, anme: &IrqTicketLock<AnmeEngine>) -> AimaResult<usize> {
        for c in 0..self.cpu_shards.len() {
            let _ = self.drain_cpu_magazine(CpuId(c as u32));
        }

        let mut freed_frames = 0usize;
        for shard_idx in 0..DIR_SHARD_COUNT {
            let candidates: Vec<(u32, Arc<IrqTicketLock<SlabPage>>)> = {
                let g = self.dir_shards[shard_idx].lock();
                g.iter().map(|(sid, arc)| (*sid, Arc::clone(arc))).collect()
            };
            let mut reclaimed_ids: Vec<(u32, usize)> = Vec::new();
            for (sid, arc) in candidates {
                let claim = {
                    let mut slab = arc.lock();
                    if !slab.reclaimed
                        && slab.in_use == 0
                        && slab.quarantined == 0
                        && slab.in_magazine == 0
                    {
                        slab.reclaimed = true;
                        Some((slab.extent, slab.class_idx as usize))
                    } else {
                        None
                    }
                };
                if let Some((extent, class_idx)) = claim {
                    match anme.lock().deallocate_extent(extent) {
                        Ok(frames) => {
                            freed_frames += frames;
                            reclaimed_ids.push((sid, class_idx));
                        }
                        Err(e) => {
                            arc.lock().reclaimed = false;
                            return Err(e);
                        }
                    }
                }
            }
            if !reclaimed_ids.is_empty() {
                for &(sid, class_idx) in &reclaimed_ids {
                    self.class_partials[class_idx]
                        .lock()
                        .retain(|(id, _)| *id != sid);
                }
                let mut g = self.dir_shards[shard_idx].lock();
                g.retain(|(id, _)| !reclaimed_ids.iter().any(|(rid, _)| rid == id));
            }
        }
        Ok(freed_frames)
    }

    pub fn inject_canary_corruption_for_test(&self, handle: &AomeObjectHandle) -> AimaResult<()> {
        if handle.size_class.is_some() {
            let slab_arc = self
                .lookup_slab(handle.slab_id)
                .ok_or(AimaError::InvalidAddress)?;
            let mut slab = slab_arc.lock();
            let s = handle.slot_idx as usize;
            slab.expected_canaries[s] ^= 0xDEAD_0001;
        } else {
            let mut lg = self.large_objects.lock();
            let meta = lg
                .get_mut(&handle.id)
                .ok_or(AimaError::InvalidAddress)?;
            meta.canary ^= 0xDEAD_0001;
        }
        Ok(())
    }

    pub fn quarantine_stats(&self) -> (usize, u64, u64) {
        let qg = self.quarantine.lock();
        let (q, e) = qg.stats();
        (qg.len(), q, e)
    }

    pub fn magazine_stats(&self, cpu: CpuId) -> (u64, u64) {
        let m = self.cpu_shards[self.cpu_slot(cpu)].lock();
        (m.hits, m.misses)
    }

    pub fn total_ops(&self) -> (u64, u64) {
        let mut allocs = 0u64;
        let mut frees = 0u64;
        for s in &self.cpu_shards {
            let g = s.lock();
            allocs += g.total_allocs;
            frees += g.total_frees;
        }
        (allocs, frees)
    }

    pub fn fragmentation_report(&self) -> AomeFragmentationReport {
        let mut total_slab_bytes = 0usize;
        let mut used_payload_bytes = 0usize;
        let mut used_slot_bytes = 0usize;
        let mut active_slabs = 0usize;
        let mut active_small_objects = 0usize;

        for d in &self.dir_shards {
            let arcs: Vec<Arc<IrqTicketLock<SlabPage>>> =
                d.lock().iter().map(|(_, a)| Arc::clone(a)).collect();
            for arc in arcs {
                let slab = arc.lock();
                if slab.reclaimed {
                    continue;
                }
                active_slabs += 1;
                active_small_objects += slab.in_use;
                total_slab_bytes += slab.capacity * slab.obj_size;
                used_slot_bytes += slab.in_use * slab.obj_size;
                for (i, &req) in slab.requested_sizes.iter().enumerate() {
                    if (slab.allocated_bitmap[i >> 6] & (1u64 << (i & 63))) != 0 {
                        used_payload_bytes += req;
                    }
                }
            }
        }

        let active_large_objects = {
            let lg = self.large_objects.lock();
            for meta in lg.values() {
                total_slab_bytes += meta.extent.size_bytes();
                used_slot_bytes += meta.extent.size_bytes();
                used_payload_bytes += meta.requested_bytes;
            }
            lg.len()
        };

        let internal_waste_bytes = used_slot_bytes.saturating_sub(used_payload_bytes);
        let external_free_slab_bytes = total_slab_bytes.saturating_sub(used_slot_bytes);
        let internal_fragmentation_pct = if used_slot_bytes == 0 {
            0.0
        } else {
            (internal_waste_bytes as f64) * 100.0 / (used_slot_bytes as f64)
        };
        let external_fragmentation_pct = if total_slab_bytes == 0 {
            0.0
        } else {
            (external_free_slab_bytes as f64) * 100.0 / (total_slab_bytes as f64)
        };

        AomeFragmentationReport {
            total_slab_bytes,
            used_payload_bytes,
            internal_waste_bytes,
            external_free_slab_bytes,
            internal_fragmentation_pct,
            external_fragmentation_pct,
            active_slabs,
            active_small_objects,
            active_large_objects,
            quarantined_slots: self.quarantine.lock().len(),
        }
    }

    /// Aggregates contention/acquisition stats across all sharded `IrqTicketLock`s.
    pub fn stats(&self) -> IrqTicketLockStats {
        let mut total = IrqTicketLockStats::default();
        let add = |acc: &mut IrqTicketLockStats, s: IrqTicketLockStats| {
            acc.acquisitions += s.acquisitions;
            acc.contended_acquisitions += s.contended_acquisitions;
            acc.spin_iterations += s.spin_iterations;
        };
        for shard in &self.cpu_shards {
            add(&mut total, shard.stats());
        }
        for d in &self.dir_shards {
            let arcs: Vec<Arc<IrqTicketLock<SlabPage>>> =
                d.lock().iter().map(|(_, a)| Arc::clone(a)).collect();
            for arc in arcs {
                add(&mut total, arc.stats());
            }
            add(&mut total, d.stats());
        }
        for p in &self.class_partials {
            add(&mut total, p.stats());
        }
        add(&mut total, self.large_objects.stats());
        add(&mut total, self.quarantine.stats());
        total
    }

    /// Returns a maintenance handle compatible with `engine.aome().lock().drain_cpu_magazine(...)` callers.
    #[inline]
    pub fn lock(&self) -> &Self {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::afpm::MemoryZone;
    use crate::common::Pfn;
    use crate::hal::HostSimulatedHal;

    #[test]
    fn test_aome_magazine_quarantine_canary_and_drain() {
        let hal = HostSimulatedHal::new_uma(4 * 1024 * 1024, 4);
        let mut arena =
            AfpmArena::new_contiguous(Pfn(0), 1024, NumaNodeId(0), MemoryZone::Standard).unwrap();
        let mut aome = AomeEngine::new(4, 16, 0xA1BA_7000_0000_0001);

        let flags = AomeObjectFlags::ZERO_ON_ALLOC
            | AomeObjectFlags::POISON_ON_FREE
            | AomeObjectFlags::QUARANTINE_ON_FREE;
        let h1 = aome.alloc(&mut arena, &hal, CpuId(0), 60, 8, flags).unwrap();
        aome.write_payload(&hal, &h1, 0, b"AIMA-OBJECT").unwrap();

        let mut buf = [0u8; 11];
        aome.read_payload(&hal, &h1, 0, &mut buf).unwrap();
        assert_eq!(&buf, b"AIMA-OBJECT");

        aome.free(&mut arena, &hal, CpuId(0), &h1).unwrap();
        assert_eq!(aome.free(&mut arena, &hal, CpuId(0), &h1), Err(AimaError::UseAfterFree));

        // Magazine fast-path hit test without quarantine
        let fast = AomeObjectFlags::NONE;
        let h2 = aome.alloc(&mut arena, &hal, CpuId(1), 64, 8, fast).unwrap();
        aome.free(&mut arena, &hal, CpuId(1), &h2).unwrap();
        let h3 = aome.alloc(&mut arena, &hal, CpuId(1), 64, 8, fast).unwrap();
        assert_eq!(h3.slot_idx, h2.slot_idx);
        assert_eq!(aome.magazine_stats(CpuId(1)).0, 1);

        // Out-of-band canary tamper test
        aome.inject_canary_corruption_for_test(&h3).unwrap();
        assert_eq!(aome.free(&mut arena, &hal, CpuId(1), &h3), Err(AimaError::CanaryMismatch));

        // Physical boundary canary tamper test
        let guarded = aome
            .alloc(&mut arena, &hal, CpuId(2), 17, 1, AomeObjectFlags::CANARY_GUARD)
            .unwrap();
        assert_eq!(guarded.allocated_bytes, 32); // 17 + 8 = 25 -> 32 B class
        hal.phys_write_u64(PhysAddr(guarded.backing_phys.0 + 17), 0xDEAD_DEAD_DEAD_DEAD)
            .unwrap();
        assert_eq!(
            aome.free(&mut arena, &hal, CpuId(2), &guarded),
            Err(AimaError::CanaryMismatch)
        );

        // Large object > 4096 B test (with and without canary)
        let big = aome.alloc(&mut arena, &hal, CpuId(0), 16384, 4096, fast).unwrap();
        assert_eq!(big.size_class, None);
        assert_eq!(big.allocated_bytes, 16384);
        aome.free(&mut arena, &hal, CpuId(0), &big).unwrap();

        let big_guarded = aome
            .alloc(&mut arena, &hal, CpuId(0), 4096, 1, AomeObjectFlags::CANARY_GUARD)
            .unwrap();
        assert_eq!(big_guarded.size_class, None);
        assert_eq!(big_guarded.allocated_bytes, 8192); // 4096 + 8 -> 2 frames
        aome.free(&mut arena, &hal, CpuId(0), &big_guarded).unwrap();
    }
}
