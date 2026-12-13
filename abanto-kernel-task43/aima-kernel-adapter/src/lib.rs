#![cfg_attr(not(test), no_std)]

pub mod error;

#[path = "../../AIMA-1.0.0-RC1/src/common/mod.rs"]
pub mod common;

pub mod hal_adapter;
pub mod afpm_adapter;
pub mod anme_adapter;
pub mod smm_adapter;
pub mod aome_adapter;
pub mod mon_adapter;
pub mod vmm_adapter;
pub mod smp_adapter;

#[cfg(test)]
mod adapter_tests {
    use super::afpm_adapter::{AfpmFrameTable, FrameState, MemoryZone};
    use super::anme_adapter::{
        order_remote_candidates, validate_zone_capability, AnmePolicy, AnmeTopologyCoordinator,
        LOCAL_DISTANCE, MAX_NUMA_NODES,
    };
    use super::aome_adapter::{
        select_size_class_with_canary, KernelAomePool, KernelFrameBacking, ALLOC_FLAG_CANARY_GUARD,
        ALLOC_FLAG_POISON_ON_FREE, ALLOC_FLAG_QUARANTINE_ON_FREE, ALLOC_FLAG_ZERO_ON_ALLOC,
        ALLOC_FLAG_ZERO_ON_FREE, PHYSICAL_CANARY_BYTES, POISON_BYTE, SIZE_CLASSES,
    };
    use super::common::{Pfn, VirtAddr, PAGE_SIZE};
    use super::error::AimaError;
    use super::hal_adapter::{
        AbantoKernelHalInfo, HalAcpiNumaSnapshot, HalCapabilities, HalSratCpuEntry, HalSratMemEntry,
    };
    use super::mon_adapter::{
        compute_percentiles, AimaKernelMonitor, MemoryPressure, MonitoringMode,
    };
    use super::smm_adapter::{
        SafetyDiagnosticRing, SafetyViolationKind, SmmCanaryEngine, SubsystemTag,
    };
    use super::smp_adapter::AimaSmpRegistry;
    use super::vmm_adapter::{
        guard_page_below, is_canonical, is_kernel_or_mmio_region, select_vmm_frame_node,
        should_trigger_cow, user_range_overflows, validate_user_layout_disjoint,
        validate_user_mapping, validate_user_mapping_result, MMIO_GUARD_END, MMIO_GUARD_START,
        VmmNodePolicy,
    };

    #[repr(C, align(4096))]
    #[derive(Clone, Copy)]
    struct AlignedPage([u8; PAGE_SIZE]);

    struct MockRamBacking {
        _ram: Vec<AlignedPage>,
        base_addr: usize,
        allocated: Vec<bool>,
        active_frames: usize,
    }

    impl MockRamBacking {
        fn new(frames: usize) -> Self {
            let mut ram = vec![AlignedPage([0u8; PAGE_SIZE]); frames];
            let base_addr = ram.as_mut_ptr() as usize;
            Self {
                _ram: ram,
                base_addr,
                allocated: vec![false; frames],
                active_frames: 0,
            }
        }
    }

    impl KernelFrameBacking for MockRamBacking {
        unsafe fn alloc_extent(&mut self, frames: usize, align_frames: usize) -> Option<usize> {
            let total = self.allocated.len();
            let mut idx = 0usize;
            while idx + frames <= total {
                let phys = self.base_addr + idx * PAGE_SIZE;
                let align_bytes = align_frames.max(1) * PAGE_SIZE;
                if (phys & (align_bytes - 1)) == 0
                    && (idx..idx + frames).all(|f| !self.allocated[f])
                {
                    for f in idx..idx + frames {
                        self.allocated[f] = true;
                    }
                    self.active_frames += frames;
                    return Some(phys);
                }
                idx += 1;
            }
            None
        }

        unsafe fn free_extent(&mut self, phys: usize, frames: usize) {
            assert!(phys >= self.base_addr);
            let idx = (phys - self.base_addr) / PAGE_SIZE;
            assert_eq!(phys, self.base_addr + idx * PAGE_SIZE);
            for f in idx..idx + frames {
                assert!(self.allocated[f], "double free in mock backing");
                self.allocated[f] = false;
            }
            self.active_frames -= frames;
        }
    }

