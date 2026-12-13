//! AIMA Independent Engineering Audit Verification Suite
//!
//! Audit-only external integration tests that verify invariants, randomized stress,
//! boundary conditions, fault injection, reproducible audit findings, metadata accounting,
//! and multi-thread SMP scaling without modifying any production source files.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use aima::afpm::{AfpmAllocFlags, AfpmArena, MemoryZone, PhysicalRegionSweep};
use aima::anme::{AnmeEngine, PlacementPolicy};
use aima::aome::{AomeEngine, AomeObjectFlags, SIZE_CLASSES};
use aima::common::{splitmix64, Asid, CpuId, NumaNodeId, PAGE_SIZE, Pfn, PhysAddr, VirtAddr};
use aima::error::AimaError;
use aima::hal::{
    AimaHal, CpuTopologyInfo, HalCapabilities, HostSimulatedHal, PhysMemoryDescriptor,
    PhysMemoryKind,
};
use aima::mon::MonitoringMode;
use aima::smp::TaggedAtomicStack;
use aima::vmm::{VmPermissions, VmRegionKind, VmmAddressSpace, X86_64PageTable, X86_64PagingMode};
use aima::AimaEngine;

#[test]
fn audit_randomized_afpm_conservation_and_integrity_stress() {
    let total_frames = 4096usize;
    let hal = HostSimulatedHal::new_uma((total_frames * PAGE_SIZE) as u64, 2);
    let mut arena =
        AfpmArena::new_contiguous(Pfn(0), total_frames, NumaNodeId(0), MemoryZone::Standard)
            .unwrap();

    let mut rng = 0xDEAD_BEEF_1234_5678u64;
    let mut live = Vec::new();
    let mut total_allocs = 0usize;
    let mut total_frees = 0usize;

    for _step in 0..25_000 {
        rng = splitmix64(rng);
        let op = rng % 100;

        if op < 55 || live.is_empty() {
            let frames = ((rng >> 8) % 16 + 1) as usize;
            let align_pow = ((rng >> 16) % 4) as u32;
            let align = 1usize << align_pow;
            if let Ok(ext) = arena.allocate(frames, align, None, AfpmAllocFlags::NONE, Some(&hal)) {
                assert_eq!(ext.base_pfn.0 % (align as u64), 0);
                assert_eq!(ext.frame_count, frames);
                live.push(ext);
                total_allocs += 1;
            }
        } else if op < 80 && !live.is_empty() {
            let idx = ((rng >> 24) as usize) % live.len();
            let ext = live.swap_remove(idx);
            arena.deallocate(ext.base_pfn).unwrap();
            total_frees += 1;
        } else if op < 92 && !live.is_empty() {
            let idx = ((rng >> 24) as usize) % live.len();
            let ext = live[idx];
            if ext.frame_count > 1 {
                let new_len = ((rng >> 32) as usize % (ext.frame_count - 1)) + 1;
                let shrunk = arena.shrink_extent(ext.base_pfn, new_len).unwrap();
                live[idx] = shrunk;
            }
        } else if !live.is_empty() {
            let idx = ((rng >> 24) as usize) % live.len();
            let ext = live[idx];
            if let Ok(reloc) = arena.relocate_extent(ext.base_pfn, 4, &hal) {
                assert_eq!(reloc.base_pfn.0 % 4, 0);
                live[idx] = reloc;
            }
        }

        // Exact physical-frame conservation at every step
        let s = arena.stats();
        assert_eq!(
            s.free_frames + s.allocated_frames + s.quarantined_frames + s.reserved_frames,
            s.total_frames
        );
    }

    for ext in live {
        arena.deallocate(ext.base_pfn).unwrap();
        total_frees += 1;
    }

    assert_eq!(total_allocs, total_frees);
    assert_eq!(arena.free_frames(), total_frames);
    assert_eq!(arena.audit().unwrap(), total_frames);
}

