//! AIMA Comprehensive Integration, Fault-Injection, SMP, & 1M-Scale Test Suite

use std::sync::Arc;
use std::thread;

use aima::afpm::{AfpmAllocFlags, AfpmArena, FrameState, MemoryZone};
use aima::anme::{MemoryTier, NodeHealth, PlacementPolicy};
use aima::aome::{AomeObjectFlags, SIZE_CLASSES};
use aima::common::{Asid, CpuId, NumaNodeId, PAGE_SIZE, Pfn, PhysAddr, VirtAddr};
use aima::error::AimaError;
use aima::hal::{
    AimaHal, CpuTopologyInfo, HalCapabilities, HostSimulatedHal, PhysMemoryDescriptor,
    PhysMemoryKind,
};
use aima::mon::{MemoryPressure, MonitoringMode};
use aima::smp::TaggedAtomicStack;
use aima::vmm::{PageFaultAccess, VmPermissions, VmRegionKind, X86_64PagingMode};
use aima::AimaEngine;

#[test]
fn test_afpm_discovery_sweep_reserved_mmio_and_bad_memory_protection() {
    let page = PAGE_SIZE as u64;
    let descs = vec![
        PhysMemoryDescriptor {
            base: PhysAddr(0),
            size: 256 * page,
            kind: PhysMemoryKind::Usable,
            node_id: NumaNodeId(0),
        },
        PhysMemoryDescriptor {
            base: PhysAddr(10 * page + 128),
            size: 1024,
            kind: PhysMemoryKind::Mmio,
            node_id: NumaNodeId(0),
        },
        PhysMemoryDescriptor {
            base: PhysAddr(32 * page),
            size: 4 * page,
            kind: PhysMemoryKind::BadMemory,
            node_id: NumaNodeId(0),
        },
        PhysMemoryDescriptor {
            base: PhysAddr(64 * page),
            size: 8 * page,
            kind: PhysMemoryKind::Reserved,
            node_id: NumaNodeId(0),
        },
    ];

    let arena = AfpmArena::from_hal_descriptors(&descs, Some(NumaNodeId(0))).unwrap();
    assert_eq!(arena.frame_state(Pfn(10)).unwrap(), FrameState::Reserved);
    assert_eq!(arena.frame_state(Pfn(32)).unwrap(), FrameState::Unusable);
    assert_eq!(arena.frame_state(Pfn(64)).unwrap(), FrameState::Reserved);
    // 256 usable - (1 MMIO + 4 BadMemory + 8 Reserved) = 243 free frames
    assert_eq!(arena.free_frames(), 243);
}

#[test]
fn test_afpm_arbitrary_sizes_alignments_split_shrink_relocate_coalesce() {
    let hal = HostSimulatedHal::new_uma(16 * 1024 * 1024, 2); // 4096 frames
    let mut arena =
        AfpmArena::new_contiguous(Pfn(0), 4096, NumaNodeId(0), MemoryZone::Standard).unwrap();

    // Check metadata overhead % (<0.42% structural bound on 4 KiB pages)
    let st0 = arena.stats();
    assert!(
        st0.metadata_overhead_pct < 0.42,
        "AFPM metadata overhead {}% exceeded 0.42%",
        st0.metadata_overhead_pct
    );

    // Arbitrary sizes & power-of-two alignments (including 2 MiB = 512 frames alignment)
    let e_big = arena
        .allocate(512, 512, None, AfpmAllocFlags::ZEROED, Some(&hal))
        .unwrap();
    assert_eq!(e_big.base_pfn.0 % 512, 0);

    let e_odd = arena
        .allocate(7, 4, None, AfpmAllocFlags::NONE, None)
        .unwrap();
    assert_eq!(e_odd.base_pfn.0 % 4, 0);

    // Shrink 512 -> 128 frames, returning 384 frames immediately
    let e_shrunk = arena.shrink_extent(e_big.base_pfn, 128).unwrap();
    assert_eq!(arena.free_frames(), 4096 - 128 - 7);

    // Relocate e_odd with 64-frame alignment while preserving written bytes
    hal.phys_write_u64(e_odd.base_phys(), 0x1122_3344_5566_7788)
        .unwrap();
    let e_reloc = arena.relocate_extent(e_odd.base_pfn, 64, &hal).unwrap();
    assert_eq!(e_reloc.base_pfn.0 % 64, 0);
    assert_eq!(
        hal.phys_read_u64(e_reloc.base_phys()).unwrap(),
        0x1122_3344_5566_7788
    );

    arena.deallocate(e_shrunk.base_pfn).unwrap();
    arena.deallocate(e_reloc.base_pfn).unwrap();
    assert_eq!(arena.free_frames(), 4096);
    assert_eq!(arena.audit().unwrap(), 4096);
}