    #[test]
    fn test_afpm_radix_coalesce_split_refcount_quarantine_audit() {
        const FRAMES: usize = 256;
        const LEAF: usize = FRAMES / 64;
        const L1: usize = 1;
        let mut tbl: AfpmFrameTable<FRAMES, LEAF, L1> = AfpmFrameTable::new();
        tbl.init_reserved_low(32);

        for idx in 128..FRAMES {
            tbl.assign_frame_node(idx, 1);
        }
        assert_eq!(tbl.free_frames_count(), 224);
        assert_eq!(tbl.used_total_frames(), 32);

        let f1 = tbl.allocate_one_on_node(1, 32).unwrap();
        assert!(f1 >= 128);
        assert_eq!(tbl.node_owner(f1), 1);

        let (ext_pfn, ext_owner) = tbl.allocate_contiguous(8, 4, 32, Some(0)).unwrap();
        assert_eq!(ext_owner, 0);
        assert_eq!(ext_pfn.0 % 4, 0);

        // CoW shared refcount prevents deallocation until last reference drops.
        assert_eq!(tbl.inc_refcount(ext_pfn).unwrap(), 2);
        assert_eq!(tbl.deallocate_pfn(ext_pfn).unwrap(), (0, 0));
        assert_eq!(tbl.deallocate_pfn(ext_pfn).unwrap(), (8, 0));
        assert_eq!(tbl.deallocate_pfn(ext_pfn), Err(AimaError::DoubleFree));

        // Freeing adjacent extents triggers right-neighbor coalescing, then 1-frame alloc splits.
        let (a, _) = tbl.allocate_contiguous(4, 1, 32, Some(0)).unwrap();
        let (b, _) = tbl.allocate_contiguous(4, 1, 32, Some(0)).unwrap();
        assert_eq!(b.0, a.0 + 4);
        let _ = tbl.deallocate_pfn(b).unwrap();
        let _ = tbl.deallocate_pfn(a).unwrap();
        assert!(tbl.metrics().5 >= 1, "expected coalesce_ops >= 1");
        assert!(tbl.entry(a.0 as usize).unwrap().span_or_offset() >= 8);

        let split_f = tbl.allocate_one_on_node(0, a.0 as usize).unwrap();
        assert_eq!(split_f, a.0 as usize);
        assert!(tbl.metrics().6 >= 1, "expected split_ops >= 1");
        assert_eq!(tbl.entry(split_f + 1).unwrap().state(), FrameState::FreeHead);
        let _ = tbl.deallocate_pfn(Pfn(split_f as u64)).unwrap();

        // Free node-1 frame and quarantine a frame
        let _ = tbl.deallocate_pfn(Pfn(f1 as u64)).unwrap();
        tbl.quarantine_pfn(Pfn(40)).unwrap();
        assert_eq!(tbl.deallocate_pfn(Pfn(40)), Err(AimaError::Quarantined));
        assert!(tbl.audit_range(0, FRAMES).is_ok());

        // Fault injection on tag bits must be caught by audit_range
        tbl.corrupt_tag_for_test(Pfn(33), 1u64 << 52);
        assert_eq!(tbl.audit_range(0, FRAMES), Err(AimaError::CorruptionDetected));
    }

    #[test]
    fn test_afpm_remote_fallback_snapshot_restore() {
        const FRAMES: usize = 128;
        const LEAF: usize = FRAMES / 64;
        let mut tbl: AfpmFrameTable<FRAMES, LEAF, 1> = AfpmFrameTable::new();
        tbl.init_reserved_low(16);
        for i in 64..FRAMES {
            tbl.assign_frame_node(i, 1);
        }
        let mut bak = [0u64; LEAF];
        tbl.snapshot_leaf_free(&mut bak);
        let pre_free = tbl.free_frames_count();
        let pre_used = tbl.used_total_frames() - 16;
        let pre_ops = tbl.alloc_count();

        tbl.mask_node_free_for_test(0, 16);
        assert_eq!(tbl.allocate_one_on_node(0, 16), None);
        let rem = tbl.allocate_one_on_node(1, 16).unwrap();
        assert!(rem >= 64);

        tbl.restore_after_remote_fallback_test(
            Some(Pfn(rem as u64)),
            &bak,
            pre_used,
            pre_free,
            pre_ops,
        );
        assert!(tbl.leaf_free_matches(&bak));
        assert_eq!(tbl.free_frames_count(), pre_free);
        assert!(tbl.audit_range(0, FRAMES).is_ok());
    }