#[test]
fn audit_randomized_aome_lifecycle_all_classes_and_conservation() {
    let hal = Arc::new(HostSimulatedHal::new_uma(16 * 1024 * 1024, 4));
    let q_cap = 16usize;
    let engine = AimaEngine::new(Arc::clone(&hal), MonitoringMode::LowOverhead, q_cap, 0xCAFE_BABE)
        .unwrap();

    let mut rng = 0x0123_4567_89AB_CDEFu64;
    let mut live = Vec::new();

    for step in 0..10_000usize {
        rng = splitmix64(rng);
        hal.set_current_cpu_for_test(CpuId((step % 4) as u32));

        if (rng % 100) < 55 || live.is_empty() {
            let sz = if (rng >> 8) % 20 == 0 {
                // Large object (4 KiB .. 16 KiB)
                4097 + (((rng >> 16) as usize) % 12_288)
            } else {
                // Small object spanning all 31 size classes (1 .. 4096 B)
                let cls_idx = ((rng >> 16) as usize) % SIZE_CLASSES.len();
                SIZE_CLASSES[cls_idx]
            };
            let align = 1usize << ((rng >> 24) % 4);
            let flags = if (rng >> 32) % 3 == 0 {
                AomeObjectFlags::QUARANTINE_ON_FREE | AomeObjectFlags::CANARY_GUARD
            } else {
                AomeObjectFlags::ZERO_ON_ALLOC | AomeObjectFlags::CANARY_GUARD
            };
            if let Ok(h) = engine.alloc_object(sz, align, flags) {
                if sz >= 8 {
                    let marker = (step as u64).to_le_bytes();
                    engine.write_object(&h, 0, &marker).unwrap();
                    let mut back = [0u8; 8];
                    engine.read_object(&h, 0, &mut back).unwrap();
                    assert_eq!(back, marker);
                }
                live.push(h);
            }
        } else {
            let idx = ((rng >> 40) as usize) % live.len();
            let h = live.swap_remove(idx);
            engine.free_object(&h).unwrap();
        }
    }

    for h in live {
        engine.free_object(&h).unwrap();
    }

    // Flush the bounded FIFO quarantine by allocating & freeing q_cap quarantined objects
    let mut flush_handles = Vec::new();
    for _ in 0..q_cap {
        let h = engine
            .alloc_object(64, 8, AomeObjectFlags::QUARANTINE_ON_FREE)
            .unwrap();
        flush_handles.push(h);
    }
    for h in flush_handles {
        engine.free_object(&h).unwrap();
    }

    let frag = engine.fragmentation_report();
    assert_eq!(frag.active_small_objects, 0);
    assert_eq!(frag.active_large_objects, 0);
    assert_eq!(frag.quarantined_slots, q_cap);
    assert_eq!(engine.audit_all().unwrap(), 4096);
}