#[test]
fn test_aome_all_31_size_classes_and_large_extents() {
    let hal = Arc::new(HostSimulatedHal::new_uma(16 * 1024 * 1024, 4));
    let engine = AimaEngine::new(hal, MonitoringMode::LowOverhead, 64, 0xABCD_1234).unwrap();

    let mut handles = Vec::new();
    for (idx, &cls_size) in SIZE_CLASSES.iter().enumerate() {
        let req = cls_size.saturating_sub(1).max(1);
        let h = engine
            .alloc_object(req, 1, AomeObjectFlags::ZERO_ON_ALLOC)
            .unwrap();
        assert_eq!(h.size_class, Some(idx as u8));
        assert_eq!(h.allocated_bytes, cls_size);
        let pattern = vec![(idx as u8).wrapping_add(1); req];
        engine.write_object(&h, 0, &pattern).unwrap();
        let mut back = vec![0u8; req];
        engine.read_object(&h, 0, &mut back).unwrap();
        assert_eq!(back, pattern);
        handles.push(h);
    }

    // Large objects (> 4096 B) routed seamlessly via AFPM
    let large1 = engine
        .alloc_object(8192, 4096, AomeObjectFlags::ZERO_ON_ALLOC)
        .unwrap();
    assert_eq!(large1.size_class, None);
    let large2 = engine
        .alloc_object(65536, 4096, AomeObjectFlags::NONE)
        .unwrap();
    assert_eq!(large2.allocated_bytes, 65536);

    let frag = engine.fragmentation_report();
    assert_eq!(frag.active_small_objects, 31);
    assert_eq!(frag.active_large_objects, 2);

    for h in handles {
        engine.free_object(&h).unwrap();
    }
    engine.free_object(&large1).unwrap();
    engine.free_object(&large2).unwrap();

    assert_eq!(engine.audit_all().unwrap(), 4096);
}

#[test]
fn test_aome_magazine_cpu_drain_and_quarantine_uaf_cycle() {
    let hal = Arc::new(HostSimulatedHal::new_uma(4 * 1024 * 1024, 2));
    let engine = AimaEngine::new(Arc::clone(&hal), MonitoringMode::LowOverhead, 4, 0x9988_7766).unwrap();

    // Quarantine depth = 4: freeing 5 objects pushes #1 out of quarantine cleanly.
    let qflags = AomeObjectFlags::QUARANTINE_ON_FREE | AomeObjectFlags::POISON_ON_FREE;
    let mut freed_handles = Vec::new();
    for _ in 0..5 {
        let h = engine.alloc_object(64, 8, qflags).unwrap();
        freed_handles.push(h);
    }
    for (i, h) in freed_handles.iter().enumerate() {
        engine.free_object(h).unwrap();
        if i < 4 {
            assert_eq!(engine.free_object(h), Err(AimaError::UseAfterFree));
        }
    }

    // CPU cache magazine hit & hot-unplug drain check
    hal.set_current_cpu_for_test(CpuId(1));
    let m1 = engine.alloc_object(128, 8, AomeObjectFlags::NONE).unwrap();
    engine.free_object(&m1).unwrap();
    let drained = engine.aome().lock().drain_cpu_magazine(CpuId(1));
    assert!(drained >= 1);
}