    #[test]
    fn test_anme_slit_candidate_order_and_capability_gate() {
        let mut dist = [[255u8; MAX_NUMA_NODES]; MAX_NUMA_NODES];
        dist[0][1] = 40;
        dist[0][2] = 15;
        dist[0][3] = 20;
        let mut out = [0u8; MAX_NUMA_NODES];
        let cnt = order_remote_candidates(0, 4, &dist, &mut out);
        assert_eq!(cnt, 3);
        assert_eq!(&out[..3], &[2, 3, 1]);

        let caps_basic = AbantoKernelHalInfo::kernel_caps(true);
        assert!(validate_zone_capability(&caps_basic, MemoryZone::Standard).is_ok());
        assert_eq!(
            validate_zone_capability(&caps_basic, MemoryZone::CxlPool),
            Err(AimaError::UnsupportedPlatformFeature)
        );
        assert_eq!(
            validate_zone_capability(&caps_basic, MemoryZone::Persistent),
            Err(AimaError::UnsupportedPlatformFeature)
        );
        let caps_ext = HalCapabilities {
            cxl_cedt_dvsec: true,
            pmem_nfit: true,
            ..caps_basic
        };
        assert!(validate_zone_capability(&caps_ext, MemoryZone::CxlPool).is_ok());
        assert!(validate_zone_capability(&caps_ext, MemoryZone::Persistent).is_ok());
    }

    #[test]
    fn test_aome_slabs_canaries_quarantine_reclaim_and_large_extents() {
        let mut backing = MockRamBacking::new(64);
        let mut pool: KernelAomePool<8, 8> = KernelAomePool::new();
        let canary = SmmCanaryEngine::new(0xCAFE_BABE_1234_5678);
        let mut diag: SafetyDiagnosticRing<16> = SafetyDiagnosticRing::new();

        unsafe {
            // Canary-protected small objects (16B -> rounds to 24B class, 4088 -> 4096B class)
            let cls_4088 = select_size_class_with_canary(4088, 1, true).unwrap().unwrap();
            assert_eq!(SIZE_CLASSES[cls_4088], 4096);
            assert_eq!(select_size_class_with_canary(4089, 1, true).unwrap(), None);

            let p1 = pool
                .kmalloc(
                    &mut backing,
                    24,
                    16,
                    ALLOC_FLAG_ZERO_ON_ALLOC | ALLOC_FLAG_CANARY_GUARD | ALLOC_FLAG_ZERO_ON_FREE,
                    &canary,
                    &mut diag,
                    1,
                )
                .unwrap();
            assert_eq!(p1 & 15, 0);
            // Corrupt trailing canary byte and expect CanaryMismatch + diagnostic record.
            let slot_sz = SIZE_CLASSES[select_size_class_with_canary(24, 16, true).unwrap().unwrap()];
            let canary_ptr = (p1 + slot_sz - PHYSICAL_CANARY_BYTES) as *mut u8;
            *canary_ptr ^= 0xFF;
            assert_eq!(
                pool.kfree(&mut backing, p1, &canary, &mut diag, 2),
                Err(AimaError::CanaryMismatch)
            );
            assert_eq!(diag.total_events(), 1);
            // Fix canary so clean free & poison check pass
            *canary_ptr ^= 0xFF;
            assert!(pool
                .kfree_with_flags(
                    &mut backing,
                    p1,
                    ALLOC_FLAG_POISON_ON_FREE | ALLOC_FLAG_QUARANTINE_ON_FREE,
                    &canary,
                    &mut diag,
                    3
                )
                .is_ok());
            assert_eq!(*(p1 as *const u8), POISON_BYTE);
            assert_eq!(
                pool.kfree(&mut backing, p1, &canary, &mut diag, 4),
                Err(AimaError::UseAfterFree)
            );
            assert_eq!(pool.reclaim_quarantine(&mut backing), 1);
            assert_eq!(backing.active_frames, 0);

            // Double free on reclaimed empty space returns DoubleFree.
            assert_eq!(
                pool.kfree(&mut backing, p1, &canary, &mut diag, 5),
                Err(AimaError::DoubleFree)
            );

            // Large extent (> 4096 B) backed directly by frames.
            let big = pool
                .kmalloc(
                    &mut backing,
                    12_288,
                    4096,
                    ALLOC_FLAG_ZERO_ON_ALLOC | ALLOC_FLAG_ZERO_ON_FREE,
                    &canary,
                    &mut diag,
                    6,
                )
                .unwrap();
            assert_eq!(backing.active_frames, 3);
            assert_eq!(pool.stats().active_large_objects, 1);
            assert_eq!(
                pool.kfree(&mut backing, big, &canary, &mut diag, 7).unwrap(),
                12_288
            );
            assert_eq!(backing.active_frames, 0);
            assert_eq!(pool.stats().active_slabs, 0);
        }
    }