#[test]
fn audit_boundary_and_error_path_checks() {
    let hal = Arc::new(HostSimulatedHal::new_uma(4 * 1024 * 1024, 2));
    let engine = AimaEngine::new(Arc::clone(&hal), MonitoringMode::LowOverhead, 4, 123).unwrap();

    // Invalid sizes & alignments
    assert_eq!(
        engine.alloc_object(0, 8, AomeObjectFlags::NONE),
        Err(AimaError::InvalidSize)
    );
    assert_eq!(
        engine.alloc_object(64, 3, AomeObjectFlags::NONE),
        Err(AimaError::InvalidAlignment)
    );
    // Direct AfpmArena catches InvalidSize / InvalidAlignment, whereas AimaEngine::alloc_frames
    // masks those errors into OutOfMemory via AnmeEngine::allocate_extent (Finding F-14).
    let mut direct_arena =
        AfpmArena::new_contiguous(Pfn(0), 16, NumaNodeId(0), MemoryZone::Standard).unwrap();
    assert_eq!(
        direct_arena.allocate(0, 1, None, AfpmAllocFlags::NONE, None),
        Err(AimaError::InvalidSize)
    );
    assert_eq!(
        direct_arena.allocate(1, 3, None, AfpmAllocFlags::NONE, None),
        Err(AimaError::InvalidAlignment)
    );
    assert_eq!(
        engine.alloc_frames(0, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst),
        Err(AimaError::OutOfMemory)
    );
    assert_eq!(
        engine.alloc_frames(1, 3, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst),
        Err(AimaError::OutOfMemory)
    );
    assert_eq!(
        engine.alloc_frames(
            999_999,
            1,
            None,
            AfpmAllocFlags::NONE,
            PlacementPolicy::LocalFirst
        ),
        Err(AimaError::OutOfMemory)
    );
    assert_eq!(
        engine.anme().lock().arena_mut(NumaNodeId(99)).err(),
        Some(AimaError::UnsupportedNode)
    );

    // Non-canonical VMM address and unaligned VMM map rejection
    let mut space = engine
        .create_vmm_space(Asid(1), X86_64PagingMode::Pml4, true)
        .unwrap();
    let mut anme = engine.anme().lock();
    let arena = anme.arena_mut(NumaNodeId(0)).unwrap();

    assert_eq!(
        space.map_region(
            hal.as_ref(),
            arena,
            VirtAddr(0x0001_0000_0000_0000), // non-canonical for 48-bit PML4
            4096,
            VmPermissions::READ,
            VmRegionKind::Anonymous,
            false,
        ),
        Err(AimaError::InvalidAddress)
    );
    assert_eq!(
        space.map_region(
            hal.as_ref(),
            arena,
            VirtAddr(0x1000_0001), // unaligned
            4096,
            VmPermissions::READ,
            VmRegionKind::Anonymous,
            false,
        ),
        Err(AimaError::InvalidAlignment)
    );
    space.teardown(hal.as_ref(), arena).unwrap();
}

struct FaultInjectingHal {
    inner: HostSimulatedHal,
    fail_on_write_nth: std::sync::atomic::AtomicUsize,
    write_calls: std::sync::atomic::AtomicUsize,
}