#[test]
fn test_anme_uma_numa_cxl_pmem_failover_and_migration() {
    let page = PAGE_SIZE as u64;
    // Construct custom 3-node topology: Node 0 DDR, Node 1 DDR, Node 2 CXL (enabled), Node 3 PMEM (disabled!).
    let caps_no_pmem = HalCapabilities {
        acpi_srat_slit: true,
        cxl_cedt_dvsec: true,
        pmem_nfit: false,
        x86_64_pml4: true,
        ..Default::default()
    };
    let descs = vec![
        PhysMemoryDescriptor {
            base: PhysAddr(0),
            size: 128 * page,
            kind: PhysMemoryKind::Usable,
            node_id: NumaNodeId(0),
        },
        PhysMemoryDescriptor {
            base: PhysAddr(256 * page),
            size: 128 * page,
            kind: PhysMemoryKind::Usable,
            node_id: NumaNodeId(1),
        },
        PhysMemoryDescriptor {
            base: PhysAddr(512 * page),
            size: 128 * page,
            kind: PhysMemoryKind::CxlMemory,
            node_id: NumaNodeId(2),
        },
    ];
    let topo = CpuTopologyInfo {
        cpu_count: 3,
        node_count: 3,
        cache_line_bytes: 64,
        cpu_to_node: vec![NumaNodeId(0), NumaNodeId(1), NumaNodeId(2)],
        distance_matrix: vec![
            10, 20, 40,
            20, 10, 35,
            40, 35, 10,
        ],
    };

    let hal = Arc::new(HostSimulatedHal::new_custom(caps_no_pmem, descs, topo));
    let engine = AimaEngine::new(Arc::clone(&hal), MonitoringMode::LowOverhead, 16, 42).unwrap();

    // TierPreferred(CxlMemory) lands on Node 2 cleanly
    let cxl_ext = engine
        .alloc_frames(
            2,
            1,
            None,
            AfpmAllocFlags::NONE,
            PlacementPolicy::TierPreferred(MemoryTier::CxlMemory),
        )
        .unwrap();
    assert_eq!(cxl_ext.node_id, NumaNodeId(2));

    // PMEM capability disabled -> must return UnsupportedPlatformFeature
    assert_eq!(
        engine.alloc_frames(
            1,
            1,
            None,
            AfpmAllocFlags::NONE,
            PlacementPolicy::TierPreferred(MemoryTier::PersistentMemory),
        ),
        Err(AimaError::UnsupportedPlatformFeature)
    );

    // Offline Node 0 -> LocalFirst from CPU 0 fails over to closest online Node 1
    engine
        .anme()
        .lock()
        .set_node_health(NumaNodeId(0), NodeHealth::Offline)
        .unwrap();
    let fallback_ext = engine
        .alloc_frames(2, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst)
        .unwrap();
    assert_eq!(fallback_ext.node_id, NumaNodeId(1));

    // Live migration Node 1 -> Node 2 preserves data bytes
    hal.phys_write_u64(fallback_ext.base_phys(), 0xFEED_FACE_0102_0304)
        .unwrap();
    let migrated = engine
        .anme()
        .lock()
        .migrate_extent_to_node(hal.as_ref(), fallback_ext, NumaNodeId(2))
        .unwrap();
    assert_eq!(migrated.node_id, NumaNodeId(2));
    assert_eq!(
        hal.phys_read_u64(migrated.base_phys()).unwrap(),
        0xFEED_FACE_0102_0304
    );

    engine.free_frames(cxl_ext).unwrap();
    engine.free_frames(migrated).unwrap();
}

#[test]
fn test_vmm_pml4_pml5_wx_guard_tlb_ordering_and_cow() {
    let hal = Arc::new(HostSimulatedHal::new_uma(8 * 1024 * 1024, 2));
    let engine = AimaEngine::new(Arc::clone(&hal), MonitoringMode::LowOverhead, 16, 100).unwrap();

    let mut parent = engine
        .create_vmm_space(Asid(10), X86_64PagingMode::Pml4, true)
        .unwrap();
    let mut child = engine
        .create_vmm_space(Asid(11), X86_64PagingMode::Pml5, true)
        .unwrap();

    {
        let mut anme = engine.anme().lock();
        let arena = anme.arena_mut(NumaNodeId(0)).unwrap();

        // Reject W+X
        assert_eq!(
            parent.map_region(
                hal.as_ref(),
                arena,
                VirtAddr(0x1000_0000),
                4096,
                VmPermissions::READ | VmPermissions::WRITE | VmPermissions::EXEC,
                VmRegionKind::Anonymous,
                false,
            ),
            Err(AimaError::WxViolation)
        );

        // Map guarded RW region
        parent
            .map_region(
                hal.as_ref(),
                arena,
                VirtAddr(0x2000_0000),
                8192,
                VmPermissions::READ | VmPermissions::WRITE | VmPermissions::USER,
                VmRegionKind::Anonymous,
                true,
            )
            .unwrap();

        let (paddr, _) = parent.translate(hal.as_ref(), VirtAddr(0x2000_1000)).unwrap();
        hal.phys_write_u64(paddr, 0xABCD_EF01_2345_6789).unwrap();

        // Guard page fault detection
        assert_eq!(
            parent.handle_page_fault(
                hal.as_ref(),
                arena,
                VirtAddr(0x2000_2004),
                PageFaultAccess::Read
            ),
            Err(AimaError::GuardViolation)
        );

        // COW share -> child write splits only touched page
        parent
            .share_region_cow(
                &mut child,
                hal.as_ref(),
                arena,
                VirtAddr(0x2000_0000),
                VirtAddr(0x8000_0000),
            )
            .unwrap();

        let cow_phys = child
            .handle_page_fault(
                hal.as_ref(),
                arena,
                VirtAddr(0x8000_1000),
                PageFaultAccess::Write,
            )
            .unwrap();
        assert_ne!(cow_phys, paddr);
        assert_eq!(hal.phys_read_u64(cow_phys).unwrap(), 0xABCD_EF01_2345_6789);
        assert!(hal.tlb_shootdown_count() >= 4);

        child.teardown(hal.as_ref(), arena).unwrap();
        parent.teardown(hal.as_ref(), arena).unwrap();
    }

    assert_eq!(engine.audit_all().unwrap(), 2048);
}