    #[test]
    fn test_smm_canary_refcount_and_bounded_ring() {
        let smm = SmmCanaryEngine::new(0x1234_5678_9ABC_DEF0);
        let c = smm.compute_canary(0x4000, 3, 77);
        assert!(smm.verify_canary(c, 0x4000, 3, 77).is_ok());
        assert_eq!(
            smm.verify_canary(c ^ 1, 0x4000, 3, 77),
            Err(AimaError::CanaryMismatch)
        );
        assert_eq!(
            SmmCanaryEngine::checked_inc_ref(10, 10),
            Err(AimaError::RefcountOverflow)
        );
        assert_eq!(
            SmmCanaryEngine::checked_dec_ref(0),
            Err(AimaError::RefcountUnderflow)
        );

        let mut ring: SafetyDiagnosticRing<2> = SafetyDiagnosticRing::new();
        ring.record(SafetyViolationKind::DoubleFree, SubsystemTag::Aome, 0x100, 1);
        ring.record(SafetyViolationKind::CanaryMismatch, SubsystemTag::Smm, 0x200, 2);
        ring.record(SafetyViolationKind::WxViolation, SubsystemTag::Vmm, 0x300, 3);
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.total_events(), 3);
        let mut snap = [super::smm_adapter::SafetyDiagnosticRecord::ZEROED; 4];
        let n = ring.copy_recent(&mut snap);
        assert_eq!(n, 2);
        assert_eq!(snap[0].address_or_pfn, 0x200);
        assert_eq!(snap[1].address_or_pfn, 0x300);
    }

    #[test]
    fn test_mon_modes_cas_peak_pressure_and_percentiles() {
        let mon = AimaKernelMonitor::new();
        mon.record_alloc(4096);
        assert_eq!(mon.snapshot().alloc_ops, 0);

        mon.set_mode(MonitoringMode::Detailed);
        for _ in 0..100 {
            mon.record_alloc(100);
        }
        assert_eq!(mon.snapshot().peak_active_bytes, 10_000);
        assert_eq!(mon.pressure(11_500), MemoryPressure::Critical);
        mon.record_free(5_000);
        assert_eq!(mon.snapshot().active_bytes, 5_000);
        assert_eq!(mon.snapshot().peak_active_bytes, 10_000);

        let mut samples = [90u64, 10, 50, 30, 70, 20, 80, 40, 60, 100];
        let pct = compute_percentiles(&mut samples);
        assert_eq!(pct.min, 10);
        assert_eq!(pct.max, 100);
        assert!(pct.p99 >= pct.p95 && pct.p95 >= pct.p50);
    }

    #[test]
    fn test_vmm_policy_and_hal_capabilities() {
        assert!(is_canonical(0x4000_0000));
        assert!(is_canonical(0xFFFF_8000_0000_0000));
        assert!(!is_canonical(0x0000_8000_0000_0000));

        assert!(validate_user_mapping(0x4000_1000, 0x4000_0000, true, false));
        assert!(!validate_user_mapping(0x4000_1000, 0x4000_0000, true, true)); // W^X
        assert!(!validate_user_mapping(0x4000_1001, 0x4000_0000, false, true)); // unaligned
        assert!(!validate_user_mapping(0x2000_0000, 0x4000_0000, true, false)); // below user base
        assert_eq!(guard_page_below(0x4010_0000), Some(0x400F_F000));
        assert!(should_trigger_cow(1 << 9, 1 << 9, true));
        assert!(!should_trigger_cow(1 << 9, 1 << 9, false));

        let caps = AbantoKernelHalInfo::kernel_caps(true);
        assert!(caps.x86_64_pml4);
        assert!(!caps.x86_64_pml5);
        assert!(!caps.cxl_cedt_dvsec);
        assert!(!caps.pmem_nfit);
        assert!(!AbantoKernelHalInfo::phys_is_4k_aligned(super::common::PhysAddr(0x1001)));
        assert!(VirtAddr(0x4000_0000).is_aligned(PAGE_SIZE as u64));
        assert_eq!(
            validate_user_mapping_result(0x4000_1000, 0x4000_0000, true, true),
            Err(AimaError::WxViolation)
        );
    }

    #[test]
    fn test_anme_auto_discovery_overlap_x2apic_and_fallbacks() {
        // 1. Missing/invalid SRAT -> automatic single-node UMA fallback synced to AIMA-SMP
        let smp = AimaSmpRegistry::new();
        smp.register_cpu(0, 0, true).unwrap();
        smp.register_cpu(1, 260, true).unwrap();

        let empty_snap = HalAcpiNumaSnapshot::empty(128 * 1024 * 1024);
        let mut coord = AnmeTopologyCoordinator::new();
        let sum_uma = coord.discover_and_configure(&empty_snap, Some(&smp));
        assert_eq!(sum_uma.node_count, 1);
        assert!(sum_uma.fallback_single_node);
        assert_eq!(coord.node_distance(0, 0), LOCAL_DISTANCE);

        // 2. Multi-domain SRAT with non-contiguous domains (1, 3), overlapping ranges, x2APIC > 255, and SLIT
        let mut snap = HalAcpiNumaSnapshot::empty(256 * 1024 * 1024);
        snap.srat_present = true;
        snap.srat_valid = true;
        snap.srat_checksum_ok = true;
        snap.slit_present = true;
        snap.slit_valid = true;
        snap.slit_checksum_ok = true;
        snap.total_cpus = 2;
        snap.cpu_apic_ids[0] = 0;
        snap.cpu_apic_ids[1] = 260;

        snap.srat_cpu_count = 2;
        snap.srat_cpus[0] = HalSratCpuEntry {
            apic_id: 260,
            proximity_domain: 3,
            is_x2apic: true,
        };
        snap.srat_cpus[1] = HalSratCpuEntry {
            apic_id: 0,
            proximity_domain: 1,
            is_x2apic: false,
        };

        snap.srat_mem_count = 2;
        snap.srat_mems[0] = HalSratMemEntry {
            proximity_domain: 1,
            base_addr: 0,
            length: 0x0400_0000, // 64 MiB
            hot_pluggable: false,
            non_volatile: false,
        };
        // Deliberately overlaps end of range 0 by 16 MiB
        snap.srat_mems[1] = HalSratMemEntry {
            proximity_domain: 3,
            base_addr: 0x0300_0000,
            length: 0x0500_0000, // trimmed to [0x0400_0000 .. 0x0800_0000)
            hot_pluggable: true,
            non_volatile: false,
        };

        snap.slit_locality_count = 4;
        snap.slit_matrix[1][3] = 28;
        snap.slit_matrix[3][1] = 32;

        let sum = coord.discover_and_configure(&snap, Some(&smp));
        assert_eq!(sum.node_count, 2);
        assert!(!sum.fallback_single_node);
        assert_eq!(sum.overlap_count, 1);
        assert_eq!(sum.unmapped_cpus, 0);
        // Domain 1 sorted to node 0, domain 3 sorted to node 1
        assert_eq!(coord.cpu_home_node(0), 0);
        assert_eq!(coord.cpu_home_node(1), 1);
        assert_eq!(smp.cpu_node(0), 0);
        assert_eq!(smp.cpu_node(1), 1);
        assert_eq!(smp.node_cpu_mask(0), 0b01);
        assert_eq!(smp.node_cpu_mask(1), 0b10);
        assert_eq!(coord.phys_to_node(0x0100_0000), Some(0));
        assert_eq!(coord.phys_to_node(0x0400_0000), Some(1));
        assert_eq!(coord.nodes[1].total_bytes, 0x0400_0000);
        assert_eq!(coord.node_distance(0, 1), 28);
        assert_eq!(coord.node_distance(1, 0), 32);

        // Policy candidate ordering: LocalFirst vs StrictLocal vs Interleave
        let mut cands = [0u8; MAX_NUMA_NODES];
        let cnt = coord
            .ordered_candidates(0, AnmePolicy::LocalFirst, 0, &mut cands)
            .unwrap();
        assert_eq!(&cands[..cnt], &[0, 1]);
        assert_eq!(
            coord
                .ordered_candidates(0, AnmePolicy::StrictLocal, 0, &mut cands)
                .unwrap(),
            1
        );
        let cnt_il = coord
            .ordered_candidates(0, AnmePolicy::Interleave, 1, &mut cands)
            .unwrap();
        assert_eq!(&cands[..cnt_il], &[1, 0]);
    }

    #[test]
    fn test_anme_transactional_hotplug_cpu_remap_and_afpm_safety() {
        const FRAMES: usize = 256;
        const LEAF: usize = FRAMES / 64;
        let mut afpm: AfpmFrameTable<FRAMES, LEAF, 1> = AfpmFrameTable::new();
        afpm.init_reserved_low(32);
        afpm.assign_range_node(128, 192, 1);
        assert!(afpm.offline_free_range(192, 256).is_ok());

        let smp = AimaSmpRegistry::new();
        smp.register_cpu(0, 0, true).unwrap();
        smp.register_cpu(1, 1, true).unwrap();

        let mut snap = HalAcpiNumaSnapshot::empty(256 * 4096);
        snap.srat_present = true;
        snap.srat_valid = true;
        snap.srat_checksum_ok = true;
        snap.total_cpus = 2;
        snap.cpu_apic_ids[0] = 0;
        snap.cpu_apic_ids[1] = 1;
        snap.srat_cpu_count = 2;
        snap.srat_cpus[0] = HalSratCpuEntry {
            apic_id: 0,
            proximity_domain: 0,
            is_x2apic: false,
        };
        snap.srat_cpus[1] = HalSratCpuEntry {
            apic_id: 1,
            proximity_domain: 1,
            is_x2apic: false,
        };
        snap.srat_mem_count = 2;
        snap.srat_mems[0] = HalSratMemEntry {
            proximity_domain: 0,
            base_addr: 0,
            length: 128 * 4096,
            hot_pluggable: false,
            non_volatile: false,
        };
        snap.srat_mems[1] = HalSratMemEntry {
            proximity_domain: 1,
            base_addr: 128 * 4096,
            length: 64 * 4096,
            hot_pluggable: false,
            non_volatile: false,
        };

        let mut coord = AnmeTopologyCoordinator::new();
        coord.discover_and_configure(&snap, Some(&smp));
        assert_eq!(coord.node_count, 2);

        // 1. Overlapping hot-add must fail cleanly without altering state.
        let gen_before = coord.topology_generation;
        assert_eq!(
            coord.hot_add_memory_range(2, 160 * 4096, 32 * 4096, true, false, |_, _, _| Ok(())),
            Err(AimaError::RegionOverlap)
        );
        assert_eq!(coord.topology_generation, gen_before);

        // 2. Non-overlapping hot-add creates Node 2 and brings AFPM frames [192..256) online.
        let new_node = coord
            .hot_add_memory_range(2, 192 * 4096, 64 * 4096, true, false, |nid, base, end| {
                afpm.online_range((base as usize) / 4096, (end as usize) / 4096, nid as u8)?;
                Ok(())
            })
            .unwrap();
        assert_eq!(new_node, 2);
        assert_eq!(coord.node_count, 3);
        assert_eq!(coord.phys_to_node(200 * 4096), Some(2));
        assert_eq!(afpm.node_owner(200), 2);

        // 3. Allocate a frame on node 2 -> hot-remove MUST reject cleanly leaving node 2 intact.
        let pinned = afpm.allocate_one_on_node(2, 32).unwrap();
        assert!(pinned >= 192);
        let gen_busy = coord.topology_generation;
        let rem_busy = coord.hot_remove_memory_range(192 * 4096, 64 * 4096, |base, end| {
            afpm.offline_free_range((base as usize) / 4096, (end as usize) / 4096)?;
            Ok(())
        });
        assert_eq!(rem_busy, Err(AimaError::PermissionDenied));
        assert_eq!(coord.topology_generation, gen_busy);
        assert_eq!(coord.phys_to_node(200 * 4096), Some(2));

        // 4. Free the frame -> hot-remove now succeeds cleanly.
        afpm.deallocate_pfn(Pfn(pinned as u64)).unwrap();
        let removed_owner = coord
            .hot_remove_memory_range(192 * 4096, 64 * 4096, |base, end| {
                afpm.offline_free_range((base as usize) / 4096, (end as usize) / 4096)?;
                Ok(())
            })
            .unwrap();
        assert_eq!(removed_owner, 2);
        assert_eq!(coord.phys_to_node(200 * 4096), None);
        assert_eq!(coord.nodes[2].total_bytes, 0);

        // 5. Runtime CPU-to-node remap & SLIT distance update propagate cleanly.
        let (old_n, new_n) = coord.update_cpu_node_mapping(1, 0, Some(&smp)).unwrap();
        assert_eq!((old_n, new_n), (1, 0));
        assert_eq!(smp.cpu_node(1), 0);
        assert_eq!(smp.node_cpu_mask(0), 0b11);
        coord.update_distance(0, 1, 35).unwrap();
        assert_eq!(coord.node_distance(0, 1), 35);
    }

    #[test]
    fn test_node_aware_aome_vmm_and_mon_integration() {
        let mut backing = MockRamBacking::new(32);
        let mut pool: KernelAomePool<8, 8> = KernelAomePool::new();
        let canary = SmmCanaryEngine::new(0x9988_7766_5544_3322);
        let mut diag: SafetyDiagnosticRing<16> = SafetyDiagnosticRing::new();
        let mon = AimaKernelMonitor::new();
        mon.set_mode(MonitoringMode::Detailed);

        unsafe {
            let (p0, o0) = pool
                .kmalloc_on_node(
                    &mut backing,
                    64,
                    8,
                    ALLOC_FLAG_ZERO_ON_ALLOC | ALLOC_FLAG_CANARY_GUARD,
                    0,
                    &canary,
                    &mut diag,
                    1,
                )
                .unwrap();
            let (p1, o1) = pool
                .kmalloc_on_node(
                    &mut backing,
                    64,
                    8,
                    ALLOC_FLAG_ZERO_ON_ALLOC | ALLOC_FLAG_CANARY_GUARD,
                    1,
                    &canary,
                    &mut diag,
                    2,
                )
                .unwrap();
            assert_eq!(o0, 0);
            assert_eq!(o1, 1);
            // Node-segregated slabs allocate separate slab pages per node
            assert_ne!(p0 & !0xFFF, p1 & !0xFFF);
            assert_eq!(pool.slab_node_for_addr(p1), Some(1));

            mon.record_node_alloc(0, o0 as usize, 64, false);
            mon.record_node_alloc(1, o1 as usize, 64, true);
            mon.record_topology_update(1);

            let s0 = mon.node_snapshot(0);
            let s1 = mon.node_snapshot(1);
            assert_eq!(s0.local_alloc_hits, 1);
            assert_eq!(s1.vmm_page_allocs, 1);
            assert_eq!(s1.topology_updates, 1);
            assert_eq!(mon.snapshot().topology_updates, 1);

            let (_, fo0) = pool.kfree_on_node(&mut backing, p0, &canary, &mut diag, 3).unwrap();
            let (_, fo1) = pool.kfree_on_node(&mut backing, p1, &canary, &mut diag, 4).unwrap();
            mon.record_node_free(fo0 as usize, 64);
            mon.record_node_free(fo1 as usize, 64);
            assert_eq!(backing.active_frames, 0);
        }

        // VMM placement uses SLIT order for exhausted preferred node.
        let mut dist = [[20u8; MAX_NUMA_NODES]; MAX_NUMA_NODES];
        dist[0][1] = 45;
        dist[0][2] = 15;
        let free = [0usize, 100, 100, 0, 0, 0, 0, 0];
        let p = select_vmm_frame_node(0, VmmNodePolicy::LocalPreferred, 0x4000_0000, 3, &free, &dist);
        assert_eq!(p.selected_node, 2);
        assert!(p.used_fallback);

        // 0x4000_1000 >> 12 = 0x40001 (262145), 262145 % 3 == 2
        let p_il = select_vmm_frame_node(0, VmmNodePolicy::Interleave, 0x4000_1000, 3, &free, &dist);
        assert_eq!(p_il.selected_node, 2);
        // 0x4000_3000 >> 12 = 0x40003 (262147), 262147 % 3 == 1
        let p_il2 = select_vmm_frame_node(0, VmmNodePolicy::Interleave, 0x4000_3000, 3, &free, &dist);
        assert_eq!(p_il2.selected_node, 1);
    }

    #[test]
    fn test_vmm_mmio_guard_and_layout_bounds() {
        let user_base = 0x4000_0000u64;

        // PDPT[3] MMIO region [0xC000_0000 .. 0x1_0000_0000) must always be rejected
        assert!(is_kernel_or_mmio_region(MMIO_GUARD_START, user_base));
        assert!(is_kernel_or_mmio_region(0xFEC0_0000, user_base));
        assert!(is_kernel_or_mmio_region(0xFEE0_0000, user_base));
        assert!(is_kernel_or_mmio_region(0xFFFF_F000, user_base));
        assert!(!validate_user_mapping(MMIO_GUARD_START, user_base, true, false));
        assert!(!validate_user_mapping(0xFEE0_0000, user_base, false, false));
        assert!(!validate_user_mapping(0xFFFF_F000, user_base, true, false));
        assert_eq!(
            validate_user_mapping_result(0xFEE0_0000, user_base, true, false),
            Err(AimaError::PermissionDenied)
        );
        assert_eq!(
            validate_user_mapping_result(MMIO_GUARD_START, user_base, false, false),
            Err(AimaError::PermissionDenied)
        );

        // First page immediately above MMIO window (4 GiB, PDPT[4]) is outside MMIO guard
        assert!(!is_kernel_or_mmio_region(MMIO_GUARD_END, user_base));
        assert!(validate_user_mapping(MMIO_GUARD_END, user_base, true, false));

        // High-half kernel addresses must be rejected even if aligned and W^X clean
        assert!(is_kernel_or_mmio_region(0xFFFF_8000_0000_0000, user_base));
        assert!(!validate_user_mapping(0xFFFF_8000_0000_0000, user_base, true, false));
        assert_eq!(
            validate_user_mapping_result(0xFFFF_8000_0000_0000, user_base, false, false),
            Err(AimaError::PermissionDenied)
        );

        // User address range overflow & stack/heap guard page collision checks
        assert!(user_range_overflows(u64::MAX - 0xFFF, PAGE_SIZE as u64));
        assert!(!user_range_overflows(0x4002_0000, 0x4000));
        assert!(!validate_user_layout_disjoint(0x400F_E000, 0x400F_E000, true));
        assert!(!validate_user_layout_disjoint(0x400F_D001, 0x400F_E000, true));
        assert!(validate_user_layout_disjoint(0x400F_D000, 0x400F_E000, true));
        assert!(!validate_user_layout_disjoint(0x4000_1000, 0, true));
    }

    #[test]
    fn test_aome_quarantine_persistence_and_input_validation() {
        let mut backing = MockRamBacking::new(32);
        let mut pool: KernelAomePool<8, 8> = KernelAomePool::new();
        let canary = SmmCanaryEngine::new(0xDEAD_BEEF_CAFE_BABE);
        let mut diag: SafetyDiagnosticRing<16> = SafetyDiagnosticRing::new();

        unsafe {
            // Zero size and invalid alignments must be rejected cleanly
            assert_eq!(
                pool.kmalloc(&mut backing, 0, 8, 0, &canary, &mut diag, 1),
                Err(AimaError::InvalidSize)
            );
            assert_eq!(
                pool.kmalloc(&mut backing, 32, 0, 0, &canary, &mut diag, 2),
                Err(AimaError::InvalidAlignment)
            );
            assert_eq!(
                pool.kmalloc(&mut backing, 32, 3, 0, &canary, &mut diag, 3),
                Err(AimaError::InvalidAlignment)
            );
            // Overflow / u32 truncation checks on large objects
            assert_eq!(
                pool.kmalloc(&mut backing, usize::MAX, 4096, 0, &canary, &mut diag, 4),
                Err(AimaError::InvalidSize)
            );
            assert_eq!(
                pool.kmalloc(
                    &mut backing,
                    (u32::MAX as usize).saturating_add(1),
                    4096,
                    0,
                    &canary,
                    &mut diag,
                    5
                ),
                Err(AimaError::InvalidSize)
            );

            // Quarantine-on-free flag set at kmalloc time must persist across plain kfree()
            let ptr = pool
                .kmalloc(
                    &mut backing,
                    64,
                    8,
                    ALLOC_FLAG_QUARANTINE_ON_FREE | ALLOC_FLAG_CANARY_GUARD,
                    &canary,
                    &mut diag,
                    6,
                )
                .unwrap();
            assert_eq!(pool.kfree(&mut backing, ptr, &canary, &mut diag, 7).unwrap(), 80);
            assert_eq!(pool.stats().quarantined_objects, 1);
            assert_eq!(
                pool.kfree(&mut backing, ptr, &canary, &mut diag, 8),
                Err(AimaError::UseAfterFree)
            );
            assert_eq!(pool.reclaim_quarantine(&mut backing), 1);
            assert_eq!(pool.stats().quarantined_objects, 0);
            assert_eq!(backing.active_frames, 0);
        }
    }
}