impl FaultInjectingHal {
    fn new(inner: HostSimulatedHal) -> Self {
        Self {
            inner,
            fail_on_write_nth: std::sync::atomic::AtomicUsize::new(usize::MAX),
            write_calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn fail_on_nth_write(&self, nth: usize) {
        self.write_calls.store(0, std::sync::atomic::Ordering::SeqCst);
        self.fail_on_write_nth.store(nth, std::sync::atomic::Ordering::SeqCst);
    }

    fn clear_fault(&self) {
        self.fail_on_write_nth
            .store(usize::MAX, std::sync::atomic::Ordering::SeqCst);
    }
}

impl AimaHal for FaultInjectingHal {
    fn capabilities(&self) -> HalCapabilities {
        self.inner.capabilities()
    }
    fn discover_memory(&self) -> &[PhysMemoryDescriptor] {
        self.inner.discover_memory()
    }
    fn discover_topology(&self) -> &CpuTopologyInfo {
        self.inner.discover_topology()
    }
    fn current_cpu(&self) -> CpuId {
        self.inner.current_cpu()
    }
    fn clock_ns(&self) -> u64 {
        self.inner.clock_ns()
    }
    fn memory_fence(&self) {
        self.inner.memory_fence()
    }
    fn tlb_invalidate_page(&self, asid: Asid, vaddr: VirtAddr) {
        self.inner.tlb_invalidate_page(asid, vaddr)
    }
    fn tlb_shootdown_range(&self, asid: Asid, start: VirtAddr, len: u64) {
        self.inner.tlb_shootdown_range(asid, start, len)
    }
    fn tlb_shootdown_count(&self) -> u64 {
        self.inner.tlb_shootdown_count()
    }
    fn phys_read(&self, paddr: PhysAddr, dst: &mut [u8]) -> aima::error::AimaResult<()> {
        self.inner.phys_read(paddr, dst)
    }
    fn phys_write(&self, paddr: PhysAddr, src: &[u8]) -> aima::error::AimaResult<()> {
        let idx = self
            .write_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if idx >= self.fail_on_write_nth.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(AimaError::InvalidPageTable);
        }
        self.inner.phys_write(paddr, src)
    }
    fn phys_zero_frame(&self, pfn: Pfn) -> aima::error::AimaResult<()> {
        self.inner.phys_zero_frame(pfn)
    }
    fn disable_faults(&self) {
        self.clear_fault();
    }
}

#[test]
fn regression_f02_vmm_unmap_removes_owned_guards_and_enforces_guard_ownership() {
    let hal = Arc::new(HostSimulatedHal::new_uma(4 * 1024 * 1024, 1));
    let engine = AimaEngine::new(Arc::clone(&hal), MonitoringMode::Disabled, 0, 1).unwrap();

    let mut anme = engine.anme().lock();
    let arena = anme.arena_mut(NumaNodeId(0)).unwrap();
    let initial_free = arena.free_frames();
    drop(anme);

    let mut space = engine
        .create_vmm_space(Asid(7), X86_64PagingMode::Pml4, true)
        .unwrap();

    let mut anme = engine.anme().lock();
    let arena = anme.arena_mut(NumaNodeId(0)).unwrap();

    let va = VirtAddr(0x2000_0000);
    space
        .map_region(
            hal.as_ref(),
            arena,
            va,
            8192,
            VmPermissions::READ | VmPermissions::WRITE,
            VmRegionKind::Anonymous,
            true,
        )
        .unwrap();
    // Payload + 2 owned guard regions = 3 regions
    assert_eq!(space.region_count(), 3);

    // Direct attempt to unmap the owned leading or trailing guard alone must fail with GuardViolation
    assert_eq!(
        space.unmap_region(hal.as_ref(), arena, VirtAddr(va.0 - 4096)),
        Err(AimaError::GuardViolation)
    );
    assert_eq!(
        space.unmap_region(hal.as_ref(), arena, VirtAddr(va.0 + 8192)),
        Err(AimaError::GuardViolation)
    );
    assert_eq!(space.region_count(), 3);

    // Unmapping payload atomically removes payload + both owned guard regions
    space.unmap_region(hal.as_ref(), arena, va).unwrap();
    assert_eq!(space.region_count(), 0);

    // Immediate remap at exact same VA with guard_edges=true succeeds cleanly
    space
        .map_region(
            hal.as_ref(),
            arena,
            va,
            8192,
            VmPermissions::READ | VmPermissions::WRITE,
            VmRegionKind::Anonymous,
            true,
        )
        .unwrap();

    // Adjacent unguarded region touching the outer border [va + 12288, va + 16384) succeeds cleanly
    space
        .map_region(
            hal.as_ref(),
            arena,
            VirtAddr(va.0 + 12288),
            4096,
            VmPermissions::READ,
            VmRegionKind::Anonymous,
            false,
        )
        .unwrap();
    // Overlapping onto the trailing guard [va + 8192, va + 12288) fails cleanly without leaks
    assert_eq!(
        space.map_region(
            hal.as_ref(),
            arena,
            VirtAddr(va.0 + 8192),
            4096,
            VmPermissions::READ,
            VmRegionKind::Anonymous,
            false,
        ),
        Err(AimaError::RegionOverlap)
    );

    // Explicit standalone Guard region can be created and unmapped independently
    let standalone_g = VirtAddr(0x4000_0000);
    space
        .map_region(
            hal.as_ref(),
            arena,
            standalone_g,
            4096,
            VmPermissions::GUARD,
            VmRegionKind::Guard,
            false,
        )
        .unwrap();
    space.unmap_region(hal.as_ref(), arena, standalone_g).unwrap();
    space.unmap_region(hal.as_ref(), arena, va).unwrap();
    space.unmap_region(hal.as_ref(), arena, VirtAddr(va.0 + 12288)).unwrap();

    space.teardown(hal.as_ref(), arena).unwrap();
    assert_eq!(arena.free_frames(), initial_free);
}

#[test]
fn regression_f03_vmm_cow_transactional_preflight_and_full_rollback_on_oom_and_hal_faults() {
    let inner = HostSimulatedHal::new_uma(64 * PAGE_SIZE as u64, 1);
    let fhal = FaultInjectingHal::new(inner);
    let mut arena =
        AfpmArena::new_contiguous(Pfn(0), 64, NumaNodeId(0), MemoryZone::Standard).unwrap();

    let pt_p = X86_64PageTable::new(X86_64PagingMode::Pml4, &fhal, &mut arena).unwrap();
    let mut parent = VmmAddressSpace::new(Asid(1), pt_p, true);

    let va_p = VirtAddr(0x0000_0000_0020_0000);
    parent
        .map_region(
            &fhal,
            &mut arena,
            va_p,
            4 * PAGE_SIZE as u64,
            VmPermissions::READ | VmPermissions::WRITE,
            VmRegionKind::Anonymous,
            false,
        )
        .unwrap();

    let free_before_cow = arena.free_frames();
    let va_c = VirtAddr(0x0000_0080_0000_0000);

    // Case 1: Preflight OOM when insufficient free frames exist for child's page tables.
    let pt_c1 = X86_64PageTable::new(X86_64PagingMode::Pml4, &fhal, &mut arena).unwrap();
    let mut child1 = VmmAddressSpace::new(Asid(2), pt_c1, true);
    let rem = arena.free_frames();
    let hog = arena
        .allocate(rem, 1, None, AfpmAllocFlags::NONE, None)
        .unwrap();
    assert_eq!(
        parent.share_region_cow(&mut child1, &fhal, &mut arena, va_p, va_c),
        Err(AimaError::OutOfMemory)
    );
    arena.deallocate(hog.base_pfn).unwrap();
    child1.teardown(&fhal, &mut arena).unwrap();

    assert_eq!(arena.free_frames(), free_before_cow);
    for i in 0..4u64 {
        let va_i = VirtAddr(va_p.0 + i * PAGE_SIZE as u64);
        let (pa_i, perms_i) = parent.translate(&fhal, va_i).unwrap();
        assert!(!perms_i.contains(VmPermissions::COW));
        assert!(perms_i.contains(VmPermissions::WRITE));
        assert_eq!(arena.refcount(pa_i.to_pfn()).unwrap(), 1);
    }

    // Case 2: Mid-transaction HAL faults at every staged write step (1..=8) roll back cleanly.
    for fail_step in 1..=8usize {
        let pt_ci = X86_64PageTable::new(X86_64PagingMode::Pml4, &fhal, &mut arena).unwrap();
        let mut child_i = VmmAddressSpace::new(Asid(2), pt_ci, true);

        fhal.fail_on_nth_write(fail_step);
        let res = parent.share_region_cow(&mut child_i, &fhal, &mut arena, va_p, va_c);
        fhal.clear_fault();
        assert!(res.is_err(), "expected fault injection at step {}", fail_step);

        assert_eq!(child_i.region_count(), 0);
        child_i.teardown(&fhal, &mut arena).unwrap();

        assert_eq!(
            arena.free_frames(),
            free_before_cow,
            "frame leak at fault step {}",
            fail_step
        );
        for i in 0..4u64 {
            let va_i = VirtAddr(va_p.0 + i * PAGE_SIZE as u64);
            let (pa_i, perms_i) = parent.translate(&fhal, va_i).unwrap();
            assert!(
                !perms_i.contains(VmPermissions::COW) && perms_i.contains(VmPermissions::WRITE),
                "parent PTE mutated on failed COW step {}",
                fail_step
            );
            assert_eq!(arena.refcount(pa_i.to_pfn()).unwrap(), 1);
        }
    }

    // Case 3: After all fault injections roll back cleanly, a healthy share_region_cow succeeds!
    let pt_c3 = X86_64PageTable::new(X86_64PagingMode::Pml4, &fhal, &mut arena).unwrap();
    let mut child3 = VmmAddressSpace::new(Asid(2), pt_c3, true);
    parent
        .share_region_cow(&mut child3, &fhal, &mut arena, va_p, va_c)
        .unwrap();
    assert_eq!(child3.region_count(), 1);

    child3.teardown(&fhal, &mut arena).unwrap();
    parent.teardown(&fhal, &mut arena).unwrap();
    assert_eq!(arena.free_frames(), 64);
}

#[test]
fn regression_f04_multi_numa_node_fallback_and_owning_slab_reclamation() {
    let hal = Arc::new(HostSimulatedHal::new_numa(
        4,
        128 * PAGE_SIZE as u64,
        1,
        HalCapabilities {
            acpi_srat_slit: true,
            ..Default::default()
        },
    ));
    let engine = AimaEngine::new(Arc::clone(&hal), MonitoringMode::Disabled, 0, 99).unwrap();

    let mut handles = Vec::new();
    for cpu in 0..4u32 {
        hal.set_current_cpu_for_test(CpuId(cpu));
        let h = engine
            .alloc_object(128, 8, AomeObjectFlags::NONE)
            .unwrap();
        assert_eq!(h.node_id, NumaNodeId(cpu));
        handles.push(h);
    }

    // Mark Node 1 offline -> allocations on CPU 1 fall back cleanly to nearest online neighbor (Node 0 or 2).
    engine
        .anme()
        .lock()
        .set_node_health(NumaNodeId(1), aima::anme::NodeHealth::Offline)
        .unwrap();
    hal.set_current_cpu_for_test(CpuId(1));
    let fallback_h = engine
        .alloc_object(256, 8, AomeObjectFlags::NONE)
        .unwrap();
    assert!(fallback_h.node_id == NumaNodeId(0) || fallback_h.node_id == NumaNodeId(2));
    engine.free_object(&fallback_h).unwrap();

    for h in handles {
        engine.free_object(&h).unwrap();
    }

    let reclaimed = engine.reclaim_empty_slabs().unwrap();
    assert!(reclaimed >= 5);
    assert_eq!(engine.anme().lock().total_free_frames(), 4 * 128);
    assert_eq!(engine.audit_all().unwrap(), 4 * 128);
}

#[test]
fn regression_f06_aome_physical_boundary_canary_and_alignment_divisibility() {
    let hal = Arc::new(HostSimulatedHal::new_uma(4 * 1024 * 1024, 1));
    let engine = AimaEngine::new(Arc::clone(&hal), MonitoringMode::Disabled, 0, 55).unwrap();

    // 1. Small object (17 B) with CANARY_GUARD reserves 17 + 8 = 25 B -> 32 B class.
    let h = engine
        .alloc_object(17, 1, AomeObjectFlags::CANARY_GUARD)
        .unwrap();
    assert_eq!(h.allocated_bytes, 32);

    // 1-byte physical overrun right past requested_bytes=17 (byte offset 17)
    hal.phys_write(PhysAddr(h.backing_phys.0 + 17), &[0xAA])
        .unwrap();
    assert_eq!(engine.audit_all(), Err(AimaError::CanaryMismatch));
    assert_eq!(
        engine.write_object(&h, 0, b"hi"),
        Err(AimaError::CanaryMismatch)
    );
    assert_eq!(engine.free_object(&h), Err(AimaError::CanaryMismatch));

    // 2. Adjacent slot safety: clean object next to clean neighbor preserves canary isolation.
    let a = engine
        .alloc_object(20, 16, AomeObjectFlags::CANARY_GUARD)
        .unwrap();
    assert_eq!(a.backing_phys.0 % 16, 0);
    assert_eq!(a.allocated_bytes, 32); // 20 + 8 = 28 <= 32 and 32 % 16 == 0
    engine.write_object(&a, 0, &[0x33u8; 20]).unwrap();
    engine.free_object(&a).unwrap();

    // 3. Large boundary object (4096 B + CANARY_GUARD -> 2 frames = 8192 B)
    let large = engine
        .alloc_object(4096, 8, AomeObjectFlags::CANARY_GUARD)
        .unwrap();
    assert_eq!(large.size_class, None);
    assert_eq!(large.allocated_bytes, 8192);
    hal.phys_write(PhysAddr(large.backing_phys.0 + 4096), &[0x55])
        .unwrap();
    assert_eq!(engine.free_object(&large), Err(AimaError::CanaryMismatch));
}

#[test]
fn audit_repro_f07_afpm_mixed_zone_first_fit_rejection() {
    // Remaining open medium finding: AfpmArena::allocate finds first free run without zone predicate,
    // returning Err(UnsupportedZone) even when matching zone frames exist later in the arena.
    let page = PAGE_SIZE as u64;
    let descs = vec![
        PhysMemoryDescriptor {
            base: PhysAddr(0),
            size: 16 * page,
            kind: PhysMemoryKind::Usable,
            node_id: NumaNodeId(0),
        },
        PhysMemoryDescriptor {
            base: PhysAddr(16 * page),
            size: 16 * page,
            kind: PhysMemoryKind::CxlMemory,
            node_id: NumaNodeId(0),
        },
    ];
    let mut arena = AfpmArena::from_hal_descriptors(&descs, Some(NumaNodeId(0))).unwrap();
    // PFN 0..16 is Standard (Usable); PFN 16..32 is CxlPool
    let res = arena.allocate(1, 1, Some(MemoryZone::CxlPool), AfpmAllocFlags::NONE, None);
    assert_eq!(res, Err(AimaError::UnsupportedZone));
}

#[test]
fn audit_repro_f09_f10_f12_f13_edge_findings() {
    // 1. ANME initialization fails if any CXL descriptor exists without CEDT/DVSEC (open low/medium edge)
    let page = PAGE_SIZE as u64;
    let caps = HalCapabilities {
        cxl_cedt_dvsec: false,
        ..Default::default()
    };
    let descs = vec![
        PhysMemoryDescriptor {
            base: PhysAddr(0),
            size: 32 * page,
            kind: PhysMemoryKind::Usable,
            node_id: NumaNodeId(0),
        },
        PhysMemoryDescriptor {
            base: PhysAddr(64 * page),
            size: 32 * page,
            kind: PhysMemoryKind::CxlMemory,
            node_id: NumaNodeId(1),
        },
    ];
    let topo = CpuTopologyInfo {
        cpu_count: 2,
        node_count: 2,
        cache_line_bytes: 64,
        cpu_to_node: vec![NumaNodeId(0), NumaNodeId(1)],
        distance_matrix: vec![10, 40, 40, 10],
    };
    let hal_bad_cxl = HostSimulatedHal::new_custom(caps, descs, topo);
    assert!(matches!(
        AnmeEngine::from_hal(&hal_bad_cxl),
        Err(AimaError::UnsupportedPlatformFeature)
    ));

    // 2. Fixed F-10: AOME large-object size arithmetic overflow on usize::MAX returns Err(InvalidSize) cleanly!
    let hal = Arc::new(HostSimulatedHal::new_uma(4 * 1024 * 1024, 1));
    let mut arena =
        AfpmArena::new_contiguous(Pfn(0), 1024, NumaNodeId(0), MemoryZone::Standard).unwrap();
    let mut aome = AomeEngine::new(1, 0, 7);
    let panic_res = catch_unwind(AssertUnwindSafe(|| {
        aome.alloc(&mut arena, hal.as_ref(), CpuId(0), usize::MAX, 1, AomeObjectFlags::NONE)
    }));
    assert_eq!(panic_res.unwrap(), Err(AimaError::InvalidSize));

    // 3. PhysicalRegionSweep top-of-u64-space align_up truncation
    let cleaned = PhysicalRegionSweep::sweep(&[PhysMemoryDescriptor {
        base: PhysAddr(u64::MAX - 255),
        size: 256,
        kind: PhysMemoryKind::Reserved,
        node_id: NumaNodeId(0),
    }]);
    assert!(cleaned.is_empty());

    // 4. AimaMonitor mode-toggle active_bytes saturation drift
    let engine = AimaEngine::new(hal, MonitoringMode::Disabled, 0, 1).unwrap();
    let ext = engine
        .alloc_frames(4, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst)
        .unwrap();
    engine.monitor().set_mode(MonitoringMode::Detailed);
    engine.free_frames(ext).unwrap();
    let snap = engine.monitor_snapshot();
    assert_eq!(snap.alloc_ops, 0);
    assert_eq!(snap.free_ops, 1);
    assert_eq!(snap.active_bytes, 0);
}

#[test]
fn audit_smp_scaling_and_metadata_accounting_report() {
    // Measure metadata footprint on AFPM and SMP scaling across 1, 2, 4 threads
    let hal_16m = HostSimulatedHal::new_uma(16 * 1024 * 1024, 4);
    let arena_16m =
        AfpmArena::new_contiguous(Pfn(0), 4096, NumaNodeId(0), MemoryZone::Standard).unwrap();
    let st = arena_16m.stats();
    println!(
        "[AUDIT META 16MiB] total_ram_bytes={} meta_bytes={} meta_pct={:.4}%",
        4096 * PAGE_SIZE,
        st.metadata_bytes,
        st.metadata_overhead_pct
    );
    drop(hal_16m);

    for threads in [1usize, 2, 4, 8, 16] {
        let hal = Arc::new(HostSimulatedHal::new_uma(32 * 1024 * 1024, threads));
        let engine = Arc::new(AimaEngine::new(hal, MonitoringMode::Disabled, 0, 42).unwrap());
        let ops_per_thread = 10_000usize;

        let t0 = Instant::now();
        let mut joins = Vec::new();
        for _ in 0..threads {
            let eng = Arc::clone(&engine);
            joins.push(thread::spawn(move || {
                for _ in 0..ops_per_thread {
                    let h = eng.alloc_object(64, 8, AomeObjectFlags::NONE).unwrap();
                    eng.free_object(&h).unwrap();
                }
            }));
        }
        for j in joins {
            j.join().unwrap();
        }
        let dt_ns = t0.elapsed().as_nanos() as f64;
        let total_ops = threads * ops_per_thread * 2;
        let lock_stats = engine.aome().stats();
        let anme_stats = engine.anme().stats();
        // Fast path allocates 1 slab per CPU thread (at most `threads` slab refills) and 0 on hot loop!
        assert!(
            anme_stats.acquisitions <= (threads as u64) * 2 + 4,
            "unexpected anme lock serialization during AOME hot path: {:?}",
            anme_stats
        );
        println!(
            "[AUDIT SMP AimaEngine] threads={:<2} total_ops={} elapsed_ms={:.2} ns/op={:.1} anme_acq={} anme_contended={} aome_contended={}/{}",
            threads,
            total_ops,
            dt_ns / 1_000_000.0,
            dt_ns / (total_ops as f64),
            anme_stats.acquisitions,
            anme_stats.contended_acquisitions,
            lock_stats.contended_acquisitions,
            lock_stats.acquisitions
        );
    }

    for threads in [1usize, 2, 4] {
        let stack = Arc::new(TaggedAtomicStack::new(256));
        for i in 0..256u32 {
            stack.push(i).unwrap();
        }
        let ops_per_thread = 50_000usize;
        let t0 = Instant::now();
        let mut joins = Vec::new();
        for _ in 0..threads {
            let stk = Arc::clone(&stack);
            joins.push(thread::spawn(move || {
                for _ in 0..ops_per_thread {
                    loop {
                        if let Some(v) = stk.pop() {
                            stk.push(v).unwrap();
                            break;
                        }
                    }
                }
            }));
        }
        for j in joins {
            j.join().unwrap();
        }
        let dt_ns = t0.elapsed().as_nanos() as f64;
        let total_ops = threads * ops_per_thread * 2;
        println!(
            "[AUDIT SMP TaggedAtomicStack] threads={} total_ops={} elapsed_ms={:.2} ns/op={:.1}",
            threads,
            total_ops,
            dt_ns / 1_000_000.0,
            dt_ns / (total_ops as f64),
        );
    }
}