#[test]
fn test_smm_canary_refcount_overflow_corruption_and_safety_log() {
    let hal = Arc::new(HostSimulatedHal::new_uma(4 * 1024 * 1024, 2));
    let engine = AimaEngine::new(hal, MonitoringMode::LowOverhead, 8, 0x55AA_55AA).unwrap();

    let h = engine
        .alloc_object(48, 8, AomeObjectFlags::CANARY_GUARD)
        .unwrap();
    engine
        .aome()
        .lock()
        .inject_canary_corruption_for_test(&h)
        .unwrap();
    assert_eq!(engine.free_object(&h), Err(AimaError::CanaryMismatch));

    let ext = engine
        .alloc_frames(1, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst)
        .unwrap();
    engine.free_frames(ext).unwrap();
    assert_eq!(engine.free_frames(ext), Err(AimaError::DoubleFree));

    engine
        .anme()
        .lock()
        .arena_mut(NumaNodeId(0))
        .unwrap()
        .inject_corruption_for_test(Pfn(500))
        .unwrap();
    assert_eq!(engine.audit_all(), Err(AimaError::CorruptionDetected));

    let log = engine.safety_log_snapshot();
    assert_eq!(log.len(), 3);
}

#[test]
fn test_smp_multithread_concurrent_stress() {
    let hal = Arc::new(HostSimulatedHal::new_uma(16 * 1024 * 1024, 4));
    let engine = Arc::new(AimaEngine::new(hal, MonitoringMode::LowOverhead, 0, 777).unwrap());
    let lock_free_stack = Arc::new(TaggedAtomicStack::new(512));
    for i in 0..512u32 {
        lock_free_stack.push(i).unwrap();
    }

    let mut handles = Vec::new();
    for t in 0..4u32 {
        let eng = Arc::clone(&engine);
        let stk = Arc::clone(&lock_free_stack);
        handles.push(thread::spawn(move || {
            for i in 0..2_500u32 {
                let h = eng
                    .alloc_object(32 + ((i as usize + t as usize) % 512), 8, AomeObjectFlags::NONE)
                    .unwrap();
                eng.free_object(&h).unwrap();

                if let Some(slot) = stk.pop() {
                    stk.push(slot).unwrap();
                }
            }
        }));
    }

    for jh in handles {
        jh.join().unwrap();
    }

    let snap = engine.monitor_snapshot();
    assert_eq!(snap.alloc_ops, 10_000);
    assert_eq!(snap.free_ops, 10_000);
    assert!(engine.aome().stats().acquisitions >= 20_000);
    assert_eq!(engine.audit_all().unwrap(), 4096);
}

#[test]
fn test_mon_three_modes_and_pressure_transitions() {
    let hal = Arc::new(HostSimulatedHal::new_uma(100 * PAGE_SIZE as u64, 1));
    let engine = AimaEngine::new(hal, MonitoringMode::Disabled, 0, 1).unwrap();

    // Disabled writes zero telemetry
    let e0 = engine
        .alloc_frames(10, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst)
        .unwrap();
    assert_eq!(engine.monitor_snapshot().alloc_ops, 0);
    engine.free_frames(e0).unwrap();

    // Switch to Detailed and climb through Elevated -> Critical -> Exhausted
    engine.monitor().set_mode(MonitoringMode::Detailed);
    let e_elev = engine
        .alloc_frames(72, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst)
        .unwrap();
    assert_eq!(engine.memory_pressure(), MemoryPressure::Elevated);

    let e_crit = engine
        .alloc_frames(15, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst)
        .unwrap();
    assert_eq!(engine.memory_pressure(), MemoryPressure::Critical);

    let e_exh = engine
        .alloc_frames(10, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst)
        .unwrap();
    assert_eq!(engine.memory_pressure(), MemoryPressure::Exhausted);
    let e_rem = engine
        .alloc_frames(3, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst)
        .unwrap();
    assert_eq!(
        engine.alloc_frames(1, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst),
        Err(AimaError::OutOfMemory)
    );
    assert_eq!(engine.monitor_snapshot().oom_events, 1);

    let pct = engine.monitor().latency_percentiles();
    assert_eq!(pct.samples, 4);
    assert!(pct.min <= pct.p50 && pct.p50 <= pct.p99 && pct.p99 <= pct.max);

    engine.free_frames(e_elev).unwrap();
    engine.free_frames(e_crit).unwrap();
    engine.free_frames(e_exh).unwrap();
    engine.free_frames(e_rem).unwrap();
    assert_eq!(engine.memory_pressure(), MemoryPressure::Normal);
}

#[test]
fn test_256tb_sparse_address_space_profile() {
    // Demonstrate PROF-EXA-256T sparse physical RAM backing across a 128 TiB offset
    let hal = HostSimulatedHal::new_uma(64 * 1024 * 1024, 1);
    let high_paddr = PhysAddr(128u64 << 40); // 128 TiB byte boundary
    hal.phys_write_u64(high_paddr, 0x2567_ABCD_EF01_2345).unwrap();
    assert_eq!(hal.phys_read_u64(high_paddr).unwrap(), 0x2567_ABCD_EF01_2345);
    assert_eq!(hal.backing_frames_allocated(), 1);
}

#[test]
fn test_one_million_scale_lifecycle_and_records() {
    // Execute 1,000,000+ physical & object lifecycle operations cleanly under bounded RAM.
    let hal = Arc::new(HostSimulatedHal::new_uma(16 * 1024 * 1024, 2)); // 4096 frames
    let engine = AimaEngine::new(hal, MonitoringMode::LowOverhead, 0, 0xFACE_B00C).unwrap();

    // 500 batches * (500 AFPM alloc/free pairs + 500 AOME alloc/free pairs) = 1,000,000 ops!
    // Keeps each inner batch in a reusable local Vec of length 500.
    let mut afpm_batch = Vec::with_capacity(500);
    let mut aome_batch = Vec::with_capacity(500);

    for batch in 0..500usize {
        for _ in 0..500 {
            let ext = engine
                .alloc_frames(1, 1, None, AfpmAllocFlags::NONE, PlacementPolicy::LocalFirst)
                .unwrap();
            afpm_batch.push(ext);
        }
        for ext in afpm_batch.drain(..) {
            engine.free_frames(ext).unwrap();
        }

        for j in 0..500 {
            let sz = 16 + (((batch + j) & 15) * 32);
            let h = engine.alloc_object(sz, 8, AomeObjectFlags::NONE).unwrap();
            aome_batch.push(h);
        }
        for h in aome_batch.drain(..) {
            engine.free_object(&h).unwrap();
        }
    }

    let snap = engine.monitor_snapshot();
    assert_eq!(snap.alloc_ops, 500_000);
    assert_eq!(snap.free_ops, 500_000);
    assert_eq!(snap.active_bytes, 0);
    assert_eq!(engine.fragmentation_report().active_small_objects, 0);
    assert_eq!(engine.fragmentation_report().active_large_objects, 0);
    let reclaimed = engine.reclaim_empty_slabs().unwrap();
    assert!(reclaimed > 0);
    assert_eq!(engine.anme().lock().total_free_frames(), 4096);
    assert_eq!(engine.audit_all().unwrap(), 4096);
}
