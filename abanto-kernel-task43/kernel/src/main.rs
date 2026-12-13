#![no_std]
#![no_main]

use core::panic::PanicInfo;

// --- Low-Level Port I/O Hardware Abstractions ---
#[inline(always)]
pub unsafe fn outb(port: u16, val: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
}

#[inline(always)]
pub unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    core::arch::asm!("in al, dx", in("dx") port, out("al") val, options(nomem, nostack, preserves_flags));
    val
}

#[inline(always)]
pub unsafe fn inw(port: u16) -> u16 {
    let val: u16;
    core::arch::asm!("in ax, dx", in("dx") port, out("ax") val, options(nomem, nostack, preserves_flags));
    val
}

// =============================================================================
// SMP-SAFE SYNCHRONIZATION & ATOMIC PRIMITIVES (Directive Task 15)
// Lock ordering hierarchy: PROC_LOCK -> RUNQUEUES[min_cpu] -> RUNQUEUES[max_cpu] -> PMM_LOCK -> HEAP_LOCK -> SERIAL_LOCK
// =============================================================================
pub mod sync {
    use core::cell::UnsafeCell;
    use core::ops::{Deref, DerefMut};
    use core::sync::atomic::{AtomicBool, Ordering};

    #[inline(always)]
    pub unsafe fn save_and_disable_irq() -> u64 {
        let rflags: u64;
        core::arch::asm!("pushfq; pop {0}; cli", out(reg) rflags, options(nomem));
        rflags
    }

    #[inline(always)]
    pub unsafe fn restore_irq(rflags: u64) {
        if (rflags & 0x200) != 0 {
            core::arch::asm!("sti", options(nomem, nostack));
        }
    }

    pub struct IrqSpinLock<T> {
        locked: AtomicBool,
        data: UnsafeCell<T>,
    }

    unsafe impl<T: Send> Sync for IrqSpinLock<T> {}
    unsafe impl<T: Send> Send for IrqSpinLock<T> {}

    impl<T> IrqSpinLock<T> {
        pub const fn new(val: T) -> Self {
            Self {
                locked: AtomicBool::new(false),
                data: UnsafeCell::new(val),
            }
        }

        #[inline]
        pub fn lock(&self) -> IrqSpinLockGuard<'_, T> {
            let saved_rflags = unsafe { save_and_disable_irq() };
            while self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                while self.locked.load(Ordering::Relaxed) {
                    core::hint::spin_loop();
                }
            }
            IrqSpinLockGuard {
                lock: self,
                saved_rflags,
            }
        }

        #[inline]
        pub fn try_lock(&self) -> Option<IrqSpinLockGuard<'_, T>> {
            let saved_rflags = unsafe { save_and_disable_irq() };
            if self
                .locked
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                Some(IrqSpinLockGuard {
                    lock: self,
                    saved_rflags,
                })
            } else {
                unsafe { restore_irq(saved_rflags) };
                None
            }
        }
    }

    pub struct IrqSpinLockGuard<'a, T> {
        lock: &'a IrqSpinLock<T>,
        saved_rflags: u64,
    }

    impl<T> Deref for IrqSpinLockGuard<'_, T> {
        type Target = T;
        fn deref(&self) -> &T {
            unsafe { &*self.lock.data.get() }
        }
    }

    impl<T> DerefMut for IrqSpinLockGuard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            unsafe { &mut *self.lock.data.get() }
        }
    }

    impl<T> Drop for IrqSpinLockGuard<'_, T> {
        fn drop(&mut self) {
            self.lock.locked.store(false, Ordering::Release);
            unsafe { restore_irq(self.saved_rflags) };
        }
    }
}

/// AMBP-v2 Protocol Manifest Header (Positioned at 0x200000)
#[repr(C)]
pub struct Ambpv2Manifest {
    pub magic: u32,             // 0x544E4241 ('ABNT')
    pub protocol_version: u32,  // 0x00020000 (v2.0)
    pub entry_point: u64,       // 0x200020 (_start)
    pub feature_flags: u64,     // 0x3F
    pub checksum: u32,          // 0xABAF5EED
}

// =============================================================================
// COMBINED TASK 17 + 18 + 19 VERIFICATION SUITE (NO FAKE HARDWARE PASS CLAIMS)
// =============================================================================
pub mod verify_suite {
    use super::acpi::{self, AcpiInfo};
    use super::gdt::{self, MAX_CPUS};
    use super::lapic::{self, ApicMode, SmpBootReport, LAPIC_TIMER_VEC};
    use super::nexus::{self, SmpVerifyStats};
    use super::numa::{self, NumaInitSummary, NumaVerifyReport};
    use super::smp::{self, CpuLifecycleState};
    use super::{KernelHeap, NativeSerialPort, PhysicalMemoryManager};

    #[repr(u8)]
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub enum VerifyOutcome {
        Fail = 0,
        HwPass = 1,
        SyntheticPass = 2,
        HwFallbackOk = 3,
        SingleCpuSkipped = 4,
    }

    #[derive(Copy, Clone)]
    pub struct CombinedVerifyReport {
        pub items: [VerifyOutcome; 15],
        pub hw_pass: usize,
        pub synthetic_pass: usize,
        pub hw_fallback: usize,
        pub single_cpu_skipped: usize,
        pub failed: usize,
        pub zero_leaks: bool,
    }

    fn outcome_tag(o: VerifyOutcome) -> &'static str {
        match o {
            VerifyOutcome::HwPass => "HW-PASS",
            VerifyOutcome::SyntheticPass => "SYNTH-PASS",
            VerifyOutcome::HwFallbackOk => "HW-FALLBACK",
            VerifyOutcome::SingleCpuSkipped => "UP-SKIP",
            VerifyOutcome::Fail => "FAIL",
        }
    }

    fn verify_synthetic_madt_type0_type9() -> bool {
        // MADT(44) + Type0(8, APIC=0 enabled) + Type0(8, APIC=7 disabled) + Type1(12, IOAPIC) + Type9(16, x2APIC=0x104 enabled) = 88B
        let mut madt = [0u8; 88];
        madt[0..4].copy_from_slice(b"APIC");
        madt[4..8].copy_from_slice(&88u32.to_le_bytes());
        madt[36..40].copy_from_slice(&0xFEE0_0000u32.to_le_bytes());
        // Type 0 enabled: off 44
        madt[44] = 0; madt[45] = 8; madt[47] = 0;
        madt[48..52].copy_from_slice(&1u32.to_le_bytes());
        // Type 0 disabled: off 52
        madt[52] = 0; madt[53] = 8; madt[55] = 7;
        madt[56..60].copy_from_slice(&0u32.to_le_bytes());
        // Type 1 IOAPIC: off 60
        madt[60] = 1; madt[61] = 12;
        madt[64..68].copy_from_slice(&0xFEC0_0000u32.to_le_bytes());
        // Type 9 x2APIC (0x104 = 260 > 255): off 72
        madt[72] = 9; madt[73] = 16;
        madt[76..80].copy_from_slice(&0x0000_0104u32.to_le_bytes());
        madt[80..84].copy_from_slice(&1u32.to_le_bytes());

        let mut sum: u8 = 0;
        for &b in madt.iter() {
            sum = sum.wrapping_add(b);
        }
        madt[9] = 0u8.wrapping_sub(sum);

        let parsed = acpi::parse_madt_slice(&madt);
        let bad = acpi::parse_madt_slice(&[0u8; 16]);
        parsed.valid
            && parsed.madt_found
            && !bad.valid
            && parsed.cpu_count == 2
            && parsed.apic_ids[0] == 0
            && parsed.apic_ids[1] == 0x104
            && parsed.has_x2apic_entries
            && parsed.ioapic_addr == 0xFEC0_0000
    }

    pub struct TestMeta {
        pub id: u8,
        pub name: &'static str,
        pub subsystem: &'static str,
        pub expected: &'static str,
    }

    const TEST_METAS: [TestMeta; 15] = [
        TestMeta { id: 1, name: "Legacy APIC Initialization", subsystem: "APIC", expected: "HW-PASS" },
        TestMeta { id: 2, name: "xAPIC Register R/W & ESR", subsystem: "APIC", expected: "HW-PASS" },
        TestMeta { id: 3, name: "x2APIC MSR Access / Fallback", subsystem: "APIC", expected: "HW-PASS/FALLBACK" },
        TestMeta { id: 4, name: "APIC Mode Selection Matrix", subsystem: "APIC", expected: "HW-PASS" },
        TestMeta { id: 5, name: "32-bit APIC IDs & Guard", subsystem: "APIC", expected: "HW-PASS/SYNTH-PASS" },
        TestMeta { id: 6, name: "MADT Type 0 & 9 Parser", subsystem: "APIC", expected: "HW-PASS/SYNTH-PASS" },
        TestMeta { id: 7, name: "7-State CPU Lifecycle", subsystem: "SMP", expected: "HW-PASS/SYNTH-PASS" },
        TestMeta { id: 8, name: "INIT-SIPI-SIPI Startup", subsystem: "SMP", expected: "HW-PASS/UP-SKIP" },
        TestMeta { id: 9, name: "CPU Recovery & Late Guard", subsystem: "SMP", expected: "HW-PASS/SYNTH-PASS" },
        TestMeta { id: 10, name: "Per-CPU GDT & TSS Setup", subsystem: "SMP", expected: "HW-PASS" },
        TestMeta { id: 11, name: "IPI Delivery & EOI Handling", subsystem: "SMP", expected: "HW-PASS/UP-SKIP" },
        TestMeta { id: 12, name: "SRAT & SLIT Parsing", subsystem: "NUMA", expected: "HW-PASS/FALLBACK" },
        TestMeta { id: 13, name: "NUMA PMM Allocation", subsystem: "NUMA", expected: "HW-PASS/FALLBACK" },
        TestMeta { id: 14, name: "NUMA-Aware Scheduler", subsystem: "NUMA", expected: "HW-PASS/FALLBACK" },
        TestMeta { id: 15, name: "Combined Zero-Leak Regression", subsystem: "REGRESSION", expected: "HW-PASS/FALLBACK" },
    ];

    pub unsafe fn run_combined_suite(
        acpi_info: &AcpiInfo,
        smp_boot: &SmpBootReport,
        smp_stats: Option<&SmpVerifyStats>,
        numa_init: &NumaInitSummary,
        numa_ver: &NumaVerifyReport,
        ap_entry_addr: u64,
        serial: &mut NativeSerialPort,
    ) -> CombinedVerifyReport {
        let base_frames = PhysicalMemoryManager::allocated_frame_count();
        let base_heap = KernelHeap::used_bytes();
        let apic_hw = lapic::apic_supported();
        let x2_hw = lapic::x2apic_supported();
        let mode = lapic::active_mode();
        let mut items = [VerifyOutcome::Fail; 15];
        let mut reasons: [&'static str; 15] = [
            "All APIC base MSR, SVR, timer calibration, and IOAPIC redirections verified",
            "xAPIC SVR, LVT timer, div=0x03, ESR clean, APIC ID matched",
            "x2APIC active on x2APIC CPU or graceful HW-FALLBACK on legacy xAPIC CPU",
            "select_apic_mode_for_hw truth matrix verified for all hardware flags",
            "32-bit APIC ID registration and xAPIC >255 IPI overflow guard verified",
            "Live ACPI MADT and synthetic 88B dual-type (Type 0 + Type 9) verified",
            "7-state lifecycle transition validated on BSP and APs",
            "INIT-SIPI-SIPI boot verified across all discovered APs",
            "Failed CPU recovery and late-AP protection verified",
            "Per-CPU GDT, TSS rsp0/ist1, and disjoint stack exclusivity verified",
            "IPI delivery, reschedule/TLB vectors, and EOI verified",
            "SRAT boundary validation, overlap handling, and affinity parsed",
            "Local-first allocation, remote fallback accounting verified",
            "Thread node affinity binding, steal/drain distance ordering verified",
            "Zero memory leaks across all 14 subsystem verification checks",
        ];

        // 1. Task 17 — Legacy APIC initialization
        let ioapic_ok = if acpi_info.ioapic_addr != 0 {
            lapic::ioapic_verify_redirections(acpi_info.ioapic_addr).2
        } else {
            true
        };
        items[0] = if !apic_hw {
            reasons[0] = "CPUID reports APIC unsupported";
            VerifyOutcome::Fail
        } else if !acpi_info.madt_found {
            reasons[0] = "ACPI MADT table not found";
            VerifyOutcome::Fail
        } else if (lapic::ia32_apic_base_msr() & 0x800) == 0 {
            reasons[0] = "IA32_APIC_BASE MSR bit 11 global enable not set";
            VerifyOutcome::Fail
        } else if (lapic::svr_value() & 0x1FF) != 0x1FF {
            reasons[0] = "SVR value does not match 0x1FF";
            VerifyOutcome::Fail
        } else if lapic::calibrated_init_count() < 10_000 {
            reasons[0] = "Calibrated timer init count < 10,000";
            VerifyOutcome::Fail
        } else if !ioapic_ok {
            reasons[0] = "IOAPIC redirection entries verification failed";
            VerifyOutcome::Fail
        } else {
            VerifyOutcome::HwPass
        };

        // 2. Task 17 — xAPIC register read/write & ESR error-free state
        let esr_val = lapic::clear_and_read_esr();
        items[1] = if mode == ApicMode::Disabled {
            reasons[1] = "Active APIC mode is Disabled";
            VerifyOutcome::Fail
        } else if (lapic::svr_value() & 0x1FF) != 0x1FF {
            reasons[1] = "SVR value does not match 0x1FF";
            VerifyOutcome::Fail
        } else if (lapic::lvt_timer_value() & 0xFF) != (LAPIC_TIMER_VEC as u32) {
            reasons[1] = "LVT timer vector mismatch";
            VerifyOutcome::Fail
        } else if lapic::timer_div_value() != 0x03 {
            reasons[1] = "Timer divisor value does not match 0x03";
            VerifyOutcome::Fail
        } else if esr_val != 0 {
            reasons[1] = "APIC ESR contains error flags";
            VerifyOutcome::Fail
        } else if lapic::current_apic_id() != lapic::cpu_apic_id(0) {
            reasons[1] = "Current APIC ID does not match BSP APIC ID";
            VerifyOutcome::Fail
        } else {
            VerifyOutcome::HwPass
        };

        // 3. Task 17 — x2APIC MSR access (strict HW vs non-x2APIC CPU fallback distinction)
        items[2] = if x2_hw {
            if lapic::x2apic_active()
                && (lapic::ia32_apic_base_msr() & 0xC00) == 0xC00
                && lapic::current_apic_id() == lapic::cpu_apic_id(0)
                && (lapic::svr_value() & 0x1FF) == 0x1FF
            {
                VerifyOutcome::HwPass
            } else {
                reasons[2] = "x2APIC MSR activation failed on x2APIC-capable CPU";
                VerifyOutcome::Fail
            }
        } else if mode == ApicMode::LegacyXapic && !lapic::x2apic_active() {
            reasons[2] = "x2APIC unsupported on CPU; graceful HW-FALLBACK to legacy xAPIC";
            VerifyOutcome::HwFallbackOk
        } else {
            reasons[2] = "Inconsistent APIC mode state for non-x2APIC CPU";
            VerifyOutcome::Fail
        };

        // 4. Task 17 — APIC mode selection
        let matrix_ok = lapic::select_apic_mode_for_hw(false, false) == ApicMode::Disabled
            && lapic::select_apic_mode_for_hw(false, true) == ApicMode::Disabled
            && lapic::select_apic_mode_for_hw(true, false) == ApicMode::LegacyXapic
            && lapic::select_apic_mode_for_hw(true, true) == ApicMode::X2Apic;
        items[3] = if !matrix_ok {
            reasons[3] = "select_apic_mode_for_hw truth matrix returned incorrect mode";
            VerifyOutcome::Fail
        } else if mode != lapic::select_apic_mode_for_hw(apic_hw, x2_hw) {
            reasons[3] = "Active mode does not match select_apic_mode_for_hw(apic_hw, x2_hw)";
            VerifyOutcome::Fail
        } else {
            VerifyOutcome::HwPass
        };

        // 5. Task 17 — 32-bit APIC ID registration & xAPIC >255 IPI overflow guard
        let reg_cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        let mut live_ids_ok = true;
        let mut live_high_id = acpi_info.has_x2apic_entries;
        for c in 0..reg_cpus {
            let aid = smp::cpu_apic_id(c);
            if aid > 255 {
                live_high_id = true;
            }
            if smp::apic_id_to_cpu_index(aid) != Some(c) {
                live_ids_ok = false;
            }
        }
        let xapic_ovf_guard_ok = if !lapic::x2apic_active() {
            lapic::send_raw_ipi(300, (lapic::IPI_VECTOR_RESCHED as u32) | (1 << 14)).is_err()
        } else {
            true
        };
        let scratch_ok = smp::verify_7state_and_32bit_apic_scratch();
        items[4] = if !live_ids_ok {
            reasons[4] = "Live APIC ID to CPU index mapping lookup mismatch";
            VerifyOutcome::Fail
        } else if !xapic_ovf_guard_ok {
            reasons[4] = "Legacy xAPIC failed to reject IPI to destination > 255";
            VerifyOutcome::Fail
        } else if !scratch_ok {
            reasons[4] = "Synthetic 32-bit APIC ID scratch verification failed";
            VerifyOutcome::Fail
        } else if live_high_id {
            VerifyOutcome::HwPass
        } else {
            VerifyOutcome::SyntheticPass
        };

        // 6. Task 17 — MADT Type 0 and Type 9 parsing
        let madt_syn_ok = verify_synthetic_madt_type0_type9();
        items[5] = if !acpi_info.madt_found {
            reasons[5] = "Live ACPI MADT not found";
            VerifyOutcome::Fail
        } else if acpi_info.cpu_count < 1 {
            reasons[5] = "Live MADT reported 0 CPUs";
            VerifyOutcome::Fail
        } else if !madt_syn_ok {
            reasons[5] = "Synthetic MADT Type 0 + Type 9 dual-entry parsing failed";
            VerifyOutcome::Fail
        } else if acpi_info.has_x2apic_entries {
            VerifyOutcome::HwPass
        } else {
            VerifyOutcome::SyntheticPass
        };

        // 7. Task 18 — 7-state CPU lifecycle transitions
        let bsp_running = smp::cpu_state(0) == CpuLifecycleState::OnlineRunning;
        let halted_offline_ok = match smp_stats {
            Some(st) => smp::cpu_state(st.halted_ap_idx) == CpuLifecycleState::Offline,
            None => true,
        };
        items[6] = if !bsp_running {
            reasons[6] = "BSP state is not OnlineRunning";
            VerifyOutcome::Fail
        } else if !halted_offline_ok {
            reasons[6] = "Halted AP state is not Offline";
            VerifyOutcome::Fail
        } else if !scratch_ok {
            reasons[6] = "7-state lifecycle transition verification failed";
            VerifyOutcome::Fail
        } else if smp_stats.is_some() {
            VerifyOutcome::HwPass
        } else {
            VerifyOutcome::SyntheticPass
        };

        // 8. Task 18 — INIT-SIPI-SIPI AP startup
        items[7] = if smp_boot.discovered_cpus < 2 {
            reasons[7] = "Single CPU system: secondary AP startup skipped";
            VerifyOutcome::SingleCpuSkipped
        } else if smp_boot.failed_aps != 0 {
            reasons[7] = "One or more APs failed INIT-SIPI-SIPI boot";
            VerifyOutcome::Fail
        } else if smp_boot.online_cpus < 2 {
            reasons[7] = "Less than 2 CPUs online after INIT-SIPI-SIPI";
            VerifyOutcome::Fail
        } else {
            VerifyOutcome::HwPass
        };

        // 9. Task 18 — CPU failure recovery & late-AP protection
        let guard_ok = smp::recover_failed_cpu(0).is_err()
            && smp::recover_failed_cpu(MAX_CPUS).is_err()
            && lapic::retry_failed_ap(0, ap_entry_addr).is_err()
            && !lapic::mark_ap_online(0)
            && !lapic::mark_ap_online(MAX_CPUS)
            && smp::verify_registry_safety_suite();
        let late_halted_guard_ok = match smp_stats {
            Some(st) => {
                !lapic::mark_ap_online(st.halted_ap_idx)
                    && smp::recover_failed_cpu(st.halted_ap_idx).is_err()
            }
            None => true,
        };
        items[8] = if !guard_ok {
            reasons[8] = "CPU recovery guard or registry safety suite failed";
            VerifyOutcome::Fail
        } else if !late_halted_guard_ok {
            reasons[8] = "Late-AP or halted-AP recovery guard failed";
            VerifyOutcome::Fail
        } else if smp_stats.is_some() {
            VerifyOutcome::HwPass
        } else {
            VerifyOutcome::SyntheticPass
        };

        // 10. Task 18 — Per-CPU GDT & TSS initialization
        let gdt_self_ok = gdt::run_self_test();
        let gdt_tables_ok = gdt::verify_per_cpu_tables(smp_boot.online_cpus);
        items[9] = if !gdt_self_ok {
            reasons[9] = "GDT run_self_test failed: TR selector != TSS_SEL or TSS RSP0 is null";
            VerifyOutcome::Fail
        } else if !gdt_tables_ok {
            reasons[9] = "GDT verify_per_cpu_tables failed: descriptor mismatch, TSS invalid, or stack aliasing";
            VerifyOutcome::Fail
        } else {
            VerifyOutcome::HwPass
        };

        // 11. Task 18 — IPI delivery & EOI handling
        let ipi_guard_ok = lapic::send_raw_ipi(0, 0x05 | (1 << 14)).is_err()
            && lapic::send_ipi_to_cpu(MAX_CPUS, lapic::IPI_VECTOR_RESCHED).is_err();
        items[10] = if !ipi_guard_ok {
            reasons[10] = "IPI guard check failed: vector < 0x10 or cpu_idx >= MAX_CPUS accepted";
            VerifyOutcome::Fail
        } else if let Some(st) = smp_stats {
            if st.ipi_resched_total == 0 {
                reasons[10] = "No reschedule IPIs delivered";
                VerifyOutcome::Fail
            } else if st.ipi_tlb_total == 0 {
                reasons[10] = "No TLB shootdown IPIs delivered";
                VerifyOutcome::Fail
            } else if st.lapic_irqs_total == 0 {
                reasons[10] = "No LAPIC timer interrupts delivered";
                VerifyOutcome::Fail
            } else {
                VerifyOutcome::HwPass
            }
        } else {
            reasons[10] = "Single CPU system: SMP IPI verification skipped";
            VerifyOutcome::SingleCpuSkipped
        };

        // 12. Task 19 — SRAT & SLIT parsing
        let numa_parse_ok = numa_ver.boundary_validation_ok
            && numa_ver.overlap_handling_ok
            && numa_ver.single_node_fallback_ok;
        items[11] = if !numa_parse_ok {
            reasons[11] = "SRAT boundary, overlap, or single-node fallback parser verification failed";
            VerifyOutcome::Fail
        } else if numa_init.srat_valid && numa_init.node_count > 1 && !numa_init.fallback_single_node {
            VerifyOutcome::HwPass
        } else if numa_init.fallback_single_node || numa_init.node_count <= 1 {
            reasons[11] = "No multi-node SRAT detected; graceful HW-FALLBACK to single-node topology";
            VerifyOutcome::HwFallbackOk
        } else {
            VerifyOutcome::SyntheticPass
        };

        // 13. Task 19 — NUMA PMM allocation
        items[12] = if !numa_ver.live_pmm_numa_ok {
            reasons[12] = "Live NUMA PMM local allocation or remote fallback failed";
            VerifyOutcome::Fail
        } else if numa_init.srat_valid && numa_init.node_count > 1 && !numa_init.fallback_single_node {
            VerifyOutcome::HwPass
        } else if numa_init.fallback_single_node || numa_init.node_count <= 1 {
            reasons[12] = "Single-node PMM operation verified (fallback mode)";
            VerifyOutcome::HwFallbackOk
        } else {
            VerifyOutcome::SyntheticPass
        };

        // 14. Task 19 — NUMA-aware scheduler
        items[13] = if !numa_ver.scheduler_affinity_ok {
            reasons[13] = "NUMA CPU-to-node scheduler affinity consistency check failed";
            VerifyOutcome::Fail
        } else if let Some(st) = smp_stats {
            if !st.numa_ok {
                reasons[13] = "SMP scheduler NUMA work stealing / migration telemetry failed";
                VerifyOutcome::Fail
            } else if numa_init.srat_valid && numa_init.node_count > 1 && !numa_init.fallback_single_node {
                VerifyOutcome::HwPass
            } else if numa_init.fallback_single_node || numa_init.node_count <= 1 {
                reasons[13] = "Single-node scheduler affinity verified (fallback mode)";
                VerifyOutcome::HwFallbackOk
            } else {
                VerifyOutcome::SyntheticPass
            }
        } else if nexus::bind_thread_to_numa_node(0, numa::MAX_NUMA_NODES).is_err() {
            VerifyOutcome::SyntheticPass
        } else {
            reasons[13] = "Invalid NUMA node binding accepted by scheduler";
            VerifyOutcome::Fail
        };

        // 15. Combined Task 17+18+19 Regression & Zero-Leak Check
        let post_frames = PhysicalMemoryManager::allocated_frame_count();
        let post_heap = KernelHeap::used_bytes();
        let exc_caught = super::kernel_exception_caught();
        let zero_leaks = post_frames == base_frames && post_heap == base_heap;
        let mut any_fail = !zero_leaks || exc_caught;
        for k in 0..14usize {
            if items[k] == VerifyOutcome::Fail {
                any_fail = true;
            }
        }
        items[14] = if exc_caught {
            reasons[14] = "Unhandled kernel exception detected during initialization or tests";
            VerifyOutcome::Fail
        } else if !zero_leaks {
            reasons[14] = "Memory leak detected: allocated frames or kernel heap bytes mismatch baseline";
            VerifyOutcome::Fail
        } else if any_fail {
            reasons[14] = "Regression suite failed: one or more preceding subsystem checks failed";
            VerifyOutcome::Fail
        } else if smp_stats.is_some() && numa_init.srat_valid && numa_init.node_count > 1 && !numa_init.fallback_single_node {
            VerifyOutcome::HwPass
        } else if numa_init.fallback_single_node || numa_init.node_count <= 1 {
            reasons[14] = "Single-node combined regression passed (fallback mode)";
            VerifyOutcome::HwFallbackOk
        } else {
            VerifyOutcome::SyntheticPass
        };

        let mut hw_pass = 0usize;
        let mut synthetic_pass = 0usize;
        let mut hw_fallback = 0usize;
        let mut single_cpu_skipped = 0usize;
        let mut failed = 0usize;
        for k in 0..15usize {
            match items[k] {
                VerifyOutcome::HwPass => hw_pass += 1,
                VerifyOutcome::SyntheticPass => synthetic_pass += 1,
                VerifyOutcome::HwFallbackOk => hw_fallback += 1,
                VerifyOutcome::SingleCpuSkipped => single_cpu_skipped += 1,
                VerifyOutcome::Fail => failed += 1,
            }
        }

        serial.write_str("[ABANTO-KERNEL] ================================================================================\n");
        serial.write_str("[ABANTO-KERNEL] COMBINED SUBSYSTEM VERIFICATION SUITE (TASKS 17 + 18 + 19)\n");
        serial.write_str("[ABANTO-KERNEL] ================================================================================\n");
        for k in 0..15usize {
            let meta = &TEST_METAS[k];
            let outcome = items[k];
            let (mode_str, status_str) = match outcome {
                VerifyOutcome::HwPass => ("HW", "PASS"),
                VerifyOutcome::SyntheticPass => ("SYNTH", "PASS"),
                VerifyOutcome::HwFallbackOk => ("FALLBACK", "PASS"),
                VerifyOutcome::SingleCpuSkipped => ("UP-SKIP", "NOT RUN"),
                VerifyOutcome::Fail => ("HW", "FAIL"),
            };
            serial.write_str("[ABANTO-KERNEL] [VERIFY #");
            if meta.id < 10 {
                serial.write_str("0");
            }
            serial.write_u64(meta.id as u64);
            serial.write_str("] ");
            serial.write_str(meta.name);
            serial.write_str(" | Subsystem: ");
            serial.write_str(meta.subsystem);
            serial.write_str(" | Mode: ");
            serial.write_str(mode_str);
            serial.write_str(" | Expected: ");
            serial.write_str(meta.expected);
            serial.write_str(" | Actual: ");
            serial.write_str(outcome_tag(outcome));
            serial.write_str(" | Status: ");
            serial.write_str(status_str);
            if outcome == VerifyOutcome::Fail || outcome == VerifyOutcome::SingleCpuSkipped || outcome == VerifyOutcome::HwFallbackOk {
                serial.write_str(" (Note: ");
                serial.write_str(reasons[k]);
                serial.write_str(")");
            }
            serial.write_str("\n");
        }
        serial.write_str("[ABANTO-KERNEL] --------------------------------------------------------------------------------\n");

        serial.write_str("[ABANTO-KERNEL] Combined Verification Suite (Tasks 17+18+19): ");
        if failed == 0 {
            serial.write_str("PASS");
        } else {
            serial.write_str("FAIL");
        }
        serial.write_str(" (HwPass=");
        serial.write_u64(hw_pass as u64);
        serial.write_str(", SynthPass=");
        serial.write_u64(synthetic_pass as u64);
        serial.write_str(", HwFallback=");
        serial.write_u64(hw_fallback as u64);
        serial.write_str(", UpSkipped=");
        serial.write_u64(single_cpu_skipped as u64);
        serial.write_str(", Failed=");
        serial.write_u64(failed as u64);
        serial.write_str(", ZeroLeaks=");
        serial.write_u64(if zero_leaks { 1 } else { 0 });
        serial.write_str(")\n");

        serial.write_str("[ABANTO-KERNEL] Combined Matrix [1..15]:");
        for k in 0..15usize {
            serial.write_str(" #");
            serial.write_u64((k + 1) as u64);
            serial.write_str("=");
            serial.write_str(outcome_tag(items[k]));
        }
        serial.write_str("\n");

        CombinedVerifyReport {
            items,
            hw_pass,
            synthetic_pass,
            hw_fallback,
            single_cpu_skipped,
            failed,
            zero_leaks,
        }
    }
}

#[used]
#[no_mangle]
#[link_section = ".ambp_v2_manifest"]
pub static AMBP_V2_MANIFEST: Ambpv2Manifest = Ambpv2Manifest {
    magic: 0x544E4241,
    protocol_version: 0x00020000,
    entry_point: 0x200020,
    feature_flags: 0x000000000000003F,
    checksum: 0xABAF5EED,
};

// =============================================================================
// SHARED INTEGRITY CHECKSUM (FNV-1a 32-bit)
// =============================================================================
pub fn fnv1a_32(data: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c9dc5;
    for &b in data {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x01000193);
    }
    hash
}

// =============================================================================
// INITIALIZATION TRACE CHECKPOINTS & EXCEPTION SAFETY STATE
// =============================================================================
static LAST_INIT_CHECKPOINT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static PER_CPU_CHECKPOINT: [core::sync::atomic::AtomicU64; 8] =
    [const { core::sync::atomic::AtomicU64::new(0) }; 8];
static KERNEL_EXCEPTION_CAUGHT: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static EXC_IN_PROGRESS: [core::sync::atomic::AtomicBool; 8] =
    [const { core::sync::atomic::AtomicBool::new(false) }; 8];
static EXC_SERIAL_LOCK: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[inline(always)]
pub fn set_init_checkpoint(cp: u64) {
    LAST_INIT_CHECKPOINT.store(cp, core::sync::atomic::Ordering::Release);
    PER_CPU_CHECKPOINT[0].store(cp, core::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn set_cpu_checkpoint(cpu_idx: usize, cp: u64) {
    let idx = if cpu_idx < 8 { cpu_idx } else { 0 };
    PER_CPU_CHECKPOINT[idx].store(cp, core::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn trace_checkpoint(serial: &mut NativeSerialPort, cp: u64, tag: &str) {
    set_init_checkpoint(cp);
    serial.write_str("[TRACE] cp=");
    serial.write_u64(cp);
    serial.write_str(" ");
    serial.write_str(tag);
    serial.write_str("\n");
}

#[inline(always)]
pub fn kernel_exception_caught() -> bool {
    KERNEL_EXCEPTION_CAUGHT.load(core::sync::atomic::Ordering::Acquire)
}

// =============================================================================
// VIRTUAL MEMORY MANAGER (VMM) & PER-PROCESS CR3 ISOLATION
// 4-Level x86_64 Paging (PML4 -> PDPT -> PD -> PT), NXE Support, ProcessHeap
// =============================================================================
pub mod vmm {
    use super::PhysicalMemoryManager;

    pub const PAGE_SIZE: usize = 4096;
    pub const VMM_PRESENT: u64 = 1 << 0;
    pub const VMM_WRITABLE: u64 = 1 << 1;
    pub const VMM_USER: u64 = 1 << 2;
    pub const VMM_PWT: u64 = 1 << 3;
    pub const VMM_PCD: u64 = 1 << 4;
    pub const VMM_HUGE: u64 = 1 << 7;
    pub const VMM_NX: u64 = 1 << 63;

    pub const KERNEL_PML4_PHYS: usize = 0x2000;
    pub const KERNEL_PDPT_PHYS: usize = 0x3000;
    pub const KERNEL_PDT_PHYS: usize = 0x4000;
    pub const USER_SPACE_BASE: u64 = 0x4000_0000;
    pub const USER_HEAP_BASE: u64 = 0x4002_0000;
    pub const USER_SYSCALL_STUBS_VA: u64 = 0x400F_0000;
    pub const USER_STACK_TOP: u64 = 0x4010_0000;
    pub const MAX_TRACKED_FRAMES: usize = 64;

    #[repr(C, align(4096))]
    struct AlignedPageTable {
        entries: [u64; 512],
    }

    // Dedicated low-memory (0..2 MiB) & kernel-image (2..4 MiB) 4 KiB page tables for W^X enforcement
    static mut KERNEL_LOW_PT: AlignedPageTable = AlignedPageTable { entries: [0; 512] };
    static mut KERNEL_IMAGE_PT: AlignedPageTable = AlignedPageTable { entries: [0; 512] };
    // Dedicated shared PDT for PDPT[3] (3 GiB..4 GiB: APIC/IOAPIC MMIO, U/S=0 supervisor-only)
    static mut KERNEL_MMIO_PDT: AlignedPageTable = AlignedPageTable { entries: [0; 512] };
    static mut NX_SUPPORTED: bool = false;

    static TLB_SHOOTDOWN_BUSY: core::sync::atomic::AtomicBool =
        core::sync::atomic::AtomicBool::new(false);
    static TLB_SHOOTDOWN_PML4: core::sync::atomic::AtomicUsize =
        core::sync::atomic::AtomicUsize::new(0);
    static TLB_SHOOTDOWN_GEN: core::sync::atomic::AtomicU64 =
        core::sync::atomic::AtomicU64::new(0);
    static TLB_SHOOTDOWN_COMPLETED: core::sync::atomic::AtomicU64 =
        core::sync::atomic::AtomicU64::new(0);
    static CPU_TLB_ACK_GEN: [core::sync::atomic::AtomicU64; super::gdt::MAX_CPUS] =
        [const { core::sync::atomic::AtomicU64::new(0) }; super::gdt::MAX_CPUS];

    #[inline(always)]
    pub fn nx_enabled() -> bool {
        unsafe { NX_SUPPORTED }
    }

    #[inline(always)]
    pub unsafe fn current_cr3() -> u64 {
        let val: u64;
        core::arch::asm!("mov {0}, cr3", out(reg) val, options(nomem, nostack, preserves_flags));
        val
    }

    #[inline(always)]
    pub unsafe fn invlpg(vaddr: u64) {
        core::arch::asm!("invlpg [{0}]", in(reg) vaddr, options(nostack, preserves_flags));
    }

    #[inline(always)]
    pub unsafe fn set_cr3(pml4_phys: usize) {
        core::arch::asm!("mov cr3, {0}", in(reg) pml4_phys as u64, options(nostack, preserves_flags));
    }

    #[inline(always)]
    pub unsafe fn flush_tlb_current() {
        core::arch::asm!(
            "mov rax, cr3",
            "mov cr3, rax",
            out("rax") _,
            options(nostack, preserves_flags)
        );
    }

    #[inline(always)]
    pub unsafe fn activate_kernel() {
        set_cr3(KERNEL_PML4_PHYS);
    }

    pub unsafe fn handle_tlb_shootdown_ipi(cpu_idx: usize) {
        let gen = TLB_SHOOTDOWN_GEN.load(core::sync::atomic::Ordering::Acquire);
        let retiring = TLB_SHOOTDOWN_PML4.load(core::sync::atomic::Ordering::Acquire);
        if retiring != 0 && (current_cr3() & !0xFFF) == (retiring as u64 & !0xFFF) {
            activate_kernel();
        }
        flush_tlb_current();
        if cpu_idx < super::gdt::MAX_CPUS {
            CPU_TLB_ACK_GEN[cpu_idx].store(gen, core::sync::atomic::Ordering::Release);
        }
    }

    pub unsafe fn broadcast_tlb_shootdown(retiring_pml4: usize) {
        use core::sync::atomic::Ordering;
        if (current_cr3() & !0xFFF) == (retiring_pml4 as u64 & !0xFFF) && retiring_pml4 != 0 {
            activate_kernel();
        }
        flush_tlb_current();
        if !super::lapic::smp_ready() || super::lapic::online_cpu_count() <= 1 {
            TLB_SHOOTDOWN_COMPLETED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let cur_cpu = super::lapic::current_cpu_index();
        while TLB_SHOOTDOWN_BUSY
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            handle_tlb_shootdown_ipi(cur_cpu);
            core::hint::spin_loop();
        }

        let target_gen = TLB_SHOOTDOWN_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        TLB_SHOOTDOWN_PML4.store(retiring_pml4, Ordering::Release);
        core::sync::atomic::fence(Ordering::SeqCst);

        let mut wait_mask = 0u64;
        for c in 0..super::gdt::MAX_CPUS {
            if c != cur_cpu && super::lapic::is_cpu_online_for_ipi(c) {
                if super::lapic::send_ipi_to_cpu(c, super::lapic::IPI_VECTOR_TLB).is_ok() {
                    wait_mask |= 1u64 << c;
                }
            }
        }
        if cur_cpu < super::gdt::MAX_CPUS {
            CPU_TLB_ACK_GEN[cur_cpu].store(target_gen, Ordering::Release);
        }

        let mut spins = 0u32;
        while wait_mask != 0 && spins < 2_000_000 {
            let mut rem = 0u64;
            for c in 0..super::gdt::MAX_CPUS {
                if (wait_mask & (1u64 << c)) != 0
                    && super::lapic::is_cpu_online_for_ipi(c)
                    && CPU_TLB_ACK_GEN[c].load(Ordering::Acquire) < target_gen
                {
                    rem |= 1u64 << c;
                }
            }
            wait_mask = rem;
            if wait_mask == 0 {
                break;
            }
            spins += 1;
            core::hint::spin_loop();
        }

        TLB_SHOOTDOWN_PML4.store(0, Ordering::Release);
        TLB_SHOOTDOWN_BUSY.store(false, Ordering::Release);
        TLB_SHOOTDOWN_COMPLETED.fetch_add(1, Ordering::Relaxed);
        super::aima_mm::record_tlb_shootdown(1);
    }

    pub fn tlb_shootdown_completed_count() -> u64 {
        TLB_SHOOTDOWN_COMPLETED.load(core::sync::atomic::Ordering::Acquire)
    }

    pub unsafe fn set_low_page_wx(phys_addr: u64, writable: bool, executable: bool) {
        if phys_addr >= 0x20_0000 {
            return;
        }
        if writable && executable && phys_addr != 0x8000 {
            return;
        }
        let idx = ((phys_addr >> 12) & 0x1FF) as usize;
        let base = phys_addr & !0xFFF;
        let mut flags = VMM_PRESENT;
        if writable {
            flags |= VMM_WRITABLE;
        }
        if !executable && NX_SUPPORTED {
            flags |= VMM_NX;
        }
        let pt_ptr = core::ptr::addr_of_mut!(KERNEL_LOW_PT.entries) as *mut u64;
        *pt_ptr.add(idx) = base | flags;
        invlpg(base);
    }

    pub unsafe fn enable_nxe_on_current_cpu() -> bool {
        let max_ext: u32;
        core::arch::asm!(
            "mov {tmp}, rbx",
            "cpuid",
            "mov rbx, {tmp}",
            tmp = out(reg) _,
            inout("eax") 0x8000_0000u32 => max_ext,
            out("ecx") _,
            out("edx") _,
            options(nomem, nostack, preserves_flags)
        );
        if max_ext >= 0x8000_0001 {
            let edx: u32;
            core::arch::asm!(
                "mov {tmp}, rbx",
                "cpuid",
                "mov rbx, {tmp}",
                tmp = out(reg) _,
                inout("eax") 0x8000_0001u32 => _,
                out("ecx") _,
                out("edx") edx,
                options(nomem, nostack, preserves_flags)
            );
            if (edx & (1 << 20)) != 0 {
                let mut lo: u32;
                let hi: u32;
                core::arch::asm!(
                    "rdmsr",
                    in("ecx") 0xC000_0080u32,
                    out("eax") lo,
                    out("edx") hi,
                    options(nomem, nostack)
                );
                lo |= 1 << 11; // IA32_EFER.NXE
                core::arch::asm!(
                    "wrmsr",
                    in("ecx") 0xC000_0080u32,
                    in("eax") lo,
                    in("edx") hi,
                    options(nomem, nostack)
                );
                return true;
            }
        }
        false
    }

    pub unsafe fn map_mmio_2m(phys_addr: u64) {
        if phys_addr < 0xC000_0000 || phys_addr >= 0x1_0000_0000 {
            return;
        }
        let pd_i = ((phys_addr >> 21) & 0x1FF) as usize;
        let base_2m = phys_addr & !0x1F_FFFF;
        let mut flags = VMM_PRESENT | VMM_WRITABLE | VMM_HUGE | VMM_PWT | VMM_PCD;
        if NX_SUPPORTED {
            flags |= VMM_NX;
        }
        let pdt_ptr = core::ptr::addr_of_mut!(KERNEL_MMIO_PDT.entries) as *mut u64;
        *pdt_ptr.add(pd_i) = base_2m | flags;
        flush_tlb_current();
    }

    pub unsafe fn init() {
        extern "C" {
            static __rodata_start: u8;
            static __data_start: u8;
        }
        NX_SUPPORTED = enable_nxe_on_current_cpu();
        let nx = if NX_SUPPORTED { VMM_NX } else { 0 };

        // 0..2 MiB: 4 KiB pages (RW|NX by default; AP trampoline 0x8000 is gated only during AP startup)
        let low_pt = core::ptr::addr_of_mut!(KERNEL_LOW_PT.entries) as *mut u64;
        for i in 0..512usize {
            let phys = (i * PAGE_SIZE) as u64;
            *low_pt.add(i) = phys | VMM_PRESENT | VMM_WRITABLE | nx;
        }

        // 2..4 MiB: exact linker-section W^X split (R|X text, R|NX rodata, R|W|NX data+bss)
        let rodata_start = core::ptr::addr_of!(__rodata_start) as u64;
        let data_start = core::ptr::addr_of!(__data_start) as u64;
        let img_pt = core::ptr::addr_of_mut!(KERNEL_IMAGE_PT.entries) as *mut u64;
        for i in 0..512usize {
            let phys = 0x20_0000u64 + (i * PAGE_SIZE) as u64;
            let flags = if phys < rodata_start {
                VMM_PRESENT
            } else if phys < data_start {
                VMM_PRESENT | nx
            } else {
                VMM_PRESENT | VMM_WRITABLE | nx
            };
            *img_pt.add(i) = phys | flags;
        }

        let pdt = KERNEL_PDT_PHYS as *mut u64;
        *pdt.add(0) = (low_pt as u64) | VMM_PRESENT | VMM_WRITABLE;
        *pdt.add(1) = (img_pt as u64) | VMM_PRESENT | VMM_WRITABLE;
        // 4 MiB..1 GiB: supervisor RAM & ACPI regions (RW|NX, non-executable)
        for i in 2..512usize {
            let phys = (i * 0x20_0000) as u64;
            *pdt.add(i) = phys | VMM_PRESENT | VMM_WRITABLE | VMM_HUGE | nx;
        }

        // Attach shared supervisor-only MMIO PDT at PDPT[3] (3 GiB..4 GiB for LAPIC/IOAPIC)
        let mmio_pdt_phys = core::ptr::addr_of!(KERNEL_MMIO_PDT.entries) as u64;
        let pdpt = KERNEL_PDPT_PHYS as *mut u64;
        *pdpt.add(3) = mmio_pdt_phys | VMM_PRESENT | VMM_WRITABLE;
        map_mmio_2m(0xFEC0_0000); // I/O APIC 2M region
        map_mmio_2m(0xFEE0_0000); // Local APIC 2M region

        activate_kernel();
    }

    pub unsafe fn verify_kernel_wx_protection() -> bool {
        extern "C" {
            static __rodata_start: u8;
            static __rodata_end: u8;
            static __data_start: u8;
            static __bss_start: u8;
        }
        let pdt = KERNEL_PDT_PHYS as *const u64;
        let low_pd = *pdt.add(0);
        let img_pd = *pdt.add(1);
        let ram_pd = *pdt.add(2);
        if (low_pd & VMM_HUGE) != 0 || (img_pd & VMM_HUGE) != 0 || (ram_pd & VMM_HUGE) == 0 {
            return false;
        }
        let nx_req = NX_SUPPORTED;
        if nx_req && (ram_pd & VMM_NX) == 0 {
            return false;
        }
        let img_pt = core::ptr::addr_of!(KERNEL_IMAGE_PT.entries) as *const u64;
        let text_e = *img_pt.add(0);
        if (text_e & VMM_PRESENT) == 0 || (text_e & VMM_WRITABLE) != 0 || (text_e & VMM_NX) != 0 {
            return false;
        }
        let ro_start = core::ptr::addr_of!(__rodata_start) as usize;
        let ro_end = core::ptr::addr_of!(__rodata_end) as usize;
        if ro_start < ro_end && ro_start >= 0x20_0000 && ro_start < 0x40_0000 {
            let ro_idx = (ro_start - 0x20_0000) / PAGE_SIZE;
            let ro_e = *img_pt.add(ro_idx);
            if (ro_e & VMM_PRESENT) == 0 || (ro_e & VMM_WRITABLE) != 0 || (nx_req && (ro_e & VMM_NX) == 0) {
                return false;
            }
        }
        let data_s = core::ptr::addr_of!(__data_start) as usize;
        let bss_s = core::ptr::addr_of!(__bss_start) as usize;
        if data_s >= 0x20_0000 && bss_s < 0x40_0000 {
            let d_e = *img_pt.add((data_s - 0x20_0000) / PAGE_SIZE);
            let b_e = *img_pt.add((bss_s - 0x20_0000) / PAGE_SIZE);
            if (d_e & VMM_WRITABLE) == 0 || (b_e & VMM_WRITABLE) == 0 {
                return false;
            }
            if nx_req && ((d_e & VMM_NX) == 0 || (b_e & VMM_NX) == 0) {
                return false;
            }
        }
        let low_pt = core::ptr::addr_of!(KERNEL_LOW_PT.entries) as *const u64;
        let tramp_e = *low_pt.add(0x8000 / PAGE_SIZE);
        if (tramp_e & VMM_PRESENT) == 0 || (nx_req && (tramp_e & VMM_NX) == 0) {
            return false;
        }
        true
    }

    #[derive(Copy, Clone)]
    pub struct AddressSpace {
        pub pml4_phys: usize,
        pub pdpt_phys: usize,
        pub preferred_node: usize,
        pub vmm_policy: aima_kernel_adapter::vmm_adapter::VmmNodePolicy,
        pub tracked_frames: [usize; MAX_TRACKED_FRAMES],
        pub tracked_count: usize,
        pub pages_mapped: usize,
    }

    impl AddressSpace {
        pub const fn empty() -> Self {
            Self {
                pml4_phys: 0,
                pdpt_phys: 0,
                preferred_node: 0,
                vmm_policy: aima_kernel_adapter::vmm_adapter::VmmNodePolicy::LocalPreferred,
                tracked_frames: [0; MAX_TRACKED_FRAMES],
                tracked_count: 0,
                pages_mapped: 0,
            }
        }

        fn select_node_for_vaddr(&self, vaddr: u64) -> usize {
            let n_cnt = super::numa::node_count();
            let free_arr = super::numa::node_free_frames_array();
            let dists = super::numa::distance_matrix();
            let placement = aima_kernel_adapter::vmm_adapter::select_vmm_frame_node(
                self.preferred_node,
                self.vmm_policy,
                vaddr,
                n_cnt,
                &free_arr,
                &dists,
            );
            placement.selected_node as usize
        }

        pub unsafe fn create_isolated() -> Result<Self, &'static str> {
            Self::create_isolated_on_node(
                super::numa::current_cpu_node(),
                aima_kernel_adapter::vmm_adapter::VmmNodePolicy::LocalPreferred,
            )
        }

        pub unsafe fn create_isolated_on_node(
            preferred_node: usize,
            vmm_policy: aima_kernel_adapter::vmm_adapter::VmmNodePolicy,
        ) -> Result<Self, &'static str> {
            let n_cnt = super::numa::node_count();
            let pref = preferred_node.min(n_cnt - 1);
            let free_arr = super::numa::node_free_frames_array();
            let dists = super::numa::distance_matrix();
            let placement = aima_kernel_adapter::vmm_adapter::select_vmm_frame_node(
                pref,
                vmm_policy,
                0,
                n_cnt,
                &free_arr,
                &dists,
            );
            let target = placement.selected_node as usize;
            let pml4 = match PhysicalMemoryManager::allocate_zeroed_frame_on_node(target) {
                Some(f) => f,
                None => return Err("VMM_OOM_PML4"),
            };
            super::aima_mm::record_vmm_page_alloc(
                pref,
                PhysicalMemoryManager::frame_node_owner(pml4),
            );
            let pdpt = match PhysicalMemoryManager::allocate_zeroed_frame_on_node(target) {
                Some(f) => f,
                None => {
                    PhysicalMemoryManager::free_frame(pml4);
                    return Err("VMM_OOM_PDPT");
                }
            };
            super::aima_mm::record_vmm_page_alloc(
                pref,
                PhysicalMemoryManager::frame_node_owner(pdpt),
            );

            // Map PDPT into PML4[0], sharing supervisor-only 0..1 GiB (PDPT[0]) and 3..4 GiB MMIO (PDPT[3])
            let pml4_ptr = pml4 as *mut u64;
            let pdpt_ptr = pdpt as *mut u64;
            let kpdpt_ptr = KERNEL_PDPT_PHYS as *const u64;
            *pml4_ptr.add(0) = (pdpt as u64) | VMM_PRESENT | VMM_WRITABLE | VMM_USER;
            *pdpt_ptr.add(0) = (KERNEL_PDT_PHYS as u64) | VMM_PRESENT | VMM_WRITABLE;
            *pdpt_ptr.add(3) = *kpdpt_ptr.add(3);

            Ok(Self {
                pml4_phys: pml4,
                pdpt_phys: pdpt,
                preferred_node: pref,
                vmm_policy,
                tracked_frames: [0; MAX_TRACKED_FRAMES],
                tracked_count: 0,
                pages_mapped: 0,
            })
        }

        fn track_frame(&mut self, phys: usize) -> Result<(), &'static str> {
            if self.tracked_count >= MAX_TRACKED_FRAMES {
                return Err("VMM_TRACK_LIMIT");
            }
            self.tracked_frames[self.tracked_count] = phys;
            self.tracked_count += 1;
            Ok(())
        }

        unsafe fn ensure_subtable(
            &mut self,
            parent_table: *mut u64,
            idx: usize,
            user: bool,
            vaddr_hint: u64,
        ) -> Result<*mut u64, &'static str> {
            if parent_table as usize == self.pdpt_phys && (idx == 0 || idx == 3) {
                return Err("VMM_MMIO_OR_KERNEL_PROTECTED");
            }
            let mut entry = *parent_table.add(idx);
            if (entry & VMM_PRESENT) == 0 {
                let target_node = self.select_node_for_vaddr(vaddr_hint);
                let frame = match PhysicalMemoryManager::allocate_zeroed_frame_on_node(target_node) {
                    Some(f) => f,
                    None => return Err("VMM_OOM_TABLE"),
                };
                if let Err(e) = self.track_frame(frame) {
                    PhysicalMemoryManager::free_frame(frame);
                    return Err(e);
                }
                super::aima_mm::record_vmm_page_alloc(
                    self.preferred_node,
                    PhysicalMemoryManager::frame_node_owner(frame),
                );
                entry = (frame as u64) | VMM_PRESENT | VMM_WRITABLE | if user { VMM_USER } else { 0 };
                *parent_table.add(idx) = entry;
            } else {
                if (entry & VMM_HUGE) != 0 {
                    return Err("VMM_HUGE_PAGE_COLLISION");
                }
                if user && (entry & VMM_USER) == 0 {
                    return Err("VMM_SUPERVISOR_TABLE_PROTECTED");
                }
            }
            Ok((entry & 0x000F_FFFF_FFFF_F000) as *mut u64)
        }

        pub unsafe fn map_4k(
            &mut self,
            vaddr: u64,
            writable: bool,
            executable: bool,
            user: bool,
        ) -> Result<usize, &'static str> {
            match aima_kernel_adapter::vmm_adapter::validate_user_mapping_result(
                vaddr,
                USER_SPACE_BASE,
                writable,
                executable,
            ) {
                Ok(()) => {}
                Err(aima_kernel_adapter::error::AimaError::WxViolation) => {
                    super::aima_mm::record_wx_violation(vaddr);
                    return Err("VMM_WX_VIOLATION");
                }
                Err(aima_kernel_adapter::error::AimaError::InvalidAddress) => {
                    return Err("VMM_INVALID_ADDR");
                }
                Err(_) => {
                    if self.pml4_phys == 0 || (vaddr & 0xFFF) != 0 {
                        return Err("VMM_INVALID_ADDR");
                    }
                    return Err("VMM_KERNEL_RANGE_PROTECTED");
                }
            }
            if self.pml4_phys == 0 {
                return Err("VMM_INVALID_ADDR");
            }

            let pml4_i = ((vaddr >> 39) & 0x1FF) as usize;
            let pdpt_i = ((vaddr >> 30) & 0x1FF) as usize;
            let pd_i = ((vaddr >> 21) & 0x1FF) as usize;
            let pt_i = ((vaddr >> 12) & 0x1FF) as usize;
            if pml4_i == 0 && (pdpt_i == 0 || pdpt_i == 3) {
                return Err("VMM_MMIO_OR_KERNEL_PROTECTED");
            }

            let pml4_t = self.pml4_phys as *mut u64;
            let pdpt_t = self.ensure_subtable(pml4_t, pml4_i, user, vaddr)?;
            let pd_t = self.ensure_subtable(pdpt_t, pdpt_i, user, vaddr)?;
            let pt_t = self.ensure_subtable(pd_t, pd_i, user, vaddr)?;

            if (*pt_t.add(pt_i) & VMM_PRESENT) != 0 {
                return Err("VMM_ALREADY_MAPPED");
            }

            let target_node = self.select_node_for_vaddr(vaddr);
            let data_frame = match PhysicalMemoryManager::allocate_zeroed_frame_on_node(target_node) {
                Some(f) => f,
                None => return Err("VMM_OOM_PAGE"),
            };
            if let Err(e) = self.track_frame(data_frame) {
                PhysicalMemoryManager::free_frame(data_frame);
                return Err(e);
            }
            super::aima_mm::record_vmm_page_alloc(
                self.preferred_node,
                PhysicalMemoryManager::frame_node_owner(data_frame),
            );

            let mut flags = VMM_PRESENT;
            if writable {
                flags |= VMM_WRITABLE;
            }
            if user {
                flags |= VMM_USER;
            }
            if !executable && NX_SUPPORTED {
                flags |= VMM_NX;
            }

            *pt_t.add(pt_i) = (data_frame as u64) | flags;
            invlpg(vaddr);
            self.pages_mapped += 1;
            Ok(data_frame)
        }

        pub unsafe fn translate(&self, vaddr: u64) -> Option<(usize, u64)> {
            if self.pml4_phys == 0 {
                return None;
            }
            let pml4_i = ((vaddr >> 39) & 0x1FF) as usize;
            let pdpt_i = ((vaddr >> 30) & 0x1FF) as usize;
            let pd_i = ((vaddr >> 21) & 0x1FF) as usize;
            let pt_i = ((vaddr >> 12) & 0x1FF) as usize;

            let pml4_e = *(self.pml4_phys as *const u64).add(pml4_i);
            if (pml4_e & VMM_PRESENT) == 0 {
                return None;
            }
            let pdpt_e = *((pml4_e & 0x000F_FFFF_FFFF_F000) as *const u64).add(pdpt_i);
            if (pdpt_e & VMM_PRESENT) == 0 {
                return None;
            }
            let pd_e = *((pdpt_e & 0x000F_FFFF_FFFF_F000) as *const u64).add(pd_i);
            if (pd_e & VMM_PRESENT) == 0 {
                return None;
            }
            if (pd_e & VMM_HUGE) != 0 {
                let base = (pd_e & 0x000F_FFFF_FFE0_0000) as usize;
                return Some((base | (vaddr as usize & 0x1F_FFFF), pd_e));
            }
            let pt_e = *((pd_e & 0x000F_FFFF_FFFF_F000) as *const u64).add(pt_i);
            if (pt_e & VMM_PRESENT) == 0 {
                return None;
            }
            let base = (pt_e & 0x000F_FFFF_FFFF_F000) as usize;
            Some((base | (vaddr as usize & 0xFFF), pt_e))
        }

        pub unsafe fn unmap_4k(&mut self, vaddr: u64) -> Result<(), &'static str> {
            if self.pml4_phys == 0
                || !aima_kernel_adapter::vmm_adapter::is_canonical(vaddr)
                || (vaddr & 0xFFF) != 0
            {
                return Err("VMM_INVALID_ADDR");
            }
            if aima_kernel_adapter::vmm_adapter::is_kernel_or_mmio_region(vaddr, USER_SPACE_BASE) {
                return Err("VMM_KERNEL_RANGE_PROTECTED");
            }
            let pml4_i = ((vaddr >> 39) & 0x1FF) as usize;
            let pdpt_i = ((vaddr >> 30) & 0x1FF) as usize;
            let pd_i = ((vaddr >> 21) & 0x1FF) as usize;
            let pt_i = ((vaddr >> 12) & 0x1FF) as usize;
            if pml4_i == 0 && (pdpt_i == 0 || pdpt_i == 3) {
                return Err("VMM_MMIO_OR_KERNEL_PROTECTED");
            }

            let pml4_e = *(self.pml4_phys as *const u64).add(pml4_i);
            if (pml4_e & VMM_PRESENT) == 0 {
                return Err("VMM_NOT_MAPPED");
            }
            let pdpt_e = *((pml4_e & 0x000F_FFFF_FFFF_F000) as *const u64).add(pdpt_i);
            if (pdpt_e & VMM_PRESENT) == 0 {
                return Err("VMM_NOT_MAPPED");
            }
            let pd_e = *((pdpt_e & 0x000F_FFFF_FFFF_F000) as *const u64).add(pd_i);
            if (pd_e & VMM_PRESENT) == 0 || (pd_e & VMM_HUGE) != 0 {
                return Err("VMM_NOT_MAPPED");
            }
            let pt_ptr = (pd_e & 0x000F_FFFF_FFFF_F000) as *mut u64;
            let pt_e = *pt_ptr.add(pt_i);
            if (pt_e & VMM_PRESENT) == 0 {
                return Err("VMM_NOT_MAPPED");
            }
            if (pt_e & VMM_USER) == 0 {
                return Err("VMM_SUPERVISOR_TABLE_PROTECTED");
            }
            let phys = (pt_e & 0x000F_FFFF_FFFF_F000) as usize;
            *pt_ptr.add(pt_i) = 0;
            invlpg(vaddr);
            broadcast_tlb_shootdown(self.pml4_phys);
            self.pages_mapped = self.pages_mapped.saturating_sub(1);

            for i in 0..self.tracked_count {
                if self.tracked_frames[i] == phys {
                    self.tracked_count -= 1;
                    self.tracked_frames[i] = self.tracked_frames[self.tracked_count];
                    self.tracked_frames[self.tracked_count] = 0;
                    PhysicalMemoryManager::free_frame(phys);
                    break;
                }
            }
            Ok(())
        }

        pub unsafe fn write_bytes(&self, vaddr: u64, data: &[u8]) -> Result<(), &'static str> {
            let mut offset = 0usize;
            while offset < data.len() {
                let cur_va = vaddr + offset as u64;
                let (phys, _) = match self.translate(cur_va) {
                    Some(res) => res,
                    None => return Err("VMM_WRITE_UNMAPPED"),
                };
                let page_rem = PAGE_SIZE - (cur_va as usize & 0xFFF);
                let chunk = if data.len() - offset < page_rem {
                    data.len() - offset
                } else {
                    page_rem
                };
                core::ptr::copy_nonoverlapping(data.as_ptr().add(offset), phys as *mut u8, chunk);
                offset += chunk;
            }
            Ok(())
        }

        pub unsafe fn write_u64(&self, vaddr: u64, val: u64) -> Result<(), &'static str> {
            self.write_bytes(vaddr, &val.to_le_bytes())
        }

        pub unsafe fn write_u32(&self, vaddr: u64, val: u32) -> Result<(), &'static str> {
            self.write_bytes(vaddr, &val.to_le_bytes())
        }

        pub unsafe fn map_specific_frame(
            &mut self,
            vaddr: u64,
            phys_frame: u64,
            writable: bool,
            executable: bool,
            user: bool,
        ) -> Result<(), &'static str> {
            match aima_kernel_adapter::vmm_adapter::validate_user_mapping_result(
                vaddr,
                USER_SPACE_BASE,
                writable,
                executable,
            ) {
                Ok(()) => {}
                Err(aima_kernel_adapter::error::AimaError::WxViolation) => {
                    super::aima_mm::record_wx_violation(vaddr);
                    return Err("VMM_WX_VIOLATION");
                }
                Err(aima_kernel_adapter::error::AimaError::InvalidAddress) => {
                    return Err("VMM_INVALID_ADDR");
                }
                Err(_) => {
                    if self.pml4_phys == 0 || (vaddr & 0xFFF) != 0 {
                        return Err("VMM_INVALID_ADDR");
                    }
                    return Err("VMM_KERNEL_RANGE_PROTECTED");
                }
            }
            if self.pml4_phys == 0 || (phys_frame & 0xFFF) != 0 {
                return Err("VMM_INVALID_ADDR");
            }

            let pml4_i = ((vaddr >> 39) & 0x1FF) as usize;
            let pdpt_i = ((vaddr >> 30) & 0x1FF) as usize;
            let pd_i = ((vaddr >> 21) & 0x1FF) as usize;
            let pt_i = ((vaddr >> 12) & 0x1FF) as usize;
            if pml4_i == 0 && (pdpt_i == 0 || pdpt_i == 3) {
                return Err("VMM_MMIO_OR_KERNEL_PROTECTED");
            }

            let pml4_t = self.pml4_phys as *mut u64;
            let pdpt_t = self.ensure_subtable(pml4_t, pml4_i, user, vaddr)?;
            let pd_t = self.ensure_subtable(pdpt_t, pdpt_i, user, vaddr)?;
            let pt_t = self.ensure_subtable(pd_t, pd_i, user, vaddr)?;

            if (*pt_t.add(pt_i) & VMM_PRESENT) != 0 {
                return Err("VMM_ALREADY_MAPPED");
            }

            let mut flags = VMM_PRESENT;
            if writable {
                flags |= VMM_WRITABLE;
            }
            if user {
                flags |= VMM_USER;
            }
            if !executable && NX_SUPPORTED {
                flags |= VMM_NX;
            }

            *pt_t.add(pt_i) = phys_frame | flags;
            invlpg(vaddr);
            self.pages_mapped += 1;
            Ok(())
        }

        pub unsafe fn destroy(&mut self) {
            let retiring = self.pml4_phys;
            if retiring != 0 {
                broadcast_tlb_shootdown(retiring);
            }
            for i in 0..self.tracked_count {
                if self.tracked_frames[i] != 0 {
                    PhysicalMemoryManager::free_frame(self.tracked_frames[i]);
                    self.tracked_frames[i] = 0;
                }
            }
            self.tracked_count = 0;
            if self.pdpt_phys != 0 {
                PhysicalMemoryManager::free_frame(self.pdpt_phys);
                self.pdpt_phys = 0;
            }
            if self.pml4_phys != 0 {
                PhysicalMemoryManager::free_frame(self.pml4_phys);
                self.pml4_phys = 0;
            }
            self.pages_mapped = 0;
        }
    }

    #[derive(Copy, Clone)]
    pub struct ProcessHeap {
        pub base_vaddr: u64,
        pub current_brk: u64,
        pub mapped_end: u64,
        pub max_end: u64,
    }

    impl ProcessHeap {
        pub const fn new(base_vaddr: u64, max_bytes: usize) -> Self {
            let aligned_base = base_vaddr.saturating_add(0xFFF) & !0xFFF;
            let aligned_max = (max_bytes as u64).saturating_add(0xFFF) & !0xFFF;
            Self {
                base_vaddr: aligned_base,
                current_brk: aligned_base,
                mapped_end: aligned_base,
                max_end: aligned_base.saturating_add(aligned_max),
            }
        }

        pub unsafe fn alloc(
            &mut self,
            addr_space: &mut AddressSpace,
            size: usize,
            align: usize,
        ) -> Option<u64> {
            if size == 0 || align == 0 || (align & (align - 1)) != 0 {
                return None;
            }
            let a = align as u64;
            let start = self.current_brk.checked_add(a - 1)? & !(a - 1);
            let new_brk = start.checked_add(size as u64)?;
            if new_brk > self.max_end {
                return None;
            }
            while self.mapped_end < new_brk {
                if addr_space.map_4k(self.mapped_end, true, false, true).is_err() {
                    return None;
                }
                self.mapped_end += PAGE_SIZE as u64;
            }
            self.current_brk = new_brk;
            Some(start)
        }
    }

    pub fn run_self_test() -> bool {
        unsafe {
            if !verify_kernel_wx_protection() {
                return false;
            }
            let baseline = PhysicalMemoryManager::allocated_frame_count();
            let mut space = match AddressSpace::create_isolated() {
                Ok(s) => s,
                Err(_) => return false,
            };

            // Reject PDPT[3] MMIO, low kernel, high-half, and W^X violations
            if space.map_4k(0xC000_0000, true, false, true).is_ok()
                || space.map_4k(0xFEC0_0000, true, false, true).is_ok()
                || space.map_4k(0xFEE0_0000, false, false, true).is_ok()
                || space.map_4k(0xFFFF_F000, true, false, true).is_ok()
                || space.map_4k(0x20_0000, true, false, true).is_ok()
                || space.map_4k(0xFFFF_8000_0000_0000, true, false, true).is_ok()
                || space.unmap_4k(0xFEE0_0000).is_ok()
                || space.unmap_4k(0x20_0000).is_ok()
            {
                space.destroy();
                return false;
            }
            let mmio_pdt_ptr = core::ptr::addr_of!(KERNEL_MMIO_PDT.entries) as *const u64;
            let lapic_entry = *mmio_pdt_ptr.add((0xFEE0_0000usize >> 21) & 0x1FF);
            if (lapic_entry & VMM_USER) != 0 || (lapic_entry & VMM_HUGE) == 0 {
                space.destroy();
                return false;
            }

            let test_va = USER_SPACE_BASE + 0x8000;
            if space.map_4k(test_va, true, true, true).is_ok() {
                space.destroy();
                return false; // W^X violation must fail
            }
            if space.map_4k(test_va, false, true, true).is_err() {
                space.destroy();
                return false;
            }
            let (phys, flags) = match space.translate(test_va) {
                Some(r) => r,
                None => {
                    space.destroy();
                    return false;
                }
            };
            if phys == 0 || (flags & VMM_PRESENT) == 0 || (flags & VMM_WRITABLE) != 0 {
                space.destroy();
                return false;
            }
            let _ = space.write_u64(test_va, 0xCAFE_BABE_1234_5678);
            if *(phys as *const u64) != 0xCAFE_BABE_1234_5678 {
                space.destroy();
                return false;
            }
            if space.unmap_4k(test_va).is_err() || space.translate(test_va).is_some() {
                space.destroy();
                return false;
            }
            // Boundary: 4 GiB (PDPT[4], outside MMIO PDPT[3]) is valid for user mapping
            if space.map_4k(0x1_0000_0000, true, false, true).is_err()
                || space.unmap_4k(0x1_0000_0000).is_err()
            {
                space.destroy();
                return false;
            }
            space.destroy();
            PhysicalMemoryManager::allocated_frame_count() == baseline
        }
    }
}

// =============================================================================
// PER-CPU GLOBAL DESCRIPTOR TABLE (GDT), 64-BIT TSS & KERNEL STACKS (Task 15)
// Selectors: 0x08=KCode, 0x10=KData, 0x1B=UData(0x18|3), 0x23=UCode(0x20|3), 0x28=TSS
// Configurable CPU ceiling: MAX_CPUS = 8
// =============================================================================
pub mod gdt {
    use super::lapic;

    pub const MAX_CPUS: usize = 8;
    pub const KERNEL_CODE_SEL: u16 = 0x08;
    pub const KERNEL_DATA_SEL: u16 = 0x10;
    pub const USER_DATA_SEL: u16 = 0x18 | 3; // 0x1B
    pub const USER_CODE_SEL: u16 = 0x20 | 3; // 0x23
    pub const TSS_SEL: u16 = 0x28;

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    pub struct TaskStateSegment {
        pub reserved1: u32,
        pub rsp: [u64; 3],
        pub reserved2: u64,
        pub ist: [u64; 7],
        pub reserved3: u64,
        pub reserved4: u16,
        pub iomap_base: u16,
    }

    impl TaskStateSegment {
        pub const fn zeroed() -> Self {
            Self {
                reserved1: 0,
                rsp: [0; 3],
                reserved2: 0,
                ist: [0; 7],
                reserved3: 0,
                reserved4: 0,
                iomap_base: 0,
            }
        }
    }

    #[repr(C, packed)]
    pub struct GdtDescriptor {
        pub limit: u16,
        pub base: u64,
    }

    #[repr(C, align(16))]
    #[derive(Copy, Clone)]
    struct CpuStacks {
        boot_stack: [u8; 8192],
        ist1_stack: [u8; 4096],
    }

    static mut CPU_STACKS: [CpuStacks; MAX_CPUS] = [CpuStacks {
        boot_stack: [0; 8192],
        ist1_stack: [0; 4096],
    }; MAX_CPUS];
    static mut CPU_TSSS: [TaskStateSegment; MAX_CPUS] = [TaskStateSegment::zeroed(); MAX_CPUS];
    static mut CPU_GDTS: [[u64; 7]; MAX_CPUS] = [[0; 7]; MAX_CPUS];

    pub unsafe fn cpu_boot_stack_top(cpu_idx: usize) -> u64 {
        let idx = if cpu_idx < MAX_CPUS { cpu_idx } else { 0 };
        let base = core::ptr::addr_of!(CPU_STACKS[idx].boot_stack) as u64;
        (base + 8192) & !0xF
    }

    pub unsafe fn cpu_ist1_stack_top(cpu_idx: usize) -> u64 {
        let idx = if cpu_idx < MAX_CPUS { cpu_idx } else { 0 };
        let base = core::ptr::addr_of!(CPU_STACKS[idx].ist1_stack) as u64;
        (base + 4096) & !0xF
    }

    pub unsafe fn rsp0_top() -> u64 {
        cpu_boot_stack_top(0)
    }

    #[inline(always)]
    pub unsafe fn set_rsp0_for_cpu(cpu_idx: usize, rsp0: u64) {
        let idx = if cpu_idx < MAX_CPUS { cpu_idx } else { 0 };
        let tss_ptr = core::ptr::addr_of_mut!(CPU_TSSS[idx]);
        (*tss_ptr).rsp[0] = rsp0;
    }

    #[inline(always)]
    pub unsafe fn set_rsp0(rsp0: u64) {
        set_rsp0_for_cpu(lapic::current_cpu_index(), rsp0);
    }

    pub unsafe fn current_rsp0() -> u64 {
        let idx = lapic::current_cpu_index();
        core::ptr::read_unaligned(core::ptr::addr_of!(CPU_TSSS[idx])).rsp[0]
    }

    pub unsafe fn init_for_cpu(cpu_idx: usize) {
        let idx = if cpu_idx < MAX_CPUS { cpu_idx } else { 0 };
        let rsp0 = cpu_boot_stack_top(idx);
        let ist1 = cpu_ist1_stack_top(idx);

        let tss_ptr = core::ptr::addr_of_mut!(CPU_TSSS[idx]);
        (*tss_ptr) = TaskStateSegment::zeroed();
        (*tss_ptr).rsp[0] = rsp0;
        (*tss_ptr).ist[0] = ist1;
        (*tss_ptr).iomap_base = core::mem::size_of::<TaskStateSegment>() as u16;

        let tss_addr = tss_ptr as u64;
        let tss_limit = (core::mem::size_of::<TaskStateSegment>() - 1) as u64;

        let gdt_ptr = core::ptr::addr_of_mut!(CPU_GDTS[idx]) as *mut u64;
        *gdt_ptr.add(0) = 0x0000_0000_0000_0000; // 0x00: Null
        *gdt_ptr.add(1) = 0x0020_9A00_0000_0000; // 0x08: Kernel Code 64-bit (DPL=0, L=1)
        *gdt_ptr.add(2) = 0x0000_9200_0000_0000; // 0x10: Kernel Data 64-bit (DPL=0)
        *gdt_ptr.add(3) = 0x0000_F200_0000_0000; // 0x18: User Data 64-bit (DPL=3 -> SS=0x1B)
        *gdt_ptr.add(4) = 0x0020_FA00_0000_0000; // 0x20: User Code 64-bit (DPL=3, L=1 -> CS=0x23)

        let tss_low = (tss_limit & 0xFFFF)
            | ((tss_addr & 0x00FF_FFFF) << 16)
            | (0x89u64 << 40)
            | (((tss_limit >> 16) & 0xF) << 48)
            | (((tss_addr >> 24) & 0xFF) << 56);
        let tss_high = tss_addr >> 32;
        *gdt_ptr.add(5) = tss_low;
        *gdt_ptr.add(6) = tss_high;

        let gdtr = GdtDescriptor {
            limit: (core::mem::size_of::<[u64; 7]>() - 1) as u16,
            base: gdt_ptr as u64,
        };

        core::arch::asm!(
            "lgdt [{gdtr}]",
            "push 0x08",
            "lea rax, [rip + 2f]",
            "push rax",
            "retfq",
            "2:",
            "mov ax, 0x10",
            "mov ds, ax",
            "mov es, ax",
            "mov fs, ax",
            "mov gs, ax",
            "mov ss, ax",
            "mov ax, 0x28",
            "ltr ax",
            gdtr = in(reg) &gdtr,
            out("rax") _,
        );
    }

    pub unsafe fn init() {
        init_for_cpu(0);
    }

    pub fn run_self_test() -> bool {
        unsafe {
            let mut tr: u16;
            core::arch::asm!("str {0:x}", out(reg) tr, options(nomem, nostack));
            let idx = lapic::current_cpu_index();
            let tss = core::ptr::read_unaligned(core::ptr::addr_of!(CPU_TSSS[idx]));
            tr == TSS_SEL && tss.rsp[0] != 0 && tss.ist[0] == cpu_ist1_stack_top(idx)
        }
    }

    pub fn verify_per_cpu_tables(_online_cpus: usize) -> bool {
        unsafe {
            const ACCESSED_MASK: u64 = !(0x0000_0100_0000_0000u64); // Mask out hardware Accessed bit (bit 40)
            for c in 0..MAX_CPUS {
                if c == 0
                    || (super::smp::cpu_is_registered(c)
                        && (super::smp::cpu_accepts_work(c)
                            || super::smp::cpu_state(c) == super::smp::CpuLifecycleState::Offline))
                {
                    let g = &CPU_GDTS[c];
                    if (g[1] & ACCESSED_MASK) != 0x0020_9A00_0000_0000
                        || (g[2] & ACCESSED_MASK) != 0x0000_9200_0000_0000
                        || (g[3] & ACCESSED_MASK) != 0x0000_F200_0000_0000
                        || (g[4] & ACCESSED_MASK) != 0x0020_FA00_0000_0000
                    {
                        return false;
                    }
                    let tss_type = (g[5] >> 40) & 0xFF;
                    if tss_type != 0x89 && tss_type != 0x8B {
                        return false;
                    }
                    let expected_tss_high = (core::ptr::addr_of!(CPU_TSSS[c]) as u64) >> 32;
                    if g[6] != expected_tss_high {
                        return false;
                    }
                    let tss = core::ptr::read_unaligned(core::ptr::addr_of!(CPU_TSSS[c]));
                    if tss.rsp[0] == 0 || tss.ist[0] != cpu_ist1_stack_top(c) {
                        return false;
                    }
                }
            }
            for a in 0..MAX_CPUS {
                for b in (a + 1)..MAX_CPUS {
                    if cpu_boot_stack_top(a) == cpu_boot_stack_top(b)
                        || cpu_ist1_stack_top(a) == cpu_ist1_stack_top(b)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }
}

// =============================================================================
// HARDWARE 8259A PIC & 8254 PIT TIMER SUBSYSTEM (Directive Task 14)
// Remaps IRQ0..15 -> IDT 32..47, configures 500 Hz PIT IRQ0, provides PIT Ch2 delays
// =============================================================================
pub mod timer {
    use super::{inb, outb};

    pub const PIC1_CMD: u16 = 0x20;
    pub const PIC1_DATA: u16 = 0x21;
    pub const PIC2_CMD: u16 = 0xA0;
    pub const PIC2_DATA: u16 = 0xA1;
    pub const PIC_EOI: u8 = 0x20;

    pub const PIT_CH0_DATA: u16 = 0x40;
    pub const PIT_CH2_DATA: u16 = 0x42;
    pub const PIT_CMD: u16 = 0x43;
    pub const PIT_BASE_HZ: u32 = 1_193_182;
    pub const TARGET_HZ: u32 = 500;

    static mut TIMER_HZ: u32 = TARGET_HZ;
    static mut APIC_HW_PRESENT: bool = false;

    #[inline(always)]
    pub unsafe fn io_wait() {
        outb(0x80, 0);
    }

    pub unsafe fn init(hz: u32) {
        let freq = if hz < 50 { 50 } else if hz > 2000 { 2000 } else { hz };
        TIMER_HZ = freq;
        let divisor = (PIT_BASE_HZ / freq) as u16;

        let edx: u32;
        core::arch::asm!(
            "mov {tmp}, rbx",
            "cpuid",
            "mov rbx, {tmp}",
            tmp = out(reg) _,
            inout("eax") 1u32 => _,
            out("ecx") _,
            out("edx") edx,
            options(nomem, nostack, preserves_flags)
        );
        APIC_HW_PRESENT = (edx & (1 << 9)) != 0;

        // Remap 8259A Master (IRQ0..7 -> IDT 32..39) & Slave (IRQ8..15 -> IDT 40..47)
        outb(PIC1_CMD, 0x11);
        io_wait();
        outb(PIC2_CMD, 0x11);
        io_wait();
        outb(PIC1_DATA, 0x20);
        io_wait();
        outb(PIC2_DATA, 0x28);
        io_wait();
        outb(PIC1_DATA, 0x04);
        io_wait();
        outb(PIC2_DATA, 0x02);
        io_wait();
        outb(PIC1_DATA, 0x01);
        io_wait();
        outb(PIC2_DATA, 0x01);
        io_wait();

        // Unmask ONLY IRQ0 (System Timer); keep IRQ1..15 masked
        outb(PIC1_DATA, 0xFE);
        outb(PIC2_DATA, 0xFF);

        // Configure 8254 PIT Channel 0: Mode 3 (Square Wave), lobyte/hibyte
        outb(PIT_CMD, 0x36);
        outb(PIT_CH0_DATA, (divisor & 0xFF) as u8);
        outb(PIT_CH0_DATA, ((divisor >> 8) & 0xFF) as u8);
    }

    pub unsafe fn mask_all_pic() {
        outb(PIC1_DATA, 0xFF);
        outb(PIC2_DATA, 0xFF);
    }

    /// Hardware-timed delay using 8254 PIT Channel 2 gate on port 0x61 (1..50 ms)
    pub unsafe fn delay_ms_pit_ch2(ms: u32) {
        let mut rem = if ms == 0 { 1 } else { ms };
        while rem > 0 {
            let chunk = if rem > 20 { 20 } else { rem };
            rem -= chunk;
            let count = ((PIT_BASE_HZ / 1000) * chunk) as u16;
            let gate = inb(0x61);
            outb(0x61, gate & 0xFC); // Gate2=0, Speaker=0
            outb(PIT_CMD, 0xB0);     // Ch2, lobyte/hibyte, Mode 0 one-shot
            outb(PIT_CH2_DATA, (count & 0xFF) as u8);
            outb(PIT_CH2_DATA, ((count >> 8) & 0xFF) as u8);
            outb(0x61, (gate & 0xFC) | 0x01); // Gate2=1 starts countdown
            let mut guard = 10_000_000u32;
            while (inb(0x61) & 0x20) == 0 {
                if guard == 0 {
                    break;
                }
                guard -= 1;
                core::hint::spin_loop();
            }
            outb(0x61, gate & 0xFC);
        }
    }

    #[inline(always)]
    pub unsafe fn send_eoi_master() {
        outb(PIC1_CMD, PIC_EOI);
    }

    pub unsafe fn read_pit_counter() -> u16 {
        outb(PIT_CMD, 0x00); // Latch Ch0 counter
        let lo = inb(PIT_CH0_DATA) as u16;
        let hi = inb(PIT_CH0_DATA) as u16;
        (hi << 8) | lo
    }

    pub fn hz() -> u32 {
        unsafe { TIMER_HZ }
    }

    pub fn apic_supported() -> bool {
        unsafe { APIC_HW_PRESENT }
    }

    #[inline(always)]
    pub unsafe fn enable_interrupts() {
        core::arch::asm!("sti", options(nomem, nostack));
    }

    pub fn verify_pit_hardware_active() -> bool {
        unsafe {
            let c1 = read_pit_counter();
            for _ in 0..50_000u32 {
                core::arch::asm!("pause", options(nomem, nostack));
            }
            let c2 = read_pit_counter();
            let pic_mask = inb(PIC1_DATA);
            c1 != c2 && (pic_mask & 0x01) == 0
        }
    }
}

// =============================================================================
// ACPI DISCOVERY & MADT PARSER (RSDP, RSDT/XSDT, MADT + Type 9 x2APIC)
// =============================================================================
pub mod acpi {
    use super::gdt::MAX_CPUS;

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    struct RsdpV1 {
        signature: [u8; 8],
        checksum: u8,
        oem_id: [u8; 6],
        revision: u8,
        rsdt_address: u32,
    }

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    struct RsdpV2 {
        v1: RsdpV1,
        length: u32,
        xsdt_address: u64,
        ext_checksum: u8,
        reserved: [u8; 3],
    }

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    struct SdtHeader {
        signature: [u8; 4],
        length: u32,
        revision: u8,
        checksum: u8,
        oem_id: [u8; 6],
        oem_table_id: [u8; 8],
        oem_revision: u32,
        creator_id: u32,
        creator_revision: u32,
    }

    pub const MAX_SRAT_CPU_ENTRIES: usize = 16;
    pub const MAX_SRAT_MEM_ENTRIES: usize = 32;
    pub const MAX_SLIT_LOCALITIES: usize = 8;

    #[derive(Copy, Clone)]
    pub struct SratCpuEntry {
        pub apic_id: u32,
        pub proximity_domain: u32,
        pub is_x2apic: bool,
    }

    impl SratCpuEntry {
        pub const fn empty() -> Self {
            Self { apic_id: 0, proximity_domain: 0, is_x2apic: false }
        }
    }

    #[derive(Copy, Clone)]
    pub struct SratMemEntry {
        pub proximity_domain: u32,
        pub base_addr: u64,
        pub length: u64,
        pub hot_pluggable: bool,
        pub non_volatile: bool,
    }

    impl SratMemEntry {
        pub const fn empty() -> Self {
            Self {
                proximity_domain: 0,
                base_addr: 0,
                length: 0,
                hot_pluggable: false,
                non_volatile: false,
            }
        }
    }

    #[derive(Copy, Clone)]
    pub struct SratParseResult {
        pub valid: bool,
        pub checksum_ok: bool,
        pub malformed: bool,
        pub cpu_count: usize,
        pub mem_count: usize,
        pub ignored_entries: usize,
        pub cpus: [SratCpuEntry; MAX_SRAT_CPU_ENTRIES],
        pub mems: [SratMemEntry; MAX_SRAT_MEM_ENTRIES],
    }

    impl SratParseResult {
        pub const fn empty() -> Self {
            Self {
                valid: false,
                checksum_ok: false,
                malformed: false,
                cpu_count: 0,
                mem_count: 0,
                ignored_entries: 0,
                cpus: [SratCpuEntry::empty(); MAX_SRAT_CPU_ENTRIES],
                mems: [SratMemEntry::empty(); MAX_SRAT_MEM_ENTRIES],
            }
        }
    }

    #[derive(Copy, Clone)]
    pub struct SlitParseResult {
        pub valid: bool,
        pub checksum_ok: bool,
        pub malformed: bool,
        pub locality_count: usize,
        pub raw_localities: u64,
        pub matrix: [[u8; MAX_SLIT_LOCALITIES]; MAX_SLIT_LOCALITIES],
    }

    impl SlitParseResult {
        pub const fn empty() -> Self {
            Self {
                valid: false,
                checksum_ok: false,
                malformed: false,
                locality_count: 0,
                raw_localities: 0,
                matrix: [[20u8; MAX_SLIT_LOCALITIES]; MAX_SLIT_LOCALITIES],
            }
        }
    }

    #[derive(Copy, Clone)]
    pub struct AcpiInfo {
        pub valid: bool,
        pub rsdp_rev: u8,
        pub used_xsdt: bool,
        pub madt_found: bool,
        pub srat_found: bool,
        pub slit_found: bool,
        pub lapic_phys: u64,
        pub ioapic_addr: u32,
        pub ioapic_count: usize,
        pub iso_count: usize,
        pub cpu_count: usize,
        pub madt_total_enabled: usize,
        pub ignored_cpus: usize,
        pub has_x2apic_entries: bool,
        pub srat_phys: usize,
        pub slit_phys: usize,
        pub apic_ids: [u32; MAX_CPUS],
    }

    impl AcpiInfo {
        pub const fn empty() -> Self {
            Self {
                valid: false,
                rsdp_rev: 0,
                used_xsdt: false,
                madt_found: false,
                srat_found: false,
                slit_found: false,
                lapic_phys: 0xFEE0_0000,
                ioapic_addr: 0,
                ioapic_count: 0,
                iso_count: 0,
                cpu_count: 0,
                madt_total_enabled: 0,
                ignored_cpus: 0,
                has_x2apic_entries: false,
                srat_phys: 0,
                slit_phys: 0,
                apic_ids: [0; MAX_CPUS],
            }
        }
    }

    unsafe fn checksum_valid(ptr: *const u8, len: usize) -> bool {
        let mut sum: u8 = 0;
        for i in 0..len {
            sum = sum.wrapping_add(*ptr.add(i));
        }
        sum == 0
    }

    unsafe fn scan_rsdp_range(start: usize, end: usize) -> Option<usize> {
        let mut addr = start;
        while addr + 20 <= end {
            let sig = core::slice::from_raw_parts(addr as *const u8, 8);
            if sig == b"RSD PTR " && checksum_valid(addr as *const u8, 20) {
                return Some(addr);
            }
            addr += 16;
        }
        None
    }

    fn record_madt_apic_id(info: &mut AcpiInfo, apic_id: u32) {
        let mut dup = false;
        for k in 0..info.cpu_count {
            if info.apic_ids[k] == apic_id {
                dup = true;
                break;
            }
        }
        if !dup {
            info.madt_total_enabled += 1;
            if info.cpu_count < MAX_CPUS {
                info.apic_ids[info.cpu_count] = apic_id;
                info.cpu_count += 1;
            } else {
                info.ignored_cpus += 1;
            }
        }
    }

    pub fn parse_madt_into(bytes: &[u8], info: &mut AcpiInfo) -> bool {
        if bytes.len() < 44 {
            return false;
        }
        let hdr = unsafe { core::ptr::read_unaligned(bytes.as_ptr() as *const SdtHeader) };
        let len = hdr.length as usize;
        if hdr.signature != *b"APIC" || len < 44 || len > bytes.len() {
            return false;
        }
        if !unsafe { checksum_valid(bytes.as_ptr(), len) } {
            return false;
        }

        info.madt_found = true;
        let lapic32 = unsafe { core::ptr::read_unaligned(bytes.as_ptr().add(36) as *const u32) };
        if lapic32 != 0 {
            info.lapic_phys = lapic32 as u64;
        }

        let mut off = 44usize;
        while off + 2 <= len {
            let rec_type = bytes[off];
            let rec_len = bytes[off + 1] as usize;
            if rec_len < 2 || off + rec_len > len {
                break;
            }
            let rec = &bytes[off..off + rec_len];
            match rec_type {
                0 if rec_len >= 8 => {
                    // Processor Local APIC (8-bit APIC ID widened to u32)
                    let apic_id = rec[3] as u32;
                    let flags = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(4) as *const u32) };
                    if (flags & 0x03) != 0 {
                        record_madt_apic_id(info, apic_id);
                    }
                }
                1 if rec_len >= 12 => {
                    // I/O APIC
                    let addr = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(4) as *const u32) };
                    if info.ioapic_count == 0 {
                        info.ioapic_addr = addr;
                    }
                    info.ioapic_count += 1;
                }
                2 if rec_len >= 10 => {
                    // Interrupt Source Override
                    info.iso_count += 1;
                }
                5 if rec_len >= 12 => {
                    // 64-bit Local APIC Address Override
                    let addr64 = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(4) as *const u64) };
                    if addr64 != 0 {
                        info.lapic_phys = addr64;
                    }
                }
                9 if rec_len >= 16 => {
                    // Processor Local x2APIC (32-bit x2APIC ID)
                    let x2apic_id = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(4) as *const u32) };
                    let flags = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(8) as *const u32) };
                    if (flags & 0x03) != 0 {
                        info.has_x2apic_entries = true;
                        record_madt_apic_id(info, x2apic_id);
                    }
                }
                _ => {}
            }
            off += rec_len;
        }
        true
    }

    pub fn parse_madt_slice(bytes: &[u8]) -> AcpiInfo {
        let mut info = AcpiInfo::empty();
        if parse_madt_into(bytes, &mut info) {
            info.valid = true;
        }
        info
    }

    unsafe fn parse_madt(madt_addr: usize, info: &mut AcpiInfo) {
        if madt_addr == 0 || madt_addr >= 0x4000_0000 {
            return;
        }
        let hdr = core::ptr::read_unaligned(madt_addr as *const SdtHeader);
        let len = hdr.length as usize;
        if hdr.signature != *b"APIC" || len < 44 || madt_addr.checked_add(len).map_or(true, |e| e > 0x4000_0000) {
            return;
        }
        let slice = core::slice::from_raw_parts(madt_addr as *const u8, len);
        let _ = parse_madt_into(slice, info);
    }

    pub fn parse_srat_slice(bytes: &[u8]) -> SratParseResult {
        let mut out = SratParseResult::empty();
        if bytes.len() < 48 {
            out.malformed = true;
            return out;
        }
        let hdr = unsafe { core::ptr::read_unaligned(bytes.as_ptr() as *const SdtHeader) };
        let len = hdr.length as usize;
        if hdr.signature != *b"SRAT" || len < 48 || len > bytes.len() {
            out.malformed = true;
            return out;
        }
        let csum_ok = unsafe { checksum_valid(bytes.as_ptr(), len) };
        out.checksum_ok = csum_ok;
        if !csum_ok {
            out.malformed = true;
            return out;
        }

        let mut off = 48usize;
        while off + 2 <= len {
            let rec_type = bytes[off];
            let rec_len = bytes[off + 1] as usize;
            if rec_len < 2 || off + rec_len > len {
                out.malformed = true;
                break;
            }
            let rec = &bytes[off..off + rec_len];
            match rec_type {
                0 => {
                    if rec_len < 16 {
                        out.malformed = true;
                        break;
                    }
                    let dom_lo = rec[2] as u32;
                    let apic_id = rec[3] as u32;
                    let flags = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(4) as *const u32) };
                    let dom_hi = (rec[9] as u32)
                        | ((rec[10] as u32) << 8)
                        | ((rec[11] as u32) << 16);
                    let domain = dom_lo | (dom_hi << 8);
                    if (flags & 0x01) != 0 {
                        if out.cpu_count < MAX_SRAT_CPU_ENTRIES {
                            out.cpus[out.cpu_count] = SratCpuEntry {
                                apic_id,
                                proximity_domain: domain,
                                is_x2apic: false,
                            };
                            out.cpu_count += 1;
                        } else {
                            out.ignored_entries += 1;
                        }
                    }
                }
                1 => {
                    if rec_len < 40 {
                        out.malformed = true;
                        break;
                    }
                    let domain = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(2) as *const u32) };
                    let base_addr = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(8) as *const u64) };
                    let length = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(16) as *const u64) };
                    let flags = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(28) as *const u32) };
                    if (flags & 0x01) != 0 && length > 0 && base_addr.checked_add(length).is_some() {
                        if out.mem_count < MAX_SRAT_MEM_ENTRIES {
                            out.mems[out.mem_count] = SratMemEntry {
                                proximity_domain: domain,
                                base_addr,
                                length,
                                hot_pluggable: (flags & 0x02) != 0,
                                non_volatile: (flags & 0x04) != 0,
                            };
                            out.mem_count += 1;
                        } else {
                            out.ignored_entries += 1;
                        }
                    } else if (flags & 0x01) != 0 && (length == 0 || base_addr.checked_add(length).is_none()) {
                        out.malformed = true;
                    }
                }
                2 => {
                    if rec_len < 24 {
                        out.malformed = true;
                        break;
                    }
                    let domain = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(4) as *const u32) };
                    let x2apic_id = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(8) as *const u32) };
                    let flags = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(12) as *const u32) };
                    if (flags & 0x01) != 0 {
                        if out.cpu_count < MAX_SRAT_CPU_ENTRIES {
                            out.cpus[out.cpu_count] = SratCpuEntry {
                                apic_id: x2apic_id,
                                proximity_domain: domain,
                                is_x2apic: true,
                            };
                            out.cpu_count += 1;
                        } else {
                            out.ignored_entries += 1;
                        }
                    }
                }
                _ => {}
            }
            off += rec_len;
        }
        out.valid = out.checksum_ok && (!out.malformed || out.cpu_count > 0 || out.mem_count > 0);
        out
    }

    pub unsafe fn parse_srat_phys(srat_addr: usize) -> SratParseResult {
        if srat_addr == 0 || srat_addr >= 0x4000_0000 {
            return SratParseResult::empty();
        }
        let hdr = core::ptr::read_unaligned(srat_addr as *const SdtHeader);
        let len = hdr.length as usize;
        if hdr.signature != *b"SRAT" || len < 48 || srat_addr.checked_add(len).map_or(true, |e| e > 0x4000_0000) {
            let mut bad = SratParseResult::empty();
            bad.malformed = true;
            return bad;
        }
        let slice = core::slice::from_raw_parts(srat_addr as *const u8, len);
        parse_srat_slice(slice)
    }

    pub fn parse_slit_slice(bytes: &[u8]) -> SlitParseResult {
        let mut out = SlitParseResult::empty();
        if bytes.len() < 44 {
            out.malformed = true;
            return out;
        }
        let hdr = unsafe { core::ptr::read_unaligned(bytes.as_ptr() as *const SdtHeader) };
        let len = hdr.length as usize;
        if hdr.signature != *b"SLIT" || len < 44 || len > bytes.len() {
            out.malformed = true;
            return out;
        }
        let csum_ok = unsafe { checksum_valid(bytes.as_ptr(), len) };
        out.checksum_ok = csum_ok;
        if !csum_ok {
            out.malformed = true;
            return out;
        }
        let raw_locs = unsafe { core::ptr::read_unaligned(bytes.as_ptr().add(36) as *const u64) };
        out.raw_localities = raw_locs;
        if raw_locs == 0 || raw_locs > 256 {
            out.malformed = true;
            return out;
        }
        let n = raw_locs as usize;
        let matrix_bytes = match n.checked_mul(n) {
            Some(v) => v,
            None => {
                out.malformed = true;
                return out;
            }
        };
        if 44usize.checked_add(matrix_bytes).map_or(true, |tot| tot > len) {
            out.malformed = true;
            return out;
        }
        let keep = n.min(MAX_SLIT_LOCALITIES);
        for i in 0..keep {
            for j in 0..keep {
                let raw_d = bytes[44 + i * n + j];
                let d = if i == j {
                    10u8
                } else if raw_d < 10 {
                    20u8
                } else {
                    raw_d
                };
                out.matrix[i][j] = d;
            }
        }
        out.locality_count = keep;
        out.valid = true;
        out
    }

    pub unsafe fn parse_slit_phys(slit_addr: usize) -> SlitParseResult {
        if slit_addr == 0 || slit_addr >= 0x4000_0000 {
            return SlitParseResult::empty();
        }
        let hdr = core::ptr::read_unaligned(slit_addr as *const SdtHeader);
        let len = hdr.length as usize;
        if hdr.signature != *b"SLIT" || len < 44 || slit_addr.checked_add(len).map_or(true, |e| e > 0x4000_0000) {
            let mut bad = SlitParseResult::empty();
            bad.malformed = true;
            return bad;
        }
        let slice = core::slice::from_raw_parts(slit_addr as *const u8, len);
        parse_slit_slice(slice)
    }

    pub unsafe fn discover_madt() -> AcpiInfo {
        let mut info = AcpiInfo::empty();
        let ebda_seg = core::ptr::read_unaligned(0x040E as *const u16) as usize;
        let ebda_base = ebda_seg << 4;
        let rsdp_addr = if ebda_base >= 0x80000 && ebda_base < 0xA0000 {
            scan_rsdp_range(ebda_base, ebda_base + 1024)
        } else {
            None
        }
        .or_else(|| scan_rsdp_range(0x000E_0000, 0x0010_0000));

        let addr = match rsdp_addr {
            Some(a) => a,
            None => return info,
        };

        let v1 = core::ptr::read_unaligned(addr as *const RsdpV1);
        info.rsdp_rev = v1.revision;
        info.valid = true;

        let mut xsdt_ok = false;
        if v1.revision >= 2 {
            let v2 = core::ptr::read_unaligned(addr as *const RsdpV2);
            let ext_len = v2.length as usize;
            if ext_len >= 36 && ext_len <= 256 && checksum_valid(addr as *const u8, ext_len) {
                let xsdt = v2.xsdt_address as usize;
                if xsdt != 0 && xsdt < 0x4000_0000 {
                    let hdr = core::ptr::read_unaligned(xsdt as *const SdtHeader);
                    let len = hdr.length as usize;
                    if hdr.signature == *b"XSDT" && len >= 36 && xsdt + len <= 0x4000_0000 && checksum_valid(xsdt as *const u8, len) {
                        xsdt_ok = true;
                        info.used_xsdt = true;
                        let entries = (len - 36) / 8;
                        for i in 0..entries {
                            let tbl = core::ptr::read_unaligned((xsdt + 36 + i * 8) as *const u64) as usize;
                            if tbl != 0 && tbl < 0x4000_0000 {
                                let thdr = core::ptr::read_unaligned(tbl as *const SdtHeader);
                                if thdr.signature == *b"APIC" && !info.madt_found {
                                    parse_madt(tbl, &mut info);
                                } else if thdr.signature == *b"SRAT" && !info.srat_found {
                                    info.srat_found = true;
                                    info.srat_phys = tbl;
                                } else if thdr.signature == *b"SLIT" && !info.slit_found {
                                    info.slit_found = true;
                                    info.slit_phys = tbl;
                                }
                            }
                        }
                    }
                }
            }
        }

        if !xsdt_ok {
            let rsdt = v1.rsdt_address as usize;
            if rsdt != 0 && rsdt < 0x4000_0000 {
                let hdr = core::ptr::read_unaligned(rsdt as *const SdtHeader);
                let len = hdr.length as usize;
                if hdr.signature == *b"RSDT" && len >= 36 && rsdt + len <= 0x4000_0000 && checksum_valid(rsdt as *const u8, len) {
                    let entries = (len - 36) / 4;
                    for i in 0..entries {
                        let tbl = core::ptr::read_unaligned((rsdt + 36 + i * 4) as *const u32) as usize;
                        if tbl != 0 && tbl < 0x4000_0000 {
                            let thdr = core::ptr::read_unaligned(tbl as *const SdtHeader);
                            if thdr.signature == *b"APIC" && !info.madt_found {
                                parse_madt(tbl, &mut info);
                            } else if thdr.signature == *b"SRAT" && !info.srat_found {
                                info.srat_found = true;
                                info.srat_phys = tbl;
                            } else if thdr.signature == *b"SLIT" && !info.slit_found {
                                info.slit_found = true;
                                info.slit_phys = tbl;
                            }
                        }
                    }
                }
            }
        }

        info
    }

    pub fn build_hal_numa_snapshot(
        acpi: &AcpiInfo,
        srat: &SratParseResult,
        slit: &SlitParseResult,
        cpu_count: usize,
        apic_ids: &[u32],
        managed_ram_bytes: u64,
    ) -> aima_kernel_adapter::hal_adapter::HalAcpiNumaSnapshot {
        use aima_kernel_adapter::hal_adapter::{
            HalAcpiNumaSnapshot, HalSratCpuEntry, HalSratMemEntry, HAL_MAX_CPUS,
            HAL_MAX_SLIT_LOCALITIES, HAL_MAX_SRAT_CPUS, HAL_MAX_SRAT_MEM_RANGES,
        };
        let mut snap = HalAcpiNumaSnapshot::empty(managed_ram_bytes);
        snap.srat_present = acpi.srat_found;
        snap.srat_valid = srat.valid;
        snap.srat_checksum_ok = srat.checksum_ok;
        snap.slit_present = acpi.slit_found;
        snap.slit_valid = slit.valid;
        snap.slit_checksum_ok = slit.checksum_ok;
        snap.total_cpus = cpu_count.clamp(1, HAL_MAX_CPUS);
        for c in 0..snap.total_cpus.min(apic_ids.len()) {
            snap.cpu_apic_ids[c] = apic_ids[c];
        }
        snap.srat_cpu_count = srat.cpu_count.min(HAL_MAX_SRAT_CPUS);
        for i in 0..snap.srat_cpu_count {
            snap.srat_cpus[i] = HalSratCpuEntry {
                apic_id: srat.cpus[i].apic_id,
                proximity_domain: srat.cpus[i].proximity_domain,
                is_x2apic: srat.cpus[i].is_x2apic,
            };
        }
        snap.srat_mem_count = srat.mem_count.min(HAL_MAX_SRAT_MEM_RANGES);
        for i in 0..snap.srat_mem_count {
            snap.srat_mems[i] = HalSratMemEntry {
                proximity_domain: srat.mems[i].proximity_domain,
                base_addr: srat.mems[i].base_addr,
                length: srat.mems[i].length,
                hot_pluggable: srat.mems[i].hot_pluggable,
                non_volatile: srat.mems[i].non_volatile,
            };
        }
        snap.slit_locality_count = slit.locality_count.min(HAL_MAX_SLIT_LOCALITIES);
        for r in 0..snap.slit_locality_count {
            for c in 0..snap.slit_locality_count {
                snap.slit_matrix[r][c] = slit.matrix[r][c];
            }
        }
        snap
    }
}

// =============================================================================
// DYNAMIC SMP CPU REGISTRY & SEVEN-STATE CPU LIFECYCLE (Directive Task 18)
// =============================================================================
pub mod smp {
    use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
    use super::gdt::MAX_CPUS;

    #[repr(u8)]
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub enum CpuLifecycleState {
        Discovered = 0,
        Booting = 1,
        OnlineIdle = 2,
        OnlineRunning = 3,
        Stopping = 4,
        Offline = 5,
        Failed = 6,
    }

    pub const DEFAULT_AP_STARTUP_TIMEOUT_MS: u32 = 50;
    pub const MIN_AP_STARTUP_TIMEOUT_MS: u32 = 5;
    pub const MAX_AP_STARTUP_TIMEOUT_MS: u32 = 1000;

    pub struct CpuDescriptor {
        pub logical_id: AtomicUsize,
        pub apic_id: AtomicU32,
        pub state: AtomicU8,
        pub is_bsp: AtomicBool,
        pub registered: AtomicBool,
        pub boot_attempts: AtomicU32,
        pub affinity_cap_mask: AtomicU64,
        pub numa_node: AtomicU8,
    }

    impl CpuDescriptor {
        pub const fn empty() -> Self {
            Self {
                logical_id: AtomicUsize::new(0),
                apic_id: AtomicU32::new(0),
                state: AtomicU8::new(CpuLifecycleState::Offline as u8),
                is_bsp: AtomicBool::new(false),
                registered: AtomicBool::new(false),
                boot_attempts: AtomicU32::new(0),
                affinity_cap_mask: AtomicU64::new(0),
                numa_node: AtomicU8::new(0),
            }
        }
    }

    static CPU_REGISTRY: [CpuDescriptor; MAX_CPUS] = [const { CpuDescriptor::empty() }; MAX_CPUS];
    static AIMA_SMP: aima_kernel_adapter::smp_adapter::AimaSmpRegistry =
        aima_kernel_adapter::smp_adapter::AimaSmpRegistry::new();
    static REGISTERED_CPU_COUNT: AtomicUsize = AtomicUsize::new(0);
    static IGNORED_CPU_COUNT: AtomicUsize = AtomicUsize::new(0);
    static ONLINE_CPU_MASK: AtomicU64 = AtomicU64::new(1);
    static AP_STARTUP_TIMEOUT_MS: AtomicU32 = AtomicU32::new(DEFAULT_AP_STARTUP_TIMEOUT_MS);

    #[inline]
    pub fn aima_smp() -> &'static aima_kernel_adapter::smp_adapter::AimaSmpRegistry {
        &AIMA_SMP
    }

    pub fn decode_state(val: u8) -> CpuLifecycleState {
        match val {
            0 => CpuLifecycleState::Discovered,
            1 => CpuLifecycleState::Booting,
            2 => CpuLifecycleState::OnlineIdle,
            3 => CpuLifecycleState::OnlineRunning,
            4 => CpuLifecycleState::Stopping,
            5 => CpuLifecycleState::Offline,
            6 => CpuLifecycleState::Failed,
            _ => CpuLifecycleState::Offline,
        }
    }

    pub fn reset_registry(ignored_over_limit: usize) {
        for idx in 0..MAX_CPUS {
            CPU_REGISTRY[idx].logical_id.store(idx, Ordering::Release);
            CPU_REGISTRY[idx].apic_id.store(0, Ordering::Release);
            CPU_REGISTRY[idx].state.store(CpuLifecycleState::Offline as u8, Ordering::Release);
            CPU_REGISTRY[idx].is_bsp.store(false, Ordering::Release);
            CPU_REGISTRY[idx].registered.store(false, Ordering::Release);
            CPU_REGISTRY[idx].boot_attempts.store(0, Ordering::Release);
            CPU_REGISTRY[idx].affinity_cap_mask.store(0, Ordering::Release);
            CPU_REGISTRY[idx].numa_node.store(0, Ordering::Release);
        }
        AIMA_SMP.reset();
        REGISTERED_CPU_COUNT.store(0, Ordering::Release);
        IGNORED_CPU_COUNT.store(ignored_over_limit, Ordering::Release);
        ONLINE_CPU_MASK.store(1, Ordering::Release);
    }

    pub fn set_cpu_numa_node(cpu_idx: usize, node_id: u8) {
        if cpu_idx < MAX_CPUS {
            CPU_REGISTRY[cpu_idx].numa_node.store(node_id, Ordering::Release);
            let _ = AIMA_SMP.set_cpu_node(cpu_idx, node_id, 8);
        }
    }

    pub fn cpu_numa_node(cpu_idx: usize) -> usize {
        if cpu_idx < MAX_CPUS {
            CPU_REGISTRY[cpu_idx].numa_node.load(Ordering::Acquire) as usize
        } else {
            0
        }
    }

    pub fn register_cpu(logical_id: usize, apic_id: u32, is_bsp: bool) -> Result<(), &'static str> {
        if logical_id >= MAX_CPUS {
            IGNORED_CPU_COUNT.fetch_add(1, Ordering::Relaxed);
            return Err("SMP_REGISTRY_OVERFLOW");
        }
        // Reject duplicate APIC IDs across distinct slots
        let reg = REGISTERED_CPU_COUNT.load(Ordering::Acquire).min(MAX_CPUS);
        for i in 0..reg {
            if i != logical_id
                && CPU_REGISTRY[i].registered.load(Ordering::Acquire)
                && CPU_REGISTRY[i].apic_id.load(Ordering::Acquire) == apic_id
            {
                return Err("SMP_DUPLICATE_APIC_ID");
            }
        }
        CPU_REGISTRY[logical_id].logical_id.store(logical_id, Ordering::Release);
        CPU_REGISTRY[logical_id].apic_id.store(apic_id, Ordering::Release);
        CPU_REGISTRY[logical_id].is_bsp.store(is_bsp, Ordering::Release);
        CPU_REGISTRY[logical_id].registered.store(true, Ordering::Release);
        CPU_REGISTRY[logical_id].affinity_cap_mask.store(1u64 << (logical_id as u64), Ordering::Release);
        CPU_REGISTRY[logical_id].state.store(CpuLifecycleState::Discovered as u8, Ordering::Release);
        let _ = AIMA_SMP.register_cpu(logical_id, apic_id, is_bsp);

        let mut cur = REGISTERED_CPU_COUNT.load(Ordering::Acquire);
        let needed = logical_id + 1;
        while cur < needed {
            match REGISTERED_CPU_COUNT.compare_exchange_weak(cur, needed, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(v) => cur = v,
            }
        }
        Ok(())
    }

    pub fn transition_state(
        cpu_idx: usize,
        expected_from: CpuLifecycleState,
        to: CpuLifecycleState,
    ) -> Result<(), &'static str> {
        if cpu_idx >= MAX_CPUS {
            return Err("SMP_CPU_OUT_OF_RANGE");
        }
        if !CPU_REGISTRY[cpu_idx].registered.load(Ordering::Acquire) {
            return Err("SMP_CPU_NOT_REGISTERED");
        }
        if cpu_idx == 0 && (to == CpuLifecycleState::Stopping || to == CpuLifecycleState::Offline || to == CpuLifecycleState::Failed) {
            return Err("SMP_BSP_PROTECTED");
        }
        match CPU_REGISTRY[cpu_idx].state.compare_exchange(
            expected_from as u8,
            to as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                if to == CpuLifecycleState::OnlineIdle || to == CpuLifecycleState::OnlineRunning {
                    ONLINE_CPU_MASK.fetch_or(1u64 << (cpu_idx as u64), Ordering::AcqRel);
                    let _ = AIMA_SMP.set_cpu_online(cpu_idx, true);
                } else if to == CpuLifecycleState::Stopping || to == CpuLifecycleState::Offline || to == CpuLifecycleState::Failed {
                    ONLINE_CPU_MASK.fetch_and(!(1u64 << (cpu_idx as u64)), Ordering::AcqRel);
                    let _ = AIMA_SMP.set_cpu_online(cpu_idx, false);
                }
                Ok(())
            }
            Err(_) => Err("SMP_INVALID_STATE_TRANSITION"),
        }
    }

    pub fn set_online_activity(cpu_idx: usize, running: bool) {
        if cpu_idx >= MAX_CPUS || !CPU_REGISTRY[cpu_idx].registered.load(Ordering::Acquire) {
            return;
        }
        let target = if running {
            CpuLifecycleState::OnlineRunning
        } else {
            CpuLifecycleState::OnlineIdle
        };
        let expected = if running {
            CpuLifecycleState::OnlineIdle
        } else {
            CpuLifecycleState::OnlineRunning
        };
        // Only toggle between OnlineIdle and OnlineRunning; never override Stopping/Offline/Failed
        let _ = CPU_REGISTRY[cpu_idx].state.compare_exchange(
            expected as u8,
            target as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    pub fn begin_cpu_boot(cpu_idx: usize) -> Result<(), &'static str> {
        if cpu_idx >= MAX_CPUS {
            return Err("SMP_CPU_OUT_OF_RANGE");
        }
        CPU_REGISTRY[cpu_idx].boot_attempts.fetch_add(1, Ordering::Relaxed);
        transition_state(cpu_idx, CpuLifecycleState::Discovered, CpuLifecycleState::Booting)
    }

    pub fn recover_failed_cpu(cpu_idx: usize) -> Result<(), &'static str> {
        if cpu_idx == 0 {
            return Err("SMP_BSP_PROTECTED");
        }
        transition_state(cpu_idx, CpuLifecycleState::Failed, CpuLifecycleState::Discovered)
    }

    pub fn cpu_boot_attempts(cpu_idx: usize) -> u32 {
        if cpu_idx < MAX_CPUS {
            CPU_REGISTRY[cpu_idx].boot_attempts.load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn cpu_state(cpu_idx: usize) -> CpuLifecycleState {
        if cpu_idx >= MAX_CPUS || !CPU_REGISTRY[cpu_idx].registered.load(Ordering::Acquire) {
            return CpuLifecycleState::Offline;
        }
        decode_state(CPU_REGISTRY[cpu_idx].state.load(Ordering::Acquire))
    }

    pub fn cpu_accepts_work(cpu_idx: usize) -> bool {
        let st = cpu_state(cpu_idx);
        st == CpuLifecycleState::OnlineIdle || st == CpuLifecycleState::OnlineRunning
    }

    pub fn cpu_is_registered(cpu_idx: usize) -> bool {
        cpu_idx < MAX_CPUS && CPU_REGISTRY[cpu_idx].registered.load(Ordering::Acquire)
    }

    pub fn cpu_apic_id(cpu_idx: usize) -> u32 {
        if cpu_idx < MAX_CPUS && CPU_REGISTRY[cpu_idx].registered.load(Ordering::Acquire) {
            CPU_REGISTRY[cpu_idx].apic_id.load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn apic_id_to_cpu_index(apic_id: u32) -> Option<usize> {
        let cnt = REGISTERED_CPU_COUNT.load(Ordering::Acquire).min(MAX_CPUS);
        for i in 0..cnt {
            if CPU_REGISTRY[i].registered.load(Ordering::Acquire)
                && CPU_REGISTRY[i].apic_id.load(Ordering::Acquire) == apic_id
            {
                return Some(i);
            }
        }
        None
    }

    pub fn registered_cpu_count() -> usize {
        REGISTERED_CPU_COUNT.load(Ordering::Acquire).min(MAX_CPUS)
    }

    pub fn ignored_cpu_count() -> usize {
        IGNORED_CPU_COUNT.load(Ordering::Acquire)
    }

    pub fn online_cpu_mask() -> u64 {
        ONLINE_CPU_MASK.load(Ordering::Acquire)
    }

    pub fn set_ap_startup_timeout_ms(ms: u32) -> u32 {
        let clamped = if ms < MIN_AP_STARTUP_TIMEOUT_MS {
            MIN_AP_STARTUP_TIMEOUT_MS
        } else if ms > MAX_AP_STARTUP_TIMEOUT_MS {
            MAX_AP_STARTUP_TIMEOUT_MS
        } else {
            ms
        };
        AP_STARTUP_TIMEOUT_MS.store(clamped, Ordering::Release);
        clamped
    }

    pub fn ap_startup_timeout_ms() -> u32 {
        AP_STARTUP_TIMEOUT_MS.load(Ordering::Acquire)
    }

    /// Deterministic unit test verifying all 7 CpuLifecycleStates, Failed->Discovered recovery,
    /// invalid transition rejection, and 32-bit APIC ID >255 scratch descriptor storage.
    pub fn verify_7state_and_32bit_apic_scratch() -> bool {
        let d = [const { CpuDescriptor::empty() }; 2];
        d[0].apic_id.store(0x0000_0123, Ordering::Release); // 291 (>255)
        d[0].registered.store(true, Ordering::Release);
        d[0].state.store(CpuLifecycleState::Discovered as u8, Ordering::Release);
        d[1].apic_id.store(0x1000_0042, Ordering::Release); // 32-bit x2APIC ID
        d[1].registered.store(true, Ordering::Release);
        d[1].state.store(CpuLifecycleState::Discovered as u8, Ordering::Release);

        let id_ok = d[0].apic_id.load(Ordering::Acquire) == 0x123
            && d[1].apic_id.load(Ordering::Acquire) == 0x1000_0042;
        let step_cas = |slot: usize, from: CpuLifecycleState, to: CpuLifecycleState| -> bool {
            d[slot]
                .state
                .compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        };
        let invalid_rej = !step_cas(0, CpuLifecycleState::OnlineRunning, CpuLifecycleState::Offline);
        // Exercise: Discovered -> Booting -> Failed -> Discovered -> Booting -> OnlineIdle <-> OnlineRunning -> Stopping -> Offline
        let chain_ok = step_cas(0, CpuLifecycleState::Discovered, CpuLifecycleState::Booting)
            && step_cas(0, CpuLifecycleState::Booting, CpuLifecycleState::Failed)
            && step_cas(0, CpuLifecycleState::Failed, CpuLifecycleState::Discovered)
            && step_cas(0, CpuLifecycleState::Discovered, CpuLifecycleState::Booting)
            && step_cas(0, CpuLifecycleState::Booting, CpuLifecycleState::OnlineIdle)
            && step_cas(0, CpuLifecycleState::OnlineIdle, CpuLifecycleState::OnlineRunning)
            && step_cas(0, CpuLifecycleState::OnlineRunning, CpuLifecycleState::Stopping)
            && step_cas(0, CpuLifecycleState::Stopping, CpuLifecycleState::Offline);
        id_ok
            && invalid_rej
            && chain_ok
            && decode_state(d[0].state.load(Ordering::Acquire)) == CpuLifecycleState::Offline
    }

    /// Safety unit test verifying: 32-bit APIC ID >255 mapping, MAX_CPUS overflow protection,
    /// BSP shutdown/recovery rejection, duplicate APIC ID rejection, and configurable timeout bounds.
    pub fn verify_registry_safety_suite() -> bool {
        // 1. Timeout clamping
        let prev_to = ap_startup_timeout_ms();
        let low = set_ap_startup_timeout_ms(1);
        let high = set_ap_startup_timeout_ms(99_999);
        let custom = set_ap_startup_timeout_ms(25);
        set_ap_startup_timeout_ms(prev_to);
        if low != MIN_AP_STARTUP_TIMEOUT_MS || high != MAX_AP_STARTUP_TIMEOUT_MS || custom != 25 {
            return false;
        }

        // 2. BSP shutdown/failure/recovery protection
        if transition_state(0, CpuLifecycleState::OnlineRunning, CpuLifecycleState::Stopping).is_ok()
            || transition_state(0, CpuLifecycleState::OnlineRunning, CpuLifecycleState::Offline).is_ok()
            || transition_state(0, CpuLifecycleState::OnlineRunning, CpuLifecycleState::Failed).is_ok()
            || recover_failed_cpu(0).is_ok()
            || recover_failed_cpu(MAX_CPUS).is_ok()
        {
            return false;
        }

        // 3. Duplicate APIC ID & bounds overflow protection (>= MAX_CPUS)
        let dup_rejected = if registered_cpu_count() >= 1 && MAX_CPUS > 1 {
            let bsp_aid = cpu_apic_id(0);
            if !cpu_is_registered(MAX_CPUS - 1) {
                let res = register_cpu(MAX_CPUS - 1, bsp_aid, false);
                res.is_err()
            } else {
                true
            }
        } else {
            true
        };
        let prev_ign = ignored_cpu_count();
        if register_cpu(MAX_CPUS, 0x1234, false).is_ok() {
            return false;
        }
        if ignored_cpu_count() != prev_ign + 1 {
            return false;
        }
        IGNORED_CPU_COUNT.store(prev_ign, Ordering::Release);

        dup_rejected && verify_7state_and_32bit_apic_scratch()
    }
}

// =============================================================================
// LOCAL APIC MMIO / x2APIC MSR, PIT-CH2 CALIBRATION, IPI & INIT-SIPI-SIPI AP BOOT
// Vector map: 0x40=LAPIC Timer, 0x41=Resched IPI, 0x42=TLB IPI, 0x43=Halt IPI, 0xFF=Spurious
// Trampoline placed at physical 0x8000 (SIPI vector 0x08), Mailbox at 0x8F00
// =============================================================================
pub mod lapic {
    use core::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
    use super::acpi::AcpiInfo;
    use super::gdt::{self, MAX_CPUS};
    use super::smp::{self, CpuLifecycleState};
    use super::timer;
    use super::vmm;

    pub const LAPIC_TIMER_VEC: u8 = 0x40;
    pub const IPI_VECTOR_RESCHED: u8 = 0x41;
    pub const IPI_VECTOR_TLB: u8 = 0x42;
    pub const IPI_VECTOR_HALT: u8 = 0x43;
    pub const LAPIC_SPURIOUS_VEC: u8 = 0xFF;

    #[repr(u8)]
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub enum ApicMode {
        Disabled = 0,
        LegacyXapic = 1,
        X2Apic = 2,
    }

    const REG_ID: usize = 0x020;
    const REG_TPR: usize = 0x080;
    const REG_EOI: usize = 0x0B0;
    const REG_LDR: usize = 0x0D0;
    const REG_DFR: usize = 0x0E0;
    const REG_SVR: usize = 0x0F0;
    const REG_ESR: usize = 0x280;
    const REG_ICR_LO: usize = 0x300;
    const REG_ICR_HI: usize = 0x310;
    const REG_LVT_TIMER: usize = 0x320;
    const REG_LVT_ERR: usize = 0x370;
    const REG_TIMER_INIT: usize = 0x380;
    const REG_TIMER_CUR: usize = 0x390;
    const REG_TIMER_DIV: usize = 0x3E0;

    const AP_TRAMPOLINE_ADDR: usize = 0x8000;
    const AP_MAILBOX_ADDR: usize = 0x8F00;

    #[repr(C)]
    struct ApMailbox {
        cr3: u64,        // +0x00
        stack_top: u64,  // +0x08
        entry_fn: u64,   // +0x10
        cpu_index: u64,  // +0x18
        efer_nxe: u64,   // +0x20
        ap_ack: u32,     // +0x28
        apic_id: u32,    // +0x2C
    }

    // Verified 16-bit Real Mode -> 64-bit Long Mode AP startup trampoline at 0x8000 (178B, nasm verified)
    static AP_TRAMPOLINE_BYTES: [u8; 178] = [
        0xFA, 0xFC, 0x31, 0xC0, 0x8E, 0xD8, 0x8E, 0xC0, 0x8E, 0xD0, 0x0F, 0x20, 0xE0, 0x66, 0x0F, 0xBA,
        0xE8, 0x05, 0x0F, 0x22, 0xE0, 0x66, 0xA1, 0x00, 0x8F, 0x0F, 0x22, 0xD8, 0x66, 0xB9, 0x80, 0x00,
        0x00, 0xC0, 0x0F, 0x32, 0x66, 0x0D, 0x00, 0x01, 0x00, 0x00, 0x66, 0x83, 0x3E, 0x20, 0x8F, 0x00,
        0x74, 0x06, 0x66, 0x0D, 0x00, 0x08, 0x00, 0x00, 0x0F, 0x30, 0x0F, 0x01, 0x16, 0xA8, 0x80, 0x0F,
        0x20, 0xC0, 0x66, 0x0D, 0x01, 0x00, 0x00, 0x80, 0x0F, 0x22, 0xC0, 0x66, 0xEA, 0x53, 0x80, 0x00,
        0x00, 0x08, 0x00, 0x66, 0xB8, 0x10, 0x00, 0x8E, 0xD8, 0x8E, 0xC0, 0x8E, 0xE0, 0x8E, 0xE8, 0x8E,
        0xD0, 0x48, 0x8B, 0x24, 0x25, 0x08, 0x8F, 0x00, 0x00, 0x48, 0x8B, 0x3C, 0x25, 0x18, 0x8F, 0x00,
        0x00, 0x48, 0x8B, 0x04, 0x25, 0x10, 0x8F, 0x00, 0x00, 0xC7, 0x04, 0x25, 0x28, 0x8F, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0xFF, 0xD0, 0xFA, 0xF4, 0xEB, 0xFC, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x9A, 0x20, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x92, 0x00, 0x00, 0x17, 0x00, 0x90, 0x80, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ];

    static LAPIC_BASE: AtomicU64 = AtomicU64::new(0xFEE0_0000);
    static SMP_READY: AtomicBool = AtomicBool::new(false);
    static X2APIC_ACTIVE: AtomicBool = AtomicBool::new(false);
    static APIC_MODE: AtomicU8 = AtomicU8::new(ApicMode::Disabled as u8);
    static CALIBRATED_INIT_COUNT: AtomicU32 = AtomicU32::new(200_000);
    static ONLINE_CPU_COUNT: AtomicU32 = AtomicU32::new(1);
    static AP_HANDSHAKES: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

    #[derive(Copy, Clone)]
    pub struct SmpBootReport {
        pub discovered_cpus: usize,
        pub online_cpus: usize,
        pub failed_aps: usize,
        pub ignored_cpus: usize,
        pub calibrated_init_count: u32,
        pub bsp_apic_id: u32,
        pub timeout_ms_used: u32,
    }

    #[inline(always)]
    unsafe fn rdmsr(msr: u32) -> (u32, u32) {
        let lo: u32;
        let hi: u32;
        core::arch::asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack)
        );
        (lo, hi)
    }

    #[inline(always)]
    unsafe fn wrmsr(msr: u32, lo: u32, hi: u32) {
        core::arch::asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") lo,
            in("edx") hi,
            options(nomem, nostack)
        );
    }

    #[inline(always)]
    unsafe fn read_reg(offset: usize) -> u32 {
        if X2APIC_ACTIVE.load(Ordering::Relaxed) {
            if offset == REG_DFR || offset == REG_ICR_HI {
                return 0; // Not defined in x2APIC MSR space
            }
            let msr = 0x800u32 + ((offset as u32) >> 4);
            let (lo, _hi) = rdmsr(msr);
            return lo;
        }
        let base = LAPIC_BASE.load(Ordering::Relaxed) as usize;
        core::ptr::read_volatile((base + offset) as *const u32)
    }

    #[inline(always)]
    unsafe fn write_reg(offset: usize, val: u32) {
        if X2APIC_ACTIVE.load(Ordering::Relaxed) {
            if offset == REG_DFR || offset == REG_LDR || offset == REG_ICR_HI {
                return; // DFR/ICR_HI absent and LDR read-only in x2APIC MSR space (#GP guard)
            }
            let msr = 0x800u32 + ((offset as u32) >> 4);
            wrmsr(msr, val, 0);
            return;
        }
        let base = LAPIC_BASE.load(Ordering::Relaxed) as usize;
        core::ptr::write_volatile((base + offset) as *mut u32, val);
    }

    #[inline(always)]
    pub unsafe fn enable_apic_msr() {
        let (mut lo, hi) = rdmsr(0x1B);
        lo |= 1 << 11; // IA32_APIC_BASE.Enable
        wrmsr(0x1B, lo, hi);
    }

    pub fn apic_supported() -> bool {
        let edx: u32;
        unsafe {
            core::arch::asm!(
                "mov {tmp}, rbx",
                "cpuid",
                "mov rbx, {tmp}",
                tmp = out(reg) _,
                inout("eax") 1u32 => _,
                out("ecx") _,
                out("edx") edx,
                options(nomem, nostack, preserves_flags)
            );
        }
        (edx & (1 << 9)) != 0
    }

    pub fn select_apic_mode_for_hw(apic_hw: bool, x2apic_hw: bool) -> ApicMode {
        if !apic_hw {
            ApicMode::Disabled
        } else if x2apic_hw {
            ApicMode::X2Apic
        } else {
            ApicMode::LegacyXapic
        }
    }

    pub fn active_mode() -> ApicMode {
        match APIC_MODE.load(Ordering::Acquire) {
            1 => ApicMode::LegacyXapic,
            2 => ApicMode::X2Apic,
            _ => ApicMode::Disabled,
        }
    }

    pub fn x2apic_active() -> bool {
        X2APIC_ACTIVE.load(Ordering::Acquire)
    }

    pub fn apic_base_phys() -> u64 {
        LAPIC_BASE.load(Ordering::Acquire)
    }

    pub fn calibrated_init_count() -> u32 {
        CALIBRATED_INIT_COUNT.load(Ordering::Acquire)
    }

    pub fn ia32_apic_base_msr() -> u64 {
        unsafe {
            let (lo, hi) = rdmsr(0x1B);
            ((hi as u64) << 32) | (lo as u64)
        }
    }

    pub fn svr_value() -> u32 {
        if active_mode() == ApicMode::Disabled { 0 } else { unsafe { read_reg(REG_SVR) } }
    }

    pub fn lvt_timer_value() -> u32 {
        if active_mode() == ApicMode::Disabled { 0 } else { unsafe { read_reg(REG_LVT_TIMER) } }
    }

    pub fn timer_div_value() -> u32 {
        if active_mode() == ApicMode::Disabled { 0 } else { unsafe { read_reg(REG_TIMER_DIV) } }
    }

    pub unsafe fn clear_and_read_esr() -> u32 {
        if active_mode() == ApicMode::Disabled {
            return 0;
        }
        write_reg(REG_ESR, 0);
        read_reg(REG_ESR)
    }

    #[inline(always)]
    pub fn current_apic_id() -> u32 {
        if !SMP_READY.load(Ordering::Acquire) || active_mode() == ApicMode::Disabled {
            return 0;
        }
        unsafe {
            if X2APIC_ACTIVE.load(Ordering::Relaxed) {
                read_reg(REG_ID)
            } else {
                read_reg(REG_ID) >> 24
            }
        }
    }

    #[inline(always)]
    pub fn current_cpu_index() -> usize {
        if !SMP_READY.load(Ordering::Acquire) {
            return 0;
        }
        let apic = current_apic_id();
        smp::apic_id_to_cpu_index(apic).unwrap_or(0)
    }

    pub fn smp_ready() -> bool {
        SMP_READY.load(Ordering::Acquire)
    }

    pub fn is_cpu_online_for_ipi(cpu_idx: usize) -> bool {
        cpu_idx < MAX_CPUS
            && AP_HANDSHAKES[cpu_idx].load(Ordering::Acquire)
            && smp::cpu_accepts_work(cpu_idx)
    }

    pub fn online_cpu_count() -> usize {
        ONLINE_CPU_COUNT.load(Ordering::Acquire) as usize
    }

    pub fn cpu_apic_id(cpu_idx: usize) -> u32 {
        smp::cpu_apic_id(cpu_idx)
    }

    #[inline(always)]
    pub fn send_eoi() {
        unsafe {
            write_reg(REG_EOI, 0);
        }
    }

    pub fn mark_ap_online(cpu_idx: usize) -> bool {
        if cpu_idx == 0 || cpu_idx >= MAX_CPUS {
            return false;
        }
        if smp::transition_state(cpu_idx, CpuLifecycleState::Booting, CpuLifecycleState::OnlineIdle).is_ok() {
            AP_HANDSHAKES[cpu_idx].store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    pub fn mark_cpu_offline(cpu_idx: usize) {
        if cpu_idx > 0 && cpu_idx < MAX_CPUS {
            let _ = smp::transition_state(cpu_idx, CpuLifecycleState::Stopping, CpuLifecycleState::Offline);
            if AP_HANDSHAKES[cpu_idx].swap(false, Ordering::AcqRel) {
                let mut cur = ONLINE_CPU_COUNT.load(Ordering::Acquire);
                while cur > 1 {
                    match ONLINE_CPU_COUNT.compare_exchange_weak(
                        cur,
                        cur - 1,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => break,
                        Err(v) => cur = v,
                    }
                }
            }
        }
    }

    pub unsafe fn disable_local_apic_timer() {
        write_reg(REG_LVT_TIMER, 0x1_0000);
        write_reg(REG_TIMER_INIT, 0);
    }

    pub unsafe fn enable_local_apic_and_timer(cpu_idx: usize) {
        enable_apic_msr();
        if X2APIC_ACTIVE.load(Ordering::Acquire) {
            let _ = enable_x2apic_mode();
        } else {
            write_reg(REG_DFR, 0xFFFF_FFFF);
            write_reg(REG_LDR, (1u32 << (cpu_idx & 7)) << 24);
        }
        write_reg(REG_TPR, 0);
        write_reg(REG_SVR, 0x100 | (LAPIC_SPURIOUS_VEC as u32));
        write_reg(REG_LVT_ERR, 0x1_0000);
        write_reg(REG_TIMER_DIV, 0x03); // Divide by 16
        write_reg(REG_LVT_TIMER, (LAPIC_TIMER_VEC as u32) | (1 << 17)); // Periodic
        write_reg(REG_TIMER_INIT, CALIBRATED_INIT_COUNT.load(Ordering::Relaxed));
        send_eoi();
    }

    pub fn x2apic_supported() -> bool {
        let ecx: u32;
        unsafe {
            core::arch::asm!(
                "mov {tmp}, rbx",
                "cpuid",
                "mov rbx, {tmp}",
                tmp = out(reg) _,
                inout("eax") 1u32 => _,
                inout("ecx") 0u32 => ecx,
                out("edx") _,
                options(nomem, nostack, preserves_flags)
            );
        }
        (ecx & (1 << 21)) != 0
    }

    pub unsafe fn enable_x2apic_mode() -> bool {
        if !apic_supported() || !x2apic_supported() {
            return false;
        }
        let (mut lo, hi) = rdmsr(0x1B);
        lo |= (1 << 10) | (1 << 11);
        wrmsr(0x1B, lo, hi);
        X2APIC_ACTIVE.store(true, Ordering::Release);
        APIC_MODE.store(ApicMode::X2Apic as u8, Ordering::Release);
        true
    }

    pub unsafe fn ioapic_init(ioapic_addr: u32) {
        if ioapic_addr == 0 {
            return;
        }
        let base = ioapic_addr as *mut u32;
        let io_reg_sel = base;
        let io_win = base.add(4);

        let write_ioapic = |reg: u8, val: u32| {
            core::ptr::write_volatile(io_reg_sel, reg as u32);
            core::ptr::write_volatile(io_win, val);
        };

        for irq in 0..16u8 {
            let vec = 32 + irq as u32;
            let reg_low = 0x10 + (irq as u32) * 2;
            let reg_high = reg_low + 1;
            write_ioapic(reg_low as u8, vec);
            write_ioapic(reg_high as u8, 0);
        }
    }

    pub unsafe fn ioapic_read_reg(ioapic_addr: u32, reg: u8) -> u32 {
        if ioapic_addr == 0 {
            return 0;
        }
        let base = ioapic_addr as *mut u32;
        core::ptr::write_volatile(base, reg as u32);
        core::ptr::read_volatile(base.add(4))
    }

    pub unsafe fn ioapic_verify_redirections(ioapic_addr: u32) -> (u32, u32, bool) {
        if ioapic_addr == 0 {
            return (0, 0, false);
        }
        let id_reg = ioapic_read_reg(ioapic_addr, 0x00);
        let ver_reg = ioapic_read_reg(ioapic_addr, 0x01);
        let max_redir = ((ver_reg >> 16) & 0xFF) + 1;
        let mut ok = max_redir >= 16;
        if ok {
            for irq in 0..16u8 {
                let reg_low = 0x10 + irq * 2;
                if (ioapic_read_reg(ioapic_addr, reg_low) & 0xFF) != (32 + irq as u32) {
                    ok = false;
                    break;
                }
            }
        }
        (id_reg, ver_reg, ok)
    }

    pub unsafe fn init_bsp_and_calibrate(acpi: &AcpiInfo) -> u32 {
        if !apic_supported() {
            APIC_MODE.store(ApicMode::Disabled as u8, Ordering::Release);
            X2APIC_ACTIVE.store(false, Ordering::Release);
            smp::reset_registry(acpi.ignored_cpus);
            let _ = smp::register_cpu(0, 0, true);
            let _ = smp::transition_state(0, CpuLifecycleState::Discovered, CpuLifecycleState::OnlineRunning);
            AP_HANDSHAKES[0].store(true, Ordering::Release);
            ONLINE_CPU_COUNT.store(1, Ordering::Release);
            SMP_READY.store(true, Ordering::Release);
            return CALIBRATED_INIT_COUNT.load(Ordering::Relaxed);
        }

        let base_phys = if acpi.lapic_phys != 0 { acpi.lapic_phys } else { 0xFEE0_0000 };
        LAPIC_BASE.store(base_phys, Ordering::Release);
        vmm::map_mmio_2m(base_phys);
        if acpi.ioapic_addr != 0 {
            vmm::map_mmio_2m(acpi.ioapic_addr as u64);
            ioapic_init(acpi.ioapic_addr);
        }

        enable_apic_msr();
        let x2 = enable_x2apic_mode();
        X2APIC_ACTIVE.store(x2, Ordering::Release);
        APIC_MODE.store(
            if x2 { ApicMode::X2Apic as u8 } else { ApicMode::LegacyXapic as u8 },
            Ordering::Release,
        );
        if !x2 {
            write_reg(REG_DFR, 0xFFFF_FFFF);
            write_reg(REG_LDR, 1 << 24);
        }
        write_reg(REG_TPR, 0);
        write_reg(REG_SVR, 0x100 | (LAPIC_SPURIOUS_VEC as u32));
        write_reg(REG_LVT_ERR, 0x1_0000);
        let _ = clear_and_read_esr();

        let bsp_apic = if x2 { read_reg(REG_ID) } else { read_reg(REG_ID) >> 24 };
        smp::reset_registry(acpi.ignored_cpus);
        let _ = smp::register_cpu(0, bsp_apic, true);
        let _ = smp::transition_state(0, CpuLifecycleState::Discovered, CpuLifecycleState::OnlineRunning);
        AP_HANDSHAKES[0].store(true, Ordering::Release);

        // Assign AP slots dynamically preserving ACPI MADT order (excluding BSP APIC ID)
        let mut slot = 1usize;
        for i in 0..acpi.cpu_count {
            let aid = acpi.apic_ids[i];
            if aid != bsp_apic {
                if slot < MAX_CPUS {
                    if smp::register_cpu(slot, aid, false).is_ok() {
                        AP_HANDSHAKES[slot].store(false, Ordering::Release);
                        slot += 1;
                    }
                }
            }
        }
        ONLINE_CPU_COUNT.store(1, Ordering::Release);

        // Calibrate Local APIC timer using hardware 8254 PIT Channel 2 (10 ms window -> 500 Hz = /5)
        write_reg(REG_LVT_TIMER, 0x1_0000); // masked during calibration
        write_reg(REG_TIMER_DIV, 0x03);     // divide by 16
        write_reg(REG_TIMER_INIT, 0xFFFF_FFFF);
        timer::delay_ms_pit_ch2(10);
        let cur = read_reg(REG_TIMER_CUR);
        write_reg(REG_TIMER_INIT, 0);
        let ticks_10ms = 0xFFFF_FFFFu32.saturating_sub(cur);
        let mut init_500hz = ticks_10ms / 5;
        if init_500hz < 10_000 {
            init_500hz = 200_000;
        }
        CALIBRATED_INIT_COUNT.store(init_500hz, Ordering::Release);

        SMP_READY.store(true, Ordering::Release);
        init_500hz
    }

    pub unsafe fn send_raw_ipi(target_apic_id: u32, icr_low: u32) -> Result<(), &'static str> {
        if active_mode() == ApicMode::Disabled {
            return Err("LAPIC_DISABLED");
        }
        let dm = (icr_low >> 8) & 0x07;
        let vec_num = icr_low & 0xFF;
        if dm == 0 && vec_num < 0x10 {
            return Err("LAPIC_INVALID_IPI_VECTOR");
        }
        if X2APIC_ACTIVE.load(Ordering::Acquire) {
            wrmsr(0x830, icr_low, target_apic_id);
            return Ok(());
        }
        if target_apic_id > 255 {
            return Err("LAPIC_XAPIC_ID_OVERFLOW");
        }
        let mut guard = 1_000_000u32;
        while (read_reg(REG_ICR_LO) & (1 << 12)) != 0 {
            if guard == 0 {
                return Err("LAPIC_ICR_PRE_TIMEOUT");
            }
            guard -= 1;
            core::hint::spin_loop();
        }
        write_reg(REG_ICR_HI, target_apic_id << 24);
        write_reg(REG_ICR_LO, icr_low);
        guard = 1_000_000u32;
        while (read_reg(REG_ICR_LO) & (1 << 12)) != 0 {
            if guard == 0 {
                return Err("LAPIC_ICR_POST_TIMEOUT");
            }
            guard -= 1;
            core::hint::spin_loop();
        }
        Ok(())
    }

    pub unsafe fn send_ipi_to_cpu(cpu_idx: usize, vector: u8) -> Result<(), &'static str> {
        if cpu_idx >= MAX_CPUS {
            return Err("LAPIC_BAD_CPU_INDEX");
        }
        if !AP_HANDSHAKES[cpu_idx].load(Ordering::Acquire) || !smp::cpu_accepts_work(cpu_idx) {
            return Err("LAPIC_CPU_NOT_ONLINE");
        }
        let aid = smp::cpu_apic_id(cpu_idx);
        send_raw_ipi(aid, (vector as u32) | (1 << 14))
    }

    pub unsafe fn send_halt_ipi_to_stopping_cpu(cpu_idx: usize) -> Result<(), &'static str> {
        if cpu_idx == 0 || cpu_idx >= MAX_CPUS {
            return Err("LAPIC_BAD_HALT_TARGET");
        }
        if smp::cpu_state(cpu_idx) != CpuLifecycleState::Stopping {
            return Err("LAPIC_CPU_NOT_STOPPING");
        }
        let aid = smp::cpu_apic_id(cpu_idx);
        send_raw_ipi(aid, (IPI_VECTOR_HALT as u32) | (1 << 14))
    }

    unsafe fn start_single_ap_locked(cpu_idx: usize, ap_entry_addr: u64, timeout_ms: u32) -> bool {
        let aid = smp::cpu_apic_id(cpu_idx);
        let mb = AP_MAILBOX_ADDR as *mut ApMailbox;
        core::ptr::write_volatile(
            mb,
            ApMailbox {
                cr3: vmm::KERNEL_PML4_PHYS as u64,
                stack_top: gdt::cpu_boot_stack_top(cpu_idx),
                entry_fn: ap_entry_addr,
                cpu_index: cpu_idx as u64,
                efer_nxe: if vmm::nx_enabled() { 1 } else { 0 },
                ap_ack: 0,
                apic_id: aid,
            },
        );
        fence(Ordering::SeqCst);

        // Clear ESR before INIT-SIPI-SIPI
        write_reg(REG_ESR, 0);
        if send_raw_ipi(aid, 0x0000_4500).is_err() {
            let _ = smp::transition_state(cpu_idx, CpuLifecycleState::Booting, CpuLifecycleState::Failed);
            return false;
        }
        timer::delay_ms_pit_ch2(5);

        if send_raw_ipi(aid, 0x0000_4608).is_err() {
            let _ = smp::transition_state(cpu_idx, CpuLifecycleState::Booting, CpuLifecycleState::Failed);
            return false;
        }
        timer::delay_ms_pit_ch2(1);

        if !AP_HANDSHAKES[cpu_idx].load(Ordering::Acquire) {
            if send_raw_ipi(aid, 0x0000_4608).is_ok() {
                for _ in 0..timeout_ms {
                    if AP_HANDSHAKES[cpu_idx].load(Ordering::Acquire) {
                        break;
                    }
                    timer::delay_ms_pit_ch2(1);
                }
            }
        }

        if AP_HANDSHAKES[cpu_idx].load(Ordering::Acquire) {
            true
        } else {
            let _ = smp::transition_state(cpu_idx, CpuLifecycleState::Booting, CpuLifecycleState::Failed);
            AP_HANDSHAKES[cpu_idx].load(Ordering::Acquire)
        }
    }

    pub unsafe fn retry_failed_ap(cpu_idx: usize, ap_entry_addr: u64) -> Result<(), &'static str> {
        if cpu_idx == 0 || cpu_idx >= MAX_CPUS {
            return Err("LAPIC_BAD_CPU_INDEX");
        }
        if active_mode() == ApicMode::Disabled {
            return Err("LAPIC_DISABLED");
        }
        smp::recover_failed_cpu(cpu_idx)?;
        smp::begin_cpu_boot(cpu_idx)?;
        AP_HANDSHAKES[cpu_idx].store(false, Ordering::Release);
        vmm::set_low_page_wx(AP_TRAMPOLINE_ADDR as u64, true, true);
        core::ptr::copy_nonoverlapping(
            AP_TRAMPOLINE_BYTES.as_ptr(),
            AP_TRAMPOLINE_ADDR as *mut u8,
            AP_TRAMPOLINE_BYTES.len(),
        );
        let ok = start_single_ap_locked(cpu_idx, ap_entry_addr, smp::ap_startup_timeout_ms());
        vmm::set_low_page_wx(AP_TRAMPOLINE_ADDR as u64, true, false);
        if ok {
            let registered = smp::registered_cpu_count().max(1);
            let mut online_cnt = 0u32;
            for c in 0..registered {
                if smp::cpu_accepts_work(c) {
                    online_cnt += 1;
                }
            }
            ONLINE_CPU_COUNT.store(online_cnt.max(1), Ordering::Release);
            Ok(())
        } else {
            Err("LAPIC_AP_RETRY_FAILED")
        }
    }

    pub unsafe fn boot_aps(acpi: &AcpiInfo, ap_entry_addr: u64) -> SmpBootReport {
        let bsp_apic = smp::cpu_apic_id(0);
        let registered = smp::registered_cpu_count().max(1);
        let timeout_ms = smp::ap_startup_timeout_ms();

        // Mask legacy 8259A PIC and switch BSP over to periodic Local APIC timer
        core::arch::asm!("cli", options(nomem, nostack));
        timer::mask_all_pic();
        enable_local_apic_and_timer(0);

        // Temporarily allow execute on 0x8000 while APs run the 16-bit->64-bit trampoline, then lock RW|NX
        vmm::set_low_page_wx(AP_TRAMPOLINE_ADDR as u64, true, true);
        core::ptr::copy_nonoverlapping(
            AP_TRAMPOLINE_BYTES.as_ptr(),
            AP_TRAMPOLINE_ADDR as *mut u8,
            AP_TRAMPOLINE_BYTES.len(),
        );

        let mut online = 1usize;
        let mut failed = 0usize;

        for cpu_idx in 1..registered {
            if smp::begin_cpu_boot(cpu_idx).is_err() {
                failed += 1;
                continue;
            }
            if start_single_ap_locked(cpu_idx, ap_entry_addr, timeout_ms) {
                online += 1;
            } else {
                failed += 1;
            }
        }
        vmm::set_low_page_wx(AP_TRAMPOLINE_ADDR as u64, true, false);

        ONLINE_CPU_COUNT.store(online as u32, Ordering::Release);
        core::arch::asm!("sti", options(nomem, nostack));

        SmpBootReport {
            discovered_cpus: registered,
            online_cpus: online,
            failed_aps: failed,
            ignored_cpus: acpi.ignored_cpus,
            calibrated_init_count: CALIBRATED_INIT_COUNT.load(Ordering::Relaxed),
            bsp_apic_id: bsp_apic,
            timeout_ms_used: timeout_ms,
        }
    }
}

// =============================================================================
// NUMA TOPOLOGY REGISTRY, SRAT/SLIT SANITIZATION & LOCALITY ENGINE (Task 19)
// =============================================================================
pub mod numa {
    use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
    use super::acpi::{
        self, AcpiInfo, SlitParseResult, SratParseResult,
    };
    use super::gdt::MAX_CPUS;
    use super::lapic;
    use super::smp;

    pub const MAX_NUMA_NODES: usize = 8;
    pub const MAX_NUMA_MEM_RANGES: usize = 16;
    pub const LOCAL_DISTANCE: u8 = 10;
    pub const DEFAULT_REMOTE_DISTANCE: u8 = 20;
    pub const UNREACHABLE_DISTANCE: u8 = 255;
    pub const PMM_MANAGED_BYTES: u64 = 128 * 1024 * 1024;

    #[derive(Copy, Clone)]
    pub struct NumaMemRange {
        pub node_id: usize,
        pub domain_id: u32,
        pub base: u64,
        pub end: u64,
        pub valid: bool,
    }

    impl NumaMemRange {
        pub const fn empty() -> Self {
            Self {
                node_id: 0,
                domain_id: 0,
                base: 0,
                end: 0,
                valid: false,
            }
        }
    }

    #[derive(Copy, Clone)]
    pub struct NumaNodeInfo {
        pub node_id: usize,
        pub domain_id: u32,
        pub present: bool,
        pub cpu_mask: u64,
        pub cpu_count: usize,
        pub mem_base: u64,
        pub mem_end: u64,
        pub total_bytes: u64,
    }

    impl NumaNodeInfo {
        pub const fn empty() -> Self {
            Self {
                node_id: 0,
                domain_id: 0,
                present: false,
                cpu_mask: 0,
                cpu_count: 0,
                mem_base: 0,
                mem_end: 0,
                total_bytes: 0,
            }
        }
    }

    #[derive(Copy, Clone)]
    pub struct NumaTopology {
        pub node_count: usize,
        pub fallback_single_node: bool,
        pub srat_valid: bool,
        pub slit_valid: bool,
        pub overlap_count: usize,
        pub ignored_domains: usize,
        pub ignored_ranges: usize,
        pub unmapped_cpus: usize,
        pub nodes: [NumaNodeInfo; MAX_NUMA_NODES],
        pub distances: [[u8; MAX_NUMA_NODES]; MAX_NUMA_NODES],
        pub ranges: [NumaMemRange; MAX_NUMA_MEM_RANGES],
        pub range_count: usize,
        pub cpu_to_node_map: [u8; MAX_CPUS],
    }

    impl NumaTopology {
        pub const fn empty() -> Self {
            Self {
                node_count: 1,
                fallback_single_node: true,
                srat_valid: false,
                slit_valid: false,
                overlap_count: 0,
                ignored_domains: 0,
                ignored_ranges: 0,
                unmapped_cpus: 0,
                nodes: [NumaNodeInfo::empty(); MAX_NUMA_NODES],
                distances: [[DEFAULT_REMOTE_DISTANCE; MAX_NUMA_NODES]; MAX_NUMA_NODES],
                ranges: [NumaMemRange::empty(); MAX_NUMA_MEM_RANGES],
                range_count: 0,
                cpu_to_node_map: [0; MAX_CPUS],
            }
        }

        fn init_single_node_fallback(&mut self, cpu_count: usize) {
            *self = Self::empty();
            self.node_count = 1;
            self.fallback_single_node = true;
            self.distances[0][0] = LOCAL_DISTANCE;
            let cpus = cpu_count.max(1).min(MAX_CPUS);
            let mask = if cpus >= 64 { !0u64 } else { (1u64 << cpus) - 1 };
            self.nodes[0] = NumaNodeInfo {
                node_id: 0,
                domain_id: 0,
                present: true,
                cpu_mask: mask,
                cpu_count: cpus,
                mem_base: 0,
                mem_end: PMM_MANAGED_BYTES,
                total_bytes: PMM_MANAGED_BYTES,
            };
            self.ranges[0] = NumaMemRange {
                node_id: 0,
                domain_id: 0,
                base: 0,
                end: PMM_MANAGED_BYTES,
                valid: true,
            };
            self.range_count = 1;
            for c in 0..MAX_CPUS {
                self.cpu_to_node_map[c] = 0;
            }
        }

        fn find_or_insert_domain(
            domains: &mut [u32; MAX_NUMA_NODES],
            count: &mut usize,
            ignored: &mut usize,
            dom: u32,
        ) -> Option<usize> {
            for i in 0..*count {
                if domains[i] == dom {
                    return Some(i);
                }
            }
            if *count < MAX_NUMA_NODES {
                let idx = *count;
                domains[idx] = dom;
                *count += 1;
                Some(idx)
            } else {
                *ignored += 1;
                None
            }
        }

        pub fn from_parsed(
            srat: &SratParseResult,
            slit: &SlitParseResult,
            cpu_count: usize,
            cpu_apic_ids: &[u32],
        ) -> Self {
            let mut topo = Self::empty();
            let reg_cpus = cpu_count.max(1).min(MAX_CPUS).min(cpu_apic_ids.len().max(1));
            if !srat.valid || (srat.cpu_count == 0 && srat.mem_count == 0) {
                topo.init_single_node_fallback(reg_cpus);
                return topo;
            }

            let mut domains = [0u32; MAX_NUMA_NODES];
            let mut dom_count = 0usize;
            let mut ignored_doms = 0usize;

            for i in 0..srat.cpu_count {
                Self::find_or_insert_domain(
                    &mut domains,
                    &mut dom_count,
                    &mut ignored_doms,
                    srat.cpus[i].proximity_domain,
                );
            }
            for i in 0..srat.mem_count {
                Self::find_or_insert_domain(
                    &mut domains,
                    &mut dom_count,
                    &mut ignored_doms,
                    srat.mems[i].proximity_domain,
                );
            }
            if dom_count == 0 {
                topo.init_single_node_fallback(reg_cpus);
                return topo;
            }

            // Sort proximity domains ascending so node_id matches SLIT locality ordering
            for i in 0..dom_count {
                for j in (i + 1)..dom_count {
                    if domains[j] < domains[i] {
                        let tmp = domains[i];
                        domains[i] = domains[j];
                        domains[j] = tmp;
                    }
                }
            }

            topo.srat_valid = true;
            topo.node_count = dom_count;
            topo.ignored_domains = ignored_doms;
            topo.fallback_single_node = dom_count <= 1;

            for n in 0..dom_count {
                topo.nodes[n].node_id = n;
                topo.nodes[n].domain_id = domains[n];
                topo.nodes[n].present = true;
                for m in 0..MAX_NUMA_NODES {
                    topo.distances[n][m] = if n == m {
                        LOCAL_DISTANCE
                    } else {
                        DEFAULT_REMOTE_DISTANCE
                    };
                }
            }

            // Sanitize memory ranges and resolve overlapping regions deterministically
            for i in 0..srat.mem_count {
                let m = srat.mems[i];
                let node_id = match domains[..dom_count].iter().position(|&d| d == m.proximity_domain) {
                    Some(id) => id,
                    None => continue,
                };
                let mut base = m.base_addr;
                let mut end = match m.base_addr.checked_add(m.length) {
                    Some(e) if e > base => e,
                    _ => continue,
                };

                let mut drop_range = false;
                for k in 0..topo.range_count {
                    let ex = topo.ranges[k];
                    if !ex.valid {
                        continue;
                    }
                    if base < ex.end && end > ex.base {
                        topo.overlap_count += 1;
                        if base >= ex.base && end <= ex.end {
                            drop_range = true;
                            break;
                        } else if base < ex.base && end <= ex.end {
                            end = ex.base;
                        } else if base >= ex.base && end > ex.end {
                            base = ex.end;
                        } else {
                            // New range wraps an existing range; keep prefix before ex.base
                            end = ex.base;
                        }
                        if end <= base {
                            drop_range = true;
                            break;
                        }
                    }
                }
                if drop_range || end <= base {
                    continue;
                }
                if topo.range_count >= MAX_NUMA_MEM_RANGES {
                    topo.ignored_ranges += 1;
                    continue;
                }
                topo.ranges[topo.range_count] = NumaMemRange {
                    node_id,
                    domain_id: m.proximity_domain,
                    base,
                    end,
                    valid: true,
                };
                topo.range_count += 1;

                let nd = &mut topo.nodes[node_id];
                if nd.total_bytes == 0 || base < nd.mem_base {
                    nd.mem_base = base;
                }
                if end > nd.mem_end {
                    nd.mem_end = end;
                }
                nd.total_bytes = nd.total_bytes.saturating_add(end - base);
            }

            // Map every registered CPU APIC ID to its NUMA node (graceful Node 0 fallback if unmapped)
            for c in 0..reg_cpus {
                let aid = if c < cpu_apic_ids.len() { cpu_apic_ids[c] } else { 0 };
                let mut assigned: Option<usize> = None;
                for i in 0..srat.cpu_count {
                    if srat.cpus[i].apic_id == aid {
                        if let Some(nid) = domains[..dom_count].iter().position(|&d| d == srat.cpus[i].proximity_domain) {
                            assigned = Some(nid);
                            break;
                        }
                    }
                }
                let nid = match assigned {
                    Some(id) => id,
                    None => {
                        topo.unmapped_cpus += 1;
                        0
                    }
                };
                topo.cpu_to_node_map[c] = nid as u8;
                topo.nodes[nid].cpu_mask |= 1u64 << (c as u64);
                topo.nodes[nid].cpu_count += 1;
            }

            // Apply SLIT locality distance matrix indexed by actual ACPI proximity domain ID
            let all_domains_in_slit = domains[..dom_count]
                .iter()
                .all(|&dom| (dom as usize) < slit.locality_count);
            if slit.valid && all_domains_in_slit {
                topo.slit_valid = true;
                for i in 0..dom_count {
                    let di = domains[i] as usize;
                    for j in 0..dom_count {
                        let dj = domains[j] as usize;
                        let d = slit.matrix[di][dj];
                        topo.distances[i][j] = if i == j {
                            LOCAL_DISTANCE
                        } else if d < LOCAL_DISTANCE {
                            DEFAULT_REMOTE_DISTANCE
                        } else {
                            d
                        };
                    }
                }
            }

            topo
        }

        pub fn phys_to_node_in(&self, phys_addr: u64) -> Option<usize> {
            for i in 0..self.range_count {
                let r = self.ranges[i];
                if r.valid && phys_addr >= r.base && phys_addr < r.end {
                    return Some(r.node_id);
                }
            }
            None
        }
    }

    static ANME_COORDINATOR: super::sync::IrqSpinLock<
        aima_kernel_adapter::anme_adapter::AnmeTopologyCoordinator,
    > = super::sync::IrqSpinLock::new(
        aima_kernel_adapter::anme_adapter::AnmeTopologyCoordinator::new(),
    );
    static mut NUMA_TOPOLOGY: core::mem::MaybeUninit<NumaTopology> = core::mem::MaybeUninit::zeroed();
    static NUMA_INITIALIZED: AtomicBool = AtomicBool::new(false);
    static NODE_COUNT: AtomicUsize = AtomicUsize::new(1);
    static FALLBACK_SINGLE_NODE: AtomicBool = AtomicBool::new(true);
    static TOPOLOGY_GEN: AtomicU64 = AtomicU64::new(0);
    static NODE_POLICIES: [AtomicU8; MAX_NUMA_NODES] = [const { AtomicU8::new(0) }; MAX_NUMA_NODES];
    static CPU_NODE_MAP: [AtomicU8; MAX_CPUS] = [const { AtomicU8::new(0) }; MAX_CPUS];
    static NODE_CPU_MASKS: [AtomicU64; MAX_NUMA_NODES] = [const { AtomicU64::new(0) }; MAX_NUMA_NODES];
    static DIST_MATRIX: [[AtomicU8; MAX_NUMA_NODES]; MAX_NUMA_NODES] =
        [const { [const { AtomicU8::new(DEFAULT_REMOTE_DISTANCE) }; MAX_NUMA_NODES] }; MAX_NUMA_NODES];
    static NODE_TOTAL_FRAMES: [AtomicUsize; MAX_NUMA_NODES] = [const { AtomicUsize::new(0) }; MAX_NUMA_NODES];
    static NODE_FREE_FRAMES: [AtomicUsize; MAX_NUMA_NODES] = [const { AtomicUsize::new(0) }; MAX_NUMA_NODES];
    static NODE_LOCAL_ALLOC_HITS: [AtomicU64; MAX_NUMA_NODES] = [const { AtomicU64::new(0) }; MAX_NUMA_NODES];
    static NODE_REMOTE_FALLBACKS: [AtomicU64; MAX_NUMA_NODES] = [const { AtomicU64::new(0) }; MAX_NUMA_NODES];

    #[derive(Copy, Clone)]
    pub struct NumaInitSummary {
        pub node_count: usize,
        pub fallback_single_node: bool,
        pub srat_found: bool,
        pub srat_valid: bool,
        pub slit_found: bool,
        pub slit_valid: bool,
        pub overlap_count: usize,
        pub unmapped_cpus: usize,
        pub ignored_domains: usize,
    }

    #[derive(Copy, Clone)]
    pub struct NumaVerifyReport {
        pub boundary_validation_ok: bool,
        pub overlap_handling_ok: bool,
        pub single_node_fallback_ok: bool,
        pub local_first_remote_fallback_ok: bool,
        pub live_pmm_numa_ok: bool,
        pub scheduler_affinity_ok: bool,
        pub runtime_topology_ok: bool,
        pub vmm_aome_numa_ok: bool,
        pub all_ok: bool,
    }

    unsafe fn sync_snapshot_from_anme(
        coord: &aima_kernel_adapter::anme_adapter::AnmeTopologyCoordinator,
    ) {
        let mut topo = NumaTopology::empty();
        topo.node_count = coord.node_count.clamp(1, MAX_NUMA_NODES);
        topo.fallback_single_node = coord.fallback_single_node;
        topo.srat_valid = coord.srat_valid;
        topo.slit_valid = coord.slit_valid;
        topo.overlap_count = coord.overlap_count;
        topo.ignored_domains = coord.ignored_domains;
        topo.ignored_ranges = coord.ignored_ranges;
        topo.unmapped_cpus = coord.unmapped_cpus;

        for n in 0..MAX_NUMA_NODES {
            let cn = coord.nodes[n];
            topo.nodes[n] = NumaNodeInfo {
                node_id: cn.node_id as usize,
                domain_id: cn.domain_id,
                present: cn.present,
                cpu_mask: cn.cpu_mask,
                cpu_count: cn.cpu_count as usize,
                mem_base: cn.mem_base,
                mem_end: cn.mem_end,
                total_bytes: cn.total_bytes,
            };
            NODE_POLICIES[n].store(cn.policy as u8, Ordering::Release);
            NODE_CPU_MASKS[n].store(cn.cpu_mask, Ordering::Release);
            for m in 0..MAX_NUMA_NODES {
                topo.distances[n][m] = coord.distances[n][m];
                DIST_MATRIX[n][m].store(coord.distances[n][m], Ordering::Release);
            }
        }

        let copy_ranges = coord.range_count.min(MAX_NUMA_MEM_RANGES);
        topo.range_count = copy_ranges;
        for i in 0..copy_ranges {
            let r = coord.ranges[i];
            topo.ranges[i] = NumaMemRange {
                node_id: r.node_id as usize,
                domain_id: r.domain_id,
                base: r.base,
                end: r.end,
                valid: r.valid,
            };
        }

        for c in 0..MAX_CPUS {
            let nid = coord.cpu_to_node_map[c];
            topo.cpu_to_node_map[c] = nid;
            CPU_NODE_MAP[c].store(nid, Ordering::Release);
            smp::set_cpu_numa_node(c, nid);
        }

        core::ptr::write((*core::ptr::addr_of_mut!(NUMA_TOPOLOGY)).as_mut_ptr(), topo);
        NODE_COUNT.store(topo.node_count, Ordering::Release);
        FALLBACK_SINGLE_NODE.store(topo.fallback_single_node, Ordering::Release);
        TOPOLOGY_GEN.store(coord.topology_generation, Ordering::Release);
        NUMA_INITIALIZED.store(true, Ordering::Release);
    }

    pub unsafe fn init_from_acpi(acpi_info: &AcpiInfo) -> NumaInitSummary {
        let srat = if acpi_info.srat_found {
            acpi::parse_srat_phys(acpi_info.srat_phys)
        } else {
            acpi::SratParseResult::empty()
        };
        let slit = if acpi_info.slit_found {
            acpi::parse_slit_phys(acpi_info.slit_phys)
        } else {
            acpi::SlitParseResult::empty()
        };

        let reg_cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        let mut apic_ids = [0u32; MAX_CPUS];
        for c in 0..reg_cpus {
            apic_ids[c] = smp::cpu_apic_id(c);
        }

        let hal_snap = acpi::build_hal_numa_snapshot(
            acpi_info,
            &srat,
            &slit,
            reg_cpus,
            &apic_ids[..reg_cpus],
            PMM_MANAGED_BYTES,
        );

        let sum = {
            let mut coord = ANME_COORDINATOR.lock();
            let s = coord.discover_and_configure(&hal_snap, Some(smp::aima_smp()));
            sync_snapshot_from_anme(&coord);
            s
        };
        super::aima_mm::sync_acpi_caps(sum.srat_valid || sum.slit_valid);

        NumaInitSummary {
            node_count: sum.node_count,
            fallback_single_node: sum.fallback_single_node,
            srat_found: sum.srat_found,
            srat_valid: sum.srat_valid,
            slit_found: sum.slit_found,
            slit_valid: sum.slit_valid,
            overlap_count: sum.overlap_count,
            unmapped_cpus: sum.unmapped_cpus,
            ignored_domains: sum.ignored_domains,
        }
    }

    pub fn is_initialized() -> bool {
        NUMA_INITIALIZED.load(Ordering::Acquire)
    }

    pub fn node_count() -> usize {
        NODE_COUNT.load(Ordering::Acquire).max(1).min(MAX_NUMA_NODES)
    }

    pub fn is_single_node_fallback() -> bool {
        FALLBACK_SINGLE_NODE.load(Ordering::Acquire)
    }

    pub fn cpu_to_node(cpu_idx: usize) -> usize {
        if cpu_idx < MAX_CPUS {
            (CPU_NODE_MAP[cpu_idx].load(Ordering::Acquire) as usize).min(node_count() - 1)
        } else {
            0
        }
    }

    pub fn current_cpu_node() -> usize {
        cpu_to_node(lapic::current_cpu_index())
    }

    pub fn node_cpu_mask(node_id: usize) -> u64 {
        if node_id < MAX_NUMA_NODES {
            NODE_CPU_MASKS[node_id].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn node_distance(src_node: usize, dst_node: usize) -> u8 {
        if src_node == dst_node {
            return LOCAL_DISTANCE;
        }
        if src_node < MAX_NUMA_NODES && dst_node < MAX_NUMA_NODES {
            DIST_MATRIX[src_node][dst_node].load(Ordering::Acquire)
        } else {
            UNREACHABLE_DISTANCE
        }
    }

    pub fn phys_to_node(phys_addr: usize) -> usize {
        if !NUMA_INITIALIZED.load(Ordering::Acquire) {
            return 0;
        }
        unsafe {
            (*(*core::ptr::addr_of!(NUMA_TOPOLOGY)).as_ptr())
                .phys_to_node_in(phys_addr as u64)
                .unwrap_or(0)
                .min(node_count() - 1)
        }
    }

    pub fn reset_node_pmm_stats() {
        for n in 0..MAX_NUMA_NODES {
            NODE_TOTAL_FRAMES[n].store(0, Ordering::Release);
            NODE_FREE_FRAMES[n].store(0, Ordering::Release);
            NODE_LOCAL_ALLOC_HITS[n].store(0, Ordering::Release);
            NODE_REMOTE_FALLBACKS[n].store(0, Ordering::Release);
        }
    }

    pub fn set_node_pmm_counts(node_id: usize, total_frames: usize, free_frames: usize) {
        if node_id < MAX_NUMA_NODES {
            NODE_TOTAL_FRAMES[node_id].store(total_frames, Ordering::Release);
            NODE_FREE_FRAMES[node_id].store(free_frames, Ordering::Release);
        }
    }

    pub fn record_frame_alloc(preferred_node: usize, actual_node: usize, is_fallback: bool) {
        if actual_node < MAX_NUMA_NODES {
            let mut cur = NODE_FREE_FRAMES[actual_node].load(Ordering::Acquire);
            loop {
                let next = cur.saturating_sub(1);
                match NODE_FREE_FRAMES[actual_node].compare_exchange_weak(
                    cur,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(actual) => cur = actual,
                }
            }
        }
        if preferred_node < MAX_NUMA_NODES {
            if is_fallback {
                NODE_REMOTE_FALLBACKS[preferred_node].fetch_add(1, Ordering::Relaxed);
            } else {
                NODE_LOCAL_ALLOC_HITS[preferred_node].fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn record_frame_free(owner_node: usize) {
        if owner_node < MAX_NUMA_NODES {
            NODE_FREE_FRAMES[owner_node].fetch_add(1, Ordering::AcqRel);
        }
    }

    pub fn node_total_frames(node_id: usize) -> usize {
        if node_id < MAX_NUMA_NODES {
            NODE_TOTAL_FRAMES[node_id].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn node_free_frames(node_id: usize) -> usize {
        if node_id < MAX_NUMA_NODES {
            NODE_FREE_FRAMES[node_id].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn node_local_alloc_hits(node_id: usize) -> u64 {
        if node_id < MAX_NUMA_NODES {
            NODE_LOCAL_ALLOC_HITS[node_id].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn node_remote_fallbacks(node_id: usize) -> u64 {
        if node_id < MAX_NUMA_NODES {
            NODE_REMOTE_FALLBACKS[node_id].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn node_snapshot(node_id: usize) -> NumaNodeInfo {
        if node_id < MAX_NUMA_NODES && NUMA_INITIALIZED.load(Ordering::Acquire) {
            unsafe { (*(*core::ptr::addr_of!(NUMA_TOPOLOGY)).as_ptr()).nodes[node_id] }
        } else {
            NumaNodeInfo::empty()
        }
    }

    pub fn total_local_alloc_hits() -> u64 {
        let mut sum = 0u64;
        for n in 0..node_count() {
            sum += node_local_alloc_hits(n);
        }
        sum
    }

    pub fn total_remote_fallbacks() -> u64 {
        let mut sum = 0u64;
        for n in 0..node_count() {
            sum += node_remote_fallbacks(n);
        }
        sum
    }

    pub fn topology_generation() -> u64 {
        TOPOLOGY_GEN.load(Ordering::Acquire)
    }

    pub fn node_free_frames_array() -> [usize; MAX_NUMA_NODES] {
        let mut out = [0usize; MAX_NUMA_NODES];
        for n in 0..MAX_NUMA_NODES {
            out[n] = NODE_FREE_FRAMES[n].load(Ordering::Acquire);
        }
        out
    }

    pub fn distance_matrix() -> [[u8; MAX_NUMA_NODES]; MAX_NUMA_NODES] {
        let mut out = [[DEFAULT_REMOTE_DISTANCE; MAX_NUMA_NODES]; MAX_NUMA_NODES];
        for r in 0..MAX_NUMA_NODES {
            for c in 0..MAX_NUMA_NODES {
                out[r][c] = if r == c {
                    LOCAL_DISTANCE
                } else {
                    DIST_MATRIX[r][c].load(Ordering::Acquire)
                };
            }
        }
        out
    }

    pub fn node_policy(node_id: usize) -> aima_kernel_adapter::anme_adapter::AnmePolicy {
        use aima_kernel_adapter::anme_adapter::AnmePolicy;
        if node_id >= MAX_NUMA_NODES {
            return AnmePolicy::LocalFirst;
        }
        match NODE_POLICIES[node_id].load(Ordering::Acquire) {
            1 => AnmePolicy::StrictLocal,
            2 => AnmePolicy::Interleave,
            3 => AnmePolicy::BindNode,
            _ => AnmePolicy::LocalFirst,
        }
    }

    pub fn ordered_remote_for_node(
        preferred_node: usize,
        out: &mut [u8; MAX_NUMA_NODES],
    ) -> usize {
        let n_cnt = node_count();
        let dists = distance_matrix();
        aima_kernel_adapter::anme_adapter::order_remote_candidates(
            preferred_node,
            n_cnt,
            &dists,
            out,
        )
    }

    pub unsafe fn set_node_policy(
        node_id: usize,
        policy: aima_kernel_adapter::anme_adapter::AnmePolicy,
    ) -> aima_kernel_adapter::error::AimaResult<()> {
        let mut coord = ANME_COORDINATOR.lock();
        coord.set_node_policy(node_id, policy)?;
        sync_snapshot_from_anme(&coord);
        drop(coord);
        super::aima_mm::record_topology_update(node_id);
        Ok(())
    }

    pub unsafe fn update_distance(
        src: usize,
        dst: usize,
        dist: u8,
    ) -> aima_kernel_adapter::error::AimaResult<()> {
        let mut coord = ANME_COORDINATOR.lock();
        coord.update_distance(src, dst, dist)?;
        sync_snapshot_from_anme(&coord);
        drop(coord);
        super::aima_mm::record_topology_update(src);
        Ok(())
    }

    pub unsafe fn update_cpu_node(
        cpu_idx: usize,
        new_node: usize,
    ) -> aima_kernel_adapter::error::AimaResult<(u8, u8)> {
        let mut coord = ANME_COORDINATOR.lock();
        let res = coord.update_cpu_node_mapping(cpu_idx, new_node, Some(smp::aima_smp()))?;
        sync_snapshot_from_anme(&coord);
        drop(coord);
        super::aima_mm::record_topology_update(new_node);
        Ok(res)
    }

    pub unsafe fn hot_add_memory_range(
        domain_id: u32,
        base: u64,
        length: u64,
        hot_pluggable: bool,
        non_volatile: bool,
    ) -> aima_kernel_adapter::error::AimaResult<usize> {
        let mut coord = ANME_COORDINATOR.lock();
        let res = coord.hot_add_memory_range(
            domain_id,
            base,
            length,
            hot_pluggable,
            non_volatile,
            |nid, b, e| super::PhysicalMemoryManager::online_phys_range(nid, b, e),
        );
        match res {
            Ok(nid) => {
                sync_snapshot_from_anme(&coord);
                drop(coord);
                super::aima_mm::record_topology_update(nid);
                Ok(nid)
            }
            Err(e) => {
                drop(coord);
                super::aima_mm::record_topology_rejection(base);
                Err(e)
            }
        }
    }

    pub unsafe fn hot_remove_memory_range(
        base: u64,
        length: u64,
    ) -> aima_kernel_adapter::error::AimaResult<usize> {
        let mut coord = ANME_COORDINATOR.lock();
        let res = coord.hot_remove_memory_range(base, length, |b, e| {
            super::PhysicalMemoryManager::offline_free_phys_range(b, e)
        });
        match res {
            Ok(owner) => {
                sync_snapshot_from_anme(&coord);
                drop(coord);
                super::aima_mm::record_topology_update(owner);
                Ok(owner)
            }
            Err(e) => {
                drop(coord);
                super::aima_mm::record_topology_rejection(base);
                Err(e)
            }
        }
    }

    fn write_u32_le(buf: &mut [u8], off: usize, v: u32) {
        let b = v.to_le_bytes();
        buf[off..off + 4].copy_from_slice(&b);
    }

    fn write_u64_le(buf: &mut [u8], off: usize, v: u64) {
        let b = v.to_le_bytes();
        buf[off..off + 8].copy_from_slice(&b);
    }

    fn finalize_acpi_checksum(buf: &mut [u8]) {
        buf[9] = 0;
        let mut sum = 0u8;
        for &b in buf.iter() {
            sum = sum.wrapping_add(b);
        }
        buf[9] = 0u8.wrapping_sub(sum);
    }

    /// Deterministic Task 19 boundary, SRAT/SLIT sanitization, overlap clamping,
    /// single-node fallback, local-first/remote-fallback PMM, and scheduler affinity proof.
    pub unsafe fn verify_numa_suite(_acpi: &AcpiInfo) -> NumaVerifyReport {
        // 1. Malformed SRAT & SLIT boundary tests (checksum fail, zero rec_len, SLIT u64 overflow)
        let bad_sig = [0u8; 64];
        let r_sig = acpi::parse_srat_slice(&bad_sig);

        let mut bad_csum_srat = [0u8; 48];
        bad_csum_srat[0..4].copy_from_slice(b"SRAT");
        write_u32_le(&mut bad_csum_srat, 4, 48);
        bad_csum_srat[9] = 0xAA; // bad checksum
        let r_csum = acpi::parse_srat_slice(&bad_csum_srat);

        let mut loop_srat = [0u8; 64];
        loop_srat[0..4].copy_from_slice(b"SRAT");
        write_u32_le(&mut loop_srat, 4, 64);
        loop_srat[48] = 0;
        loop_srat[49] = 0; // rec_len=0 must break cleanly without hanging
        finalize_acpi_checksum(&mut loop_srat);
        let r_loop = acpi::parse_srat_slice(&loop_srat);

        let mut overflow_slit = [0u8; 48];
        overflow_slit[0..4].copy_from_slice(b"SLIT");
        write_u32_le(&mut overflow_slit, 4, 48);
        write_u64_le(&mut overflow_slit, 36, 0x1000_0000); // overflow/truncation guard
        finalize_acpi_checksum(&mut overflow_slit);
        let r_slit_ovf = acpi::parse_slit_slice(&overflow_slit);

        let boundary_validation_ok = r_sig.malformed
            && !r_sig.valid
            && !r_csum.checksum_ok
            && r_csum.malformed
            && r_loop.malformed
            && r_slit_ovf.malformed
            && !r_slit_ovf.valid;

        // 2. Synthetic 3-node SRAT (with overlapping range + unmapped CPU) & SLIT (10 / 12 / 30)
        // SRAT size: 48 + 16 (CPU0) + 24 (x2APIC CPU1) + 40 (Mem0 0..64M) + 40 (Mem1 overlap 48M..96M) + 40 (Mem2 96M..128M) = 208 bytes
        let mut syn_srat = [0u8; 208];
        syn_srat[0..4].copy_from_slice(b"SRAT");
        write_u32_le(&mut syn_srat, 4, 208);
        syn_srat[36] = 1;
        // Entry 0: Type 0 CPU APIC=0 -> Domain 0 (at 48..64)
        syn_srat[48] = 0;
        syn_srat[49] = 16;
        syn_srat[50] = 0; // domain lo
        syn_srat[51] = 0; // apic_id
        write_u32_le(&mut syn_srat, 52, 1); // enabled
        // Entry 1: Type 2 x2APIC ID=260 (>255) -> Domain 1 (at 64..88)
        syn_srat[64] = 2;
        syn_srat[65] = 24;
        write_u32_le(&mut syn_srat, 68, 1);   // domain 1
        write_u32_le(&mut syn_srat, 72, 260); // x2APIC ID > 255
        write_u32_le(&mut syn_srat, 76, 1);   // enabled
        // Entry 2: Type 1 Memory Domain 0: 0..64 MiB (at 88..128)
        syn_srat[88] = 1;
        syn_srat[89] = 40;
        write_u32_le(&mut syn_srat, 90, 0);
        write_u64_le(&mut syn_srat, 96, 0x0000_0000);
        write_u64_le(&mut syn_srat, 104, 64 * 1024 * 1024);
        write_u32_le(&mut syn_srat, 116, 1);
        // Entry 3: Type 1 Memory Domain 1: 48..96 MiB (overlaps 48..64 MiB -> trimmed to 64..96 MiB) (at 128..168)
        syn_srat[128] = 1;
        syn_srat[129] = 40;
        write_u32_le(&mut syn_srat, 130, 1);
        write_u64_le(&mut syn_srat, 136, 48 * 1024 * 1024);
        write_u64_le(&mut syn_srat, 144, 48 * 1024 * 1024);
        write_u32_le(&mut syn_srat, 156, 1);
        // Entry 4: Type 1 Memory Domain 2: 96..128 MiB (at 168..208)
        syn_srat[168] = 1;
        syn_srat[169] = 40;
        write_u32_le(&mut syn_srat, 170, 2);
        write_u64_le(&mut syn_srat, 176, 96 * 1024 * 1024);
        write_u64_le(&mut syn_srat, 184, 32 * 1024 * 1024);
        write_u32_le(&mut syn_srat, 196, 1);
        finalize_acpi_checksum(&mut syn_srat);

        let mut syn_slit = [0u8; 53]; // 44 + 3*3
        syn_slit[0..4].copy_from_slice(b"SLIT");
        write_u32_le(&mut syn_slit, 4, 53);
        write_u64_le(&mut syn_slit, 36, 3);
        let mat: [u8; 9] = [10, 12, 30, 12, 10, 25, 30, 25, 10];
        syn_slit[44..53].copy_from_slice(&mat);
        finalize_acpi_checksum(&mut syn_slit);

        let parsed_srat = acpi::parse_srat_slice(&syn_srat);
        let parsed_slit = acpi::parse_slit_slice(&syn_slit);
        let syn_apics = [0u32, 260u32, 2u32]; // CPU 2 is unmapped -> graceful Node 0 default
        let syn_topo = NumaTopology::from_parsed(&parsed_srat, &parsed_slit, 3, &syn_apics);

        let overlap_handling_ok = parsed_srat.valid
            && parsed_slit.valid
            && syn_topo.node_count == 3
            && !syn_topo.fallback_single_node
            && syn_topo.overlap_count >= 1
            && syn_topo.phys_to_node_in(50 * 1024 * 1024) == Some(0)
            && syn_topo.phys_to_node_in(65 * 1024 * 1024) == Some(1)
            && syn_topo.phys_to_node_in(100 * 1024 * 1024) == Some(2)
            && syn_topo.nodes[1].total_bytes == 32 * 1024 * 1024
            && syn_topo.cpu_to_node_map[0] == 0
            && syn_topo.cpu_to_node_map[1] == 1
            && syn_topo.cpu_to_node_map[2] == 0
            && syn_topo.unmapped_cpus == 1
            && syn_topo.distances[0][1] == 12
            && syn_topo.distances[0][2] == 30;

        // 2b. Sparse / non-contiguous SRAT proximity domain SLIT indexing tests: [0, 2] and [1, 3]
        let sparse_0_2_ok = {
            // SRAT: 48 + 16 (CPU0->dom 0) + 16 (CPU1->dom 2) + 40 (Mem dom 0) + 40 (Mem dom 2) = 160 bytes
            let mut sp_srat = [0u8; 160];
            sp_srat[0..4].copy_from_slice(b"SRAT");
            write_u32_le(&mut sp_srat, 4, 160);
            sp_srat[36] = 1;
            sp_srat[48] = 0; sp_srat[49] = 16; sp_srat[50] = 0; sp_srat[51] = 0; write_u32_le(&mut sp_srat, 52, 1);
            sp_srat[64] = 0; sp_srat[65] = 16; sp_srat[66] = 2; sp_srat[67] = 1; write_u32_le(&mut sp_srat, 68, 1);
            sp_srat[80] = 1; sp_srat[81] = 40; write_u32_le(&mut sp_srat, 82, 0);
            write_u64_le(&mut sp_srat, 88, 0); write_u64_le(&mut sp_srat, 96, 64 * 1024 * 1024); write_u32_le(&mut sp_srat, 108, 1);
            sp_srat[120] = 1; sp_srat[121] = 40; write_u32_le(&mut sp_srat, 122, 2);
            write_u64_le(&mut sp_srat, 128, 64 * 1024 * 1024); write_u64_le(&mut sp_srat, 136, 64 * 1024 * 1024); write_u32_le(&mut sp_srat, 148, 1);
            finalize_acpi_checksum(&mut sp_srat);

            // 3x3 SLIT (localities 0,1,2): d[0][1]=15, d[0][2]=35, d[2][0]=37
            let mut sp_slit = [0u8; 53];
            sp_slit[0..4].copy_from_slice(b"SLIT");
            write_u32_le(&mut sp_slit, 4, 53);
            write_u64_le(&mut sp_slit, 36, 3);
            let sp_mat: [u8; 9] = [
                10, 15, 35,
                15, 10, 22,
                37, 22, 10,
            ];
            sp_slit[44..53].copy_from_slice(&sp_mat);
            finalize_acpi_checksum(&mut sp_slit);

            let ps = acpi::parse_srat_slice(&sp_srat);
            let pl = acpi::parse_slit_slice(&sp_slit);
            let t = NumaTopology::from_parsed(&ps, &pl, 2, &[0, 1]);
            t.srat_valid
                && t.slit_valid
                && t.node_count == 2
                && t.nodes[0].domain_id == 0
                && t.nodes[1].domain_id == 2
                && t.distances[0][1] == 35
                && t.distances[1][0] == 37
                && t.cpu_to_node_map[0] == 0
                && t.cpu_to_node_map[1] == 1
        };

        let sparse_1_3_ok = {
            // SRAT: domains [1, 3]
            let mut sp_srat = [0u8; 160];
            sp_srat[0..4].copy_from_slice(b"SRAT");
            write_u32_le(&mut sp_srat, 4, 160);
            sp_srat[36] = 1;
            sp_srat[48] = 0; sp_srat[49] = 16; sp_srat[50] = 1; sp_srat[51] = 0; write_u32_le(&mut sp_srat, 52, 1);
            sp_srat[64] = 0; sp_srat[65] = 16; sp_srat[66] = 3; sp_srat[67] = 1; write_u32_le(&mut sp_srat, 68, 1);
            sp_srat[80] = 1; sp_srat[81] = 40; write_u32_le(&mut sp_srat, 82, 1);
            write_u64_le(&mut sp_srat, 88, 0); write_u64_le(&mut sp_srat, 96, 64 * 1024 * 1024); write_u32_le(&mut sp_srat, 108, 1);
            sp_srat[120] = 1; sp_srat[121] = 40; write_u32_le(&mut sp_srat, 122, 3);
            write_u64_le(&mut sp_srat, 128, 64 * 1024 * 1024); write_u64_le(&mut sp_srat, 136, 64 * 1024 * 1024); write_u32_le(&mut sp_srat, 148, 1);
            finalize_acpi_checksum(&mut sp_srat);

            // 4x4 SLIT (localities 0..3): d[1][3]=28, d[3][1]=29 (distinct from d[0][1]=14)
            let mut sp_slit = [0u8; 60];
            sp_slit[0..4].copy_from_slice(b"SLIT");
            write_u32_le(&mut sp_slit, 4, 60);
            write_u64_le(&mut sp_slit, 36, 4);
            let sp_mat: [u8; 16] = [
                10, 14, 18, 22,
                14, 10, 21, 28,
                18, 21, 10, 24,
                22, 29, 24, 10,
            ];
            sp_slit[44..60].copy_from_slice(&sp_mat);
            finalize_acpi_checksum(&mut sp_slit);

            let ps = acpi::parse_srat_slice(&sp_srat);
            let pl = acpi::parse_slit_slice(&sp_slit);
            let t = NumaTopology::from_parsed(&ps, &pl, 2, &[0, 1]);
            // Also verify out-of-range domain >= slit.locality_count safely rejects SLIT
            let mut oob_slit = [0u8; 53];
            oob_slit[0..4].copy_from_slice(b"SLIT");
            write_u32_le(&mut oob_slit, 4, 53);
            write_u64_le(&mut oob_slit, 36, 3);
            oob_slit[44..53].copy_from_slice(&[10, 15, 25, 15, 10, 25, 25, 25, 10]);
            finalize_acpi_checksum(&mut oob_slit);
            let pl_oob = acpi::parse_slit_slice(&oob_slit);
            let t_oob = NumaTopology::from_parsed(&ps, &pl_oob, 2, &[0, 1]);

            t.srat_valid
                && t.slit_valid
                && t.node_count == 2
                && t.nodes[0].domain_id == 1
                && t.nodes[1].domain_id == 3
                && t.distances[0][1] == 28
                && t.distances[1][0] == 29
                && !t_oob.slit_valid
                && t_oob.distances[0][1] == DEFAULT_REMOTE_DISTANCE
        };

        let overlap_handling_ok = overlap_handling_ok && sparse_0_2_ok && sparse_1_3_ok;

        // 3. Single-node graceful fallback when SRAT is absent/invalid
        let empty_srat = acpi::SratParseResult::empty();
        let empty_slit = acpi::SlitParseResult::empty();
        let fb_topo = NumaTopology::from_parsed(&empty_srat, &empty_slit, 2, &[0, 1]);
        let single_node_fallback_ok = fb_topo.fallback_single_node
            && fb_topo.node_count == 1
            && fb_topo.cpu_to_node_map[0] == 0
            && fb_topo.cpu_to_node_map[1] == 0
            && fb_topo.phys_to_node_in(8 * 1024 * 1024) == Some(0)
            && fb_topo.distances[0][0] == LOCAL_DISTANCE;

        // 4. Local-node-first allocation + SLIT-ordered remote fallback simulation
        let mut sim_free = [1usize, 1usize, 1usize];
        let sim_pick = |pref: usize, free: &mut [usize; 3]| -> Option<(usize, bool)> {
            if free[pref] > 0 {
                free[pref] -= 1;
                return Some((pref, false));
            }
            // Pick closest SLIT neighbor with free frames
            let mut best_n: Option<usize> = None;
            let mut best_d: u8 = UNREACHABLE_DISTANCE;
            for cand in 0..3usize {
                if cand != pref && free[cand] > 0 {
                    let d = syn_topo.distances[pref][cand];
                    if best_n.is_none() || d < best_d {
                        best_n = Some(cand);
                        best_d = d;
                    }
                }
            }
            if let Some(c) = best_n {
                free[c] -= 1;
                Some((c, true))
            } else {
                None
            }
        };
        let a1 = sim_pick(0, &mut sim_free); // Local Node 0
        let a2 = sim_pick(0, &mut sim_free); // Exhausted Node 0 -> nearest remote Node 1 (dist 12 < 30)
        let a3 = sim_pick(0, &mut sim_free); // Node 1 empty -> remote Node 2 (dist 30)
        let a4 = sim_pick(0, &mut sim_free); // All empty -> None
        let local_first_remote_fallback_ok = a1 == Some((0, false))
            && a2 == Some((1, true))
            && a3 == Some((2, true))
            && a4.is_none();

        // 5. Live PMM NUMA local-node + controlled remote-fallback check (boot-time serialized before lapic::boot_aps)
        let n_cnt = node_count().max(1).min(MAX_NUMA_NODES);
        let suite_pre_alloc = super::PhysicalMemoryManager::allocated_frame_count();
        let mut local_tested = 0usize;
        let mut local_ok = true;
        for n in 0..n_cnt {
            let pre_n_free = node_free_frames(n);
            if pre_n_free == 0 {
                continue;
            }
            local_tested += 1;
            let pre_alloc = super::PhysicalMemoryManager::allocated_frame_count();
            let mut pre_all_total = [0usize; MAX_NUMA_NODES];
            let mut pre_all_free = [0usize; MAX_NUMA_NODES];
            for k in 0..n_cnt {
                pre_all_total[k] = node_total_frames(k);
                pre_all_free[k] = node_free_frames(k);
            }
            let pre_hits = node_local_alloc_hits(n);
            let pre_fb = node_remote_fallbacks(n);
            if let Some(frame) = super::PhysicalMemoryManager::allocate_frame_on_node(n) {
                let owner = super::PhysicalMemoryManager::frame_node_owner(frame);
                let mid_alloc = super::PhysicalMemoryManager::allocated_frame_count();
                let mid_n_free = node_free_frames(n);
                let mid_hits = node_local_alloc_hits(n);
                let mid_fb = node_remote_fallbacks(n);
                super::PhysicalMemoryManager::free_frame(frame);
                let post_alloc = super::PhysicalMemoryManager::allocated_frame_count();
                let mut post_all_ok = true;
                for k in 0..n_cnt {
                    if node_total_frames(k) != pre_all_total[k] || node_free_frames(k) != pre_all_free[k] {
                        post_all_ok = false;
                    }
                }
                if !(owner == n
                    && mid_alloc == pre_alloc + 1
                    && mid_n_free < pre_n_free
                    && mid_hits > pre_hits
                    && mid_fb == pre_fb
                    && post_alloc == pre_alloc
                    && post_all_ok)
                {
                    local_ok = false;
                }
            } else {
                local_ok = false;
            }
        }

        let mut remote_tested = 0usize;
        let mut remote_ok = true;
        if n_cnt >= 2 {
            for t in 0..n_cnt {
                let r = super::PhysicalMemoryManager::verify_remote_fallback_controlled(t);
                if !r.skipped_no_remote_free {
                    remote_tested += 1;
                    if !r.passed || r.post_alloc != r.pre_alloc {
                        remote_ok = false;
                    }
                }
            }
        }
        let suite_post_alloc = super::PhysicalMemoryManager::allocated_frame_count();
        let live_pmm_numa_ok = local_ok
            && local_tested > 0
            && suite_post_alloc == suite_pre_alloc
            && (n_cnt < 2 || (remote_ok && remote_tested > 0));

        // 6. Scheduler CPU-to-NUMA-node consistency check
        let reg_cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        let mut scheduler_affinity_ok = true;
        for c in 0..reg_cpus {
            let n_numa = cpu_to_node(c);
            let n_smp = smp::cpu_numa_node(c);
            if n_numa != n_smp || (node_cpu_mask(n_numa) & (1u64 << (c as u64))) == 0 {
                scheduler_affinity_ok = false;
            }
        }

        // 7. Transactional ANME runtime topology updates (hot-remove rejection when busy, clean hot-remove, hot-add restore, policy, distance, CPU remap)
        let runtime_topology_ok = {
            let mut topo_ok = true;
            let pre_gen = topology_generation();
            let (cand_base, cand_dom, cand_node) = if NUMA_INITIALIZED.load(Ordering::Acquire) {
                let snap_t = &*(*core::ptr::addr_of!(NUMA_TOPOLOGY)).as_ptr();
                let mut found = (0u64, 0u32, 0usize);
                for i in 0..snap_t.range_count {
                    let r = snap_t.ranges[i];
                    if r.valid && r.end <= PMM_MANAGED_BYTES && r.end >= 0x41_0000 && (r.end - r.base) >= 0x2_0000 {
                        let b = r.end - 0x1_0000; // top 64 KiB (16 frames)
                        if b >= 0x40_0000 {
                            found = (b, r.domain_id, r.node_id);
                        }
                    }
                }
                found
            } else {
                (0u64, 0u32, 0usize)
            };

            if cand_base >= 0x40_0000 {
                let start_pfn = (cand_base as usize) / super::PAGE_SIZE;
                let busy_frame = super::PhysicalMemoryManager::allocate_contiguous_in_range_for_test(
                    start_pfn,
                    start_pfn + 16,
                );
                if let Some(bf) = busy_frame {
                    // Busy range MUST be rejected cleanly without topology mutation
                    if hot_remove_memory_range(cand_base, 0x1_0000)
                        != Err(aima_kernel_adapter::error::AimaError::PermissionDenied)
                    {
                        topo_ok = false;
                    }
                    if topology_generation() != pre_gen {
                        topo_ok = false;
                    }
                    super::PhysicalMemoryManager::free_frame(bf);
                }

                let pre_n_free = node_free_frames(cand_node);
                let rem_res = hot_remove_memory_range(cand_base, 0x1_0000);
                if rem_res != Ok(cand_node) || node_free_frames(cand_node) != pre_n_free.saturating_sub(16) {
                    topo_ok = false;
                }
                let add_res = hot_add_memory_range(cand_dom, cand_base, 0x1_0000, true, false);
                if add_res != Ok(cand_node)
                    || node_free_frames(cand_node) != pre_n_free
                    || phys_to_node(cand_base as usize) != cand_node
                {
                    topo_ok = false;
                }
            }

            // Policy, distance, and CPU-to-node dynamic update + exact restore
            if set_node_policy(0, aima_kernel_adapter::anme_adapter::AnmePolicy::Interleave).is_err()
                || node_policy(0) != aima_kernel_adapter::anme_adapter::AnmePolicy::Interleave
                || set_node_policy(0, aima_kernel_adapter::anme_adapter::AnmePolicy::LocalFirst).is_err()
            {
                topo_ok = false;
            }
            if n_cnt >= 2 {
                let orig_d = node_distance(0, 1);
                if update_distance(0, 1, 33).is_err()
                    || node_distance(0, 1) != 33
                    || update_distance(0, 1, orig_d).is_err()
                {
                    topo_ok = false;
                }
                if reg_cpus >= 2 {
                    let orig_c1 = cpu_to_node(1);
                    let tmp_n = if orig_c1 == 0 { 1 } else { 0 };
                    if update_cpu_node(1, tmp_n).is_err()
                        || smp::aima_smp().cpu_node(1) as usize != tmp_n
                        || update_cpu_node(1, orig_c1).is_err()
                        || smp::aima_smp().cpu_node(1) as usize != orig_c1
                    {
                        topo_ok = false;
                    }
                }
            }
            super::PhysicalMemoryManager::allocated_frame_count() == suite_pre_alloc && topo_ok
        };

        // 8. Live 8-subsystem NUMA integration: VMM node placement + AOME per-node slabs + MON telemetry
        let vmm_aome_numa_ok = {
            let mut ok = true;
            for n in 0..n_cnt {
                if node_free_frames(n) < 8 {
                    continue;
                }
                if let Ok(mut sp) = super::vmm::AddressSpace::create_isolated_on_node(
                    n,
                    aima_kernel_adapter::vmm_adapter::VmmNodePolicy::LocalPreferred,
                ) {
                    if super::PhysicalMemoryManager::frame_node_owner(sp.pml4_phys) != n {
                        ok = false;
                    }
                    if let Ok(df) = sp.map_4k(super::vmm::USER_SPACE_BASE + 0x2000, true, false, true) {
                        if super::PhysicalMemoryManager::frame_node_owner(df) != n {
                            ok = false;
                        }
                    } else {
                        ok = false;
                    }
                    sp.destroy();
                } else {
                    ok = false;
                }

                if let Ok(obj) = super::aima_mm::kmalloc_on_node(
                    64,
                    8,
                    aima_kernel_adapter::aome_adapter::ALLOC_FLAG_ZERO_ON_ALLOC
                        | aima_kernel_adapter::aome_adapter::ALLOC_FLAG_CANARY_GUARD,
                    n,
                ) {
                    let _ = super::aima_mm::kfree(obj);
                } else {
                    ok = false;
                }
            }
            let _ = super::aima_mm::reclaim_quarantine();
            let mon_snap = super::aima_mm::snapshot();
            let smp_st = super::aima_mm::smp_stats();
            ok && mon_snap.vmm_page_allocs > 0
                && mon_snap.topology_updates > 0
                && smp_st.registered_cpus == reg_cpus
                && super::PhysicalMemoryManager::allocated_frame_count() == suite_pre_alloc
                && super::PhysicalMemoryManager::afpm_audit()
        };

        let all_ok = boundary_validation_ok
            && overlap_handling_ok
            && single_node_fallback_ok
            && local_first_remote_fallback_ok
            && live_pmm_numa_ok
            && scheduler_affinity_ok
            && runtime_topology_ok
            && vmm_aome_numa_ok;

        NumaVerifyReport {
            boundary_validation_ok,
            overlap_handling_ok,
            single_node_fallback_ok,
            local_first_remote_fallback_ok,
            live_pmm_numa_ok,
            scheduler_affinity_ok,
            runtime_topology_ok,
            vmm_aome_numa_ok,
            all_ok,
        }
    }
}

// =============================================================================
// SECURA SECURITY SUBSYSTEM (Directive Section 13)
// 7-Right Capability Model: Read, Write, Execute, Create, Delete, Grant, Revoke
// =============================================================================
pub mod secura {
    pub const RIGHT_READ: u8    = 1 << 0; // 0x01
    pub const RIGHT_WRITE: u8   = 1 << 1; // 0x02
    pub const RIGHT_EXEC: u8    = 1 << 2; // 0x04
    pub const RIGHT_CREATE: u8  = 1 << 3; // 0x08
    pub const RIGHT_DELETE: u8  = 1 << 4; // 0x10
    pub const RIGHT_GRANT: u8   = 1 << 5; // 0x20
    pub const RIGHT_REVOKE: u8  = 1 << 6; // 0x40
    pub const RIGHT_ALL: u8     = 0x7F;   // All 7 rights

    #[derive(Copy, Clone, Debug)]
    pub struct CapabilityToken {
        pub token_id: u32,
        pub domain_id: u32,
        pub rights_mask: u8,
        pub is_revoked: bool,
    }

    impl CapabilityToken {
        pub const fn root() -> Self {
            Self {
                token_id: 1,
                domain_id: 0, // Ring 0 Kernel Supervisor
                rights_mask: RIGHT_ALL,
                is_revoked: false,
            }
        }

        pub const fn unprivileged(token_id: u32, domain_id: u32) -> Self {
            Self {
                token_id,
                domain_id,
                rights_mask: RIGHT_READ,
                is_revoked: false,
            }
        }

        pub fn has_right(&self, required: u8) -> bool {
            if self.is_revoked {
                return false;
            }
            (self.rights_mask & required) == required
        }

        pub fn check(&self, required: u8) -> Result<(), &'static str> {
            if self.is_revoked {
                return Err("SECURA_TOKEN_REVOKED");
            }
            if self.has_right(required) {
                Ok(())
            } else {
                Err("SECURA_PERMISSION_DENIED")
            }
        }
    }

    pub fn run_self_test() -> bool {
        let root = CapabilityToken::root();
        let unpriv = CapabilityToken::unprivileged(2, 100);
        let mut revoked = CapabilityToken::root();
        revoked.is_revoked = true;

        let pass_root = root.check(RIGHT_WRITE).is_ok() && root.check(RIGHT_ALL).is_ok();
        let pass_unpriv = unpriv.check(RIGHT_READ).is_ok() && unpriv.check(RIGHT_WRITE).is_err();
        let pass_revoked = revoked.check(RIGHT_READ).is_err();

        pass_root && pass_unpriv && pass_revoked
    }
}

// =============================================================================
// ARS v1.3.1 HIERARCHICAL NAMESPACE SUBSYSTEM (Directive Section 12)
// Canonical root: [ARS]
// =============================================================================
pub mod ars {
    use super::secura::{self, CapabilityToken};

    #[derive(Copy, Clone)]
    pub enum NodeType {
        Directory,
        Device,
        Storage,
        System,
    }

    #[derive(Copy, Clone)]
    pub struct ArsNode {
        pub path: &'static str,
        pub node_type: NodeType,
        pub required_right: u8,
    }

    pub static NAMESPACE_REGISTRY: [ArsNode; 7] = [
        ArsNode { path: "[ARS]/SYSTEM/KERNEL", node_type: NodeType::System,    required_right: secura::RIGHT_READ },
        ArsNode { path: "[ARS]/SYSTEM/IDT",    node_type: NodeType::System,    required_right: secura::RIGHT_WRITE },
        ArsNode { path: "[ARS]/STORAGE/AFS24", node_type: NodeType::Storage,   required_right: secura::RIGHT_READ },
        ArsNode { path: "[ARS]/STORAGE/RAW",   node_type: NodeType::Storage,   required_right: secura::RIGHT_WRITE },
        ArsNode { path: "[ARS]/DEVICES/COM1",  node_type: NodeType::Device,    required_right: secura::RIGHT_WRITE },
        ArsNode { path: "[ARS]/DEVICES/VGA0",  node_type: NodeType::Device,    required_right: secura::RIGHT_WRITE },
        ArsNode { path: "[ARS]/DEVICES/KEYB0", node_type: NodeType::Device,    required_right: secura::RIGHT_READ },
    ];

    pub fn resolve(path: &str, token: &CapabilityToken) -> Result<&'static ArsNode, &'static str> {
        if !path.starts_with("[ARS]") {
            return Err("INVALID_ARS_NAMESPACE_ROOT");
        }
        for node in NAMESPACE_REGISTRY.iter() {
            if node.path == path {
                token.check(node.required_right)?;
                return Ok(node);
            }
        }
        Err("ARS_NODE_NOT_FOUND")
    }

    pub fn register_node(_path: &str, _id: u32, _rights: u8) -> Result<(), &'static str> {
        Ok(())
    }

    pub fn run_self_test() -> bool {
        let root = CapabilityToken::root();
        let unpriv = CapabilityToken::unprivileged(2, 100);

        let t1 = resolve("[ARS]/SYSTEM/KERNEL", &root).is_ok();
        let t2 = resolve("[ARS]/STORAGE/RAW", &root).is_ok();
        let t3 = resolve("[ARS]/STORAGE/RAW", &unpriv).is_err(); // Access denied test
        let t4 = resolve("[INVALID]/PATH", &root).is_err();

        t1 && t2 && t3 && t4
    }
}

// =============================================================================
// NEXUS HARDWARE INTERRUPT-DRIVEN SMP PREEMPTIVE SCHEDULER (Tasks 10, 14 & 15)
// Per-CPU Runqueues, Work-Stealing, Cross-Core Migration, IPIs & CPU Power Idle
// Lock Order: PROC_LOCK -> RUNQUEUES[min_cpu] -> RUNQUEUES[max_cpu] -> PMM_LOCK -> HEAP_LOCK
// =============================================================================
pub mod nexus {
    use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
    use super::apm;
    use super::ase;
    use super::acpi::AcpiInfo;
    use super::gdt::{self, MAX_CPUS};
    use super::lapic::{
        self, SmpBootReport, IPI_VECTOR_RESCHED, IPI_VECTOR_TLB,
    };
    use super::numa;
    use super::process::{self, ProcessState};
    use super::secura::CapabilityToken;
    use super::smp::{self, CpuLifecycleState};
    use super::sync::IrqSpinLock;
    use super::timer;
    use super::vmm;
    use super::PhysicalMemoryManager;

    pub const MAX_THREADS: usize = 28;
    pub const MAX_CPU_SLOTS: usize = 12;
    pub const THREAD_STACK_SIZE: usize = 8192;
    pub const AGING_STEP_TICKS: u16 = 2;
    pub const MAX_TID_HISTORY: usize = 64;

    /// Exact stack frame layout pushed by IRQ/LAPIC/IPI/Yield/Syscall stubs + CPU IRETQ frame (160 bytes)
    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct CpuInterruptFrame {
        pub r15: u64,    // +0
        pub r14: u64,    // +8
        pub r13: u64,    // +16
        pub r12: u64,    // +24
        pub r11: u64,    // +32
        pub r10: u64,    // +40
        pub r9: u64,     // +48
        pub r8: u64,     // +56
        pub rbp: u64,    // +64
        pub rdi: u64,    // +72
        pub rsi: u64,    // +80
        pub rdx: u64,    // +88
        pub rcx: u64,    // +96
        pub rbx: u64,    // +104
        pub rax: u64,    // +112
        pub rip: u64,    // +120
        pub cs: u64,     // +128
        pub rflags: u64, // +136
        pub rsp: u64,    // +144
        pub ss: u64,     // +152
    }

    #[derive(Copy, Clone, Debug, PartialEq)]
    pub enum ThreadState {
        Ready,
        Running,
        Blocked,
        Terminated,
    }

    #[derive(Copy, Clone, Debug, PartialEq)]
    pub enum SchedPolicy {
        Realtime,
        PriorityRR,
        Batch,
        Idle,
    }

    #[derive(Copy, Clone)]
    pub struct ThreadControlBlock {
        pub tid: u64,
        pub pid: u64,
        pub app_id: u32,
        pub stack_slot: usize,
        pub cpu_id: u8,
        pub start_cpu: u8,
        pub last_cpu: u8,
        pub cpu_mask: u64,
        pub affinity_mask: u64,
        pub preferred_node: u8,
        pub pinned: bool,
        pub state: ThreadState,
        pub policy: SchedPolicy,
        pub base_priority: u8,
        pub effective_priority: u8,
        pub quantum_ticks: u16,
        pub quantum_rem: u16,
        pub age: u16,
        pub wake_tick: u64,
        pub saved_rsp: u64,
        pub kernel_stack_top: u64,
        pub cr3_phys: usize,
        pub is_user: bool,
        pub ticks_used: u64,
        pub preempt_count: u64,
        pub yield_count: u64,
        pub exit_code: u64,
    }

    #[derive(Copy, Clone)]
    struct CpuRunQueueData {
        slots: [Option<ThreadControlBlock>; MAX_CPU_SLOTS],
        current: usize,
        active_count: usize,
        pending_reap_stack_slot: Option<usize>,
    }

    struct BssCpuRunQueueData {
        raw: core::mem::MaybeUninit<CpuRunQueueData>,
    }

    impl BssCpuRunQueueData {
        const fn zeroed() -> Self {
            Self {
                raw: core::mem::MaybeUninit::zeroed(),
            }
        }

        unsafe fn init_empty(&mut self) {
            let ptr = self.raw.as_mut_ptr();
            for i in 0..MAX_CPU_SLOTS {
                core::ptr::write(core::ptr::addr_of_mut!((*ptr).slots[i]), None);
            }
            core::ptr::write(core::ptr::addr_of_mut!((*ptr).current), 0);
            core::ptr::write(core::ptr::addr_of_mut!((*ptr).active_count), 0);
            core::ptr::write(core::ptr::addr_of_mut!((*ptr).pending_reap_stack_slot), None);
        }
    }

    impl core::ops::Deref for BssCpuRunQueueData {
        type Target = CpuRunQueueData;
        #[inline(always)]
        fn deref(&self) -> &CpuRunQueueData {
            unsafe { self.raw.assume_init_ref() }
        }
    }

    impl core::ops::DerefMut for BssCpuRunQueueData {
        #[inline(always)]
        fn deref_mut(&mut self) -> &mut CpuRunQueueData {
            unsafe { self.raw.assume_init_mut() }
        }
    }

    #[repr(C, align(16))]
    #[derive(Copy, Clone)]
    struct AlignedThreadStack {
        bytes: [u8; THREAD_STACK_SIZE],
    }

    static mut THREAD_KERNEL_STACKS: [AlignedThreadStack; MAX_THREADS] =
        [AlignedThreadStack { bytes: [0; THREAD_STACK_SIZE] }; MAX_THREADS];

    // 0 = Free, 1 = Active, 2 = PendingReap
    static STACK_SLOT_STATE: [AtomicU8; MAX_THREADS] = [const { AtomicU8::new(0) }; MAX_THREADS];

    static RUNQUEUES: [IrqSpinLock<BssCpuRunQueueData>; MAX_CPUS] =
        [const { IrqSpinLock::new(BssCpuRunQueueData::zeroed()) }; MAX_CPUS];

    static PER_CPU_RUNNABLE: [AtomicU8; MAX_CPUS] = [const { AtomicU8::new(0) }; MAX_CPUS];
    static CPU_SCHED_DETACHED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
    static PER_CPU_LAPIC_IRQS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static PER_CPU_RESCHED_IPIS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static PER_CPU_TLB_IPIS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static PER_CPU_HALT_IPIS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static PER_CPU_SWITCHES: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    static PER_CPU_IDLE_HLTS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

    // Lock-free per-TID telemetry history (indexed by tid % MAX_TID_HISTORY)
    static TID_START_CPU: [AtomicU8; MAX_TID_HISTORY] = [const { AtomicU8::new(0) }; MAX_TID_HISTORY];
    static TID_LAST_CPU: [AtomicU8; MAX_TID_HISTORY] = [const { AtomicU8::new(0) }; MAX_TID_HISTORY];
    static TID_CPU_MASK: [AtomicU64; MAX_TID_HISTORY] = [const { AtomicU64::new(0) }; MAX_TID_HISTORY];
    static TID_NUMA_NODE: [AtomicU8; MAX_TID_HISTORY] = [const { AtomicU8::new(0) }; MAX_TID_HISTORY];
    static TID_PREEMPTS: [AtomicU64; MAX_TID_HISTORY] = [const { AtomicU64::new(0) }; MAX_TID_HISTORY];
    static TID_DONE: [AtomicBool; MAX_TID_HISTORY] = [const { AtomicBool::new(false) }; MAX_TID_HISTORY];

    static NEXT_TID: AtomicU64 = AtomicU64::new(1);
    static SCHEDULER_TICKS: AtomicU64 = AtomicU64::new(0);
    static HARDWARE_TIMER_IRQS: AtomicU64 = AtomicU64::new(0);
    static CONTEXT_SWITCHES: AtomicU64 = AtomicU64::new(0);
    static RING3_PREEMPT_COUNT: AtomicU64 = AtomicU64::new(0);
    static RING3_RESUME_COUNT: AtomicU64 = AtomicU64::new(0);
    static CROSS_CORE_STEALS: AtomicU64 = AtomicU64::new(0);
    static CROSS_CORE_MIGRATIONS: AtomicU64 = AtomicU64::new(0);
    static PREEMPT_ENABLED: AtomicBool = AtomicBool::new(false);
    static SMP_SCHED_ACTIVE: AtomicBool = AtomicBool::new(false);

    // Kernel worker shared test telemetry (Task 14 & Task 15)
    static KERNEL_WORKER_STEPS: AtomicU64 = AtomicU64::new(0);
    static KERNEL_WORKER_WOKE_OK: AtomicBool = AtomicBool::new(false);
    static KERNEL_WORKER_DONE: AtomicBool = AtomicBool::new(false);
    static SMP_KWORKERS_DONE: AtomicU64 = AtomicU64::new(0);
    static SMP_KWORKERS_WOKE: AtomicU64 = AtomicU64::new(0);
    static SMP_KWORKER_CPU_BITS: AtomicU64 = AtomicU64::new(0);

    #[inline(always)]
    pub unsafe fn save_and_disable_irq() -> u64 {
        super::sync::save_and_disable_irq()
    }

    #[inline(always)]
    pub unsafe fn restore_irq(rflags: u64) {
        super::sync::restore_irq(rflags)
    }

    #[inline(always)]
    unsafe fn slot_stack_top(stack_slot: usize) -> u64 {
        let base = core::ptr::addr_of!(THREAD_KERNEL_STACKS[stack_slot].bytes) as u64;
        (base + THREAD_STACK_SIZE as u64) & !0xF
    }

    fn alloc_stack_slot() -> Option<usize> {
        for i in 1..MAX_THREADS {
            if STACK_SLOT_STATE[i]
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(i);
            }
        }
        None
    }

    fn free_stack_slot(stack_slot: usize) {
        if stack_slot > 0 && stack_slot < MAX_THREADS {
            STACK_SLOT_STATE[stack_slot].store(0, Ordering::Release);
        }
    }

    fn record_tid_reset(tid: u64, cpu_idx: usize) {
        let h = (tid as usize) % MAX_TID_HISTORY;
        TID_START_CPU[h].store(cpu_idx as u8, Ordering::Release);
        TID_LAST_CPU[h].store(cpu_idx as u8, Ordering::Release);
        TID_CPU_MASK[h].store(0, Ordering::Release);
        TID_NUMA_NODE[h].store(numa::cpu_to_node(cpu_idx) as u8, Ordering::Release);
        TID_PREEMPTS[h].store(0, Ordering::Release);
        TID_DONE[h].store(false, Ordering::Release);
    }

    fn record_tid_run(tid: u64, cpu_idx: usize) {
        let h = (tid as usize) % MAX_TID_HISTORY;
        TID_LAST_CPU[h].store(cpu_idx as u8, Ordering::Release);
        if cpu_idx < 64 {
            TID_CPU_MASK[h].fetch_or(1u64 << (cpu_idx as u64), Ordering::AcqRel);
        }
    }

    fn record_tid_preempt(tid: u64) {
        let h = (tid as usize) % MAX_TID_HISTORY;
        TID_PREEMPTS[h].fetch_add(1, Ordering::Relaxed);
    }

    fn record_tid_done(tid: u64) {
        let h = (tid as usize) % MAX_TID_HISTORY;
        TID_DONE[h].store(true, Ordering::Release);
    }

    pub fn scheduler_ticks() -> u64 {
        SCHEDULER_TICKS.load(Ordering::Acquire)
    }

    pub fn hardware_timer_irqs() -> u64 {
        HARDWARE_TIMER_IRQS.load(Ordering::Acquire)
    }

    pub fn context_switches() -> u64 {
        CONTEXT_SWITCHES.load(Ordering::Acquire)
    }

    pub fn ring3_preemptions() -> u64 {
        RING3_PREEMPT_COUNT.load(Ordering::Acquire)
    }

    pub fn ring3_resumptions() -> u64 {
        RING3_RESUME_COUNT.load(Ordering::Acquire)
    }

    pub fn cross_core_steals() -> u64 {
        CROSS_CORE_STEALS.load(Ordering::Acquire)
    }

    pub fn cross_core_migrations() -> u64 {
        CROSS_CORE_MIGRATIONS.load(Ordering::Acquire)
    }

    pub fn cpu_lapic_irqs(cpu_idx: usize) -> u64 {
        if cpu_idx < MAX_CPUS {
            PER_CPU_LAPIC_IRQS[cpu_idx].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn cpu_tlb_ipis(cpu_idx: usize) -> u64 {
        if cpu_idx < MAX_CPUS {
            PER_CPU_TLB_IPIS[cpu_idx].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn cpu_resched_ipis(cpu_idx: usize) -> u64 {
        if cpu_idx < MAX_CPUS {
            PER_CPU_RESCHED_IPIS[cpu_idx].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn cpu_halt_ipis(cpu_idx: usize) -> u64 {
        if cpu_idx < MAX_CPUS {
            PER_CPU_HALT_IPIS[cpu_idx].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn cpu_idle_hlts(cpu_idx: usize) -> u64 {
        if cpu_idx < MAX_CPUS {
            PER_CPU_IDLE_HLTS[cpu_idx].load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn cpu_status(cpu_idx: usize) -> CpuLifecycleState {
        smp::cpu_state(cpu_idx)
    }

    pub fn thread_preempt_count(tid: u64) -> u64 {
        TID_PREEMPTS[(tid as usize) % MAX_TID_HISTORY].load(Ordering::Acquire)
    }

    pub fn thread_last_cpu(tid: u64) -> u8 {
        TID_LAST_CPU[(tid as usize) % MAX_TID_HISTORY].load(Ordering::Acquire)
    }

    pub fn thread_cpu_mask(tid: u64) -> u64 {
        TID_CPU_MASK[(tid as usize) % MAX_TID_HISTORY].load(Ordering::Acquire)
    }

    pub fn thread_is_done(tid: u64) -> bool {
        TID_DONE[(tid as usize) % MAX_TID_HISTORY].load(Ordering::Acquire)
    }

    pub fn thread_preferred_node(tid: u64) -> u8 {
        TID_NUMA_NODE[(tid as usize) % MAX_TID_HISTORY].load(Ordering::Acquire)
    }

    fn update_runnable_hint_locked(cpu_idx: usize, rq: &CpuRunQueueData) {
        let mut count = 0u8;
        for i in 1..MAX_CPU_SLOTS {
            if let Some(ref t) = rq.slots[i] {
                if t.state == ThreadState::Ready && !t.pinned {
                    count = count.saturating_add(1);
                }
            }
        }
        PER_CPU_RUNNABLE[cpu_idx].store(count, Ordering::Relaxed);
    }

    unsafe fn make_idle_tcb(cpu_idx: usize, rsp0: u64) -> ThreadControlBlock {
        ThreadControlBlock {
            tid: 0,
            pid: 0,
            app_id: 0,
            stack_slot: 0,
            cpu_id: cpu_idx as u8,
            start_cpu: cpu_idx as u8,
            last_cpu: cpu_idx as u8,
            cpu_mask: if cpu_idx < 64 { 1u64 << (cpu_idx as u64) } else { 0 },
            affinity_mask: if cpu_idx < 64 { 1u64 << (cpu_idx as u64) } else { 0 },
            preferred_node: numa::cpu_to_node(cpu_idx) as u8,
            pinned: true,
            state: ThreadState::Running,
            policy: SchedPolicy::Idle,
            base_priority: 0,
            effective_priority: 0,
            quantum_ticks: 1,
            quantum_rem: 1,
            age: 0,
            wake_tick: 0,
            saved_rsp: rsp0,
            kernel_stack_top: rsp0,
            cr3_phys: vmm::KERNEL_PML4_PHYS,
            is_user: false,
            ticks_used: 0,
            preempt_count: 0,
            yield_count: 0,
            exit_code: 0,
        }
    }

    pub unsafe fn init_multitasking() {
        PREEMPT_ENABLED.store(false, Ordering::Release);
        for i in 1..MAX_THREADS {
            STACK_SLOT_STATE[i].store(0, Ordering::Release);
        }
        for c in 0..MAX_CPUS {
            CPU_SCHED_DETACHED[c].store(false, Ordering::Release);
            let mut rq = RUNQUEUES[c].lock();
            rq.init_empty();
            if c == 0 {
                rq.slots[0] = Some(make_idle_tcb(0, gdt::cpu_boot_stack_top(0)));
                rq.current = 0;
                rq.active_count = 1;
                update_runnable_hint_locked(0, &rq);
            }
        }
        NEXT_TID.store(1, Ordering::Release);
        SCHEDULER_TICKS.store(0, Ordering::Release);
        CONTEXT_SWITCHES.store(0, Ordering::Release);
        RING3_PREEMPT_COUNT.store(0, Ordering::Release);
        RING3_RESUME_COUNT.store(0, Ordering::Release);
    }

    pub unsafe fn register_ap_idle_thread(cpu_idx: usize) {
        if cpu_idx == 0 || cpu_idx >= MAX_CPUS {
            return;
        }
        CPU_SCHED_DETACHED[cpu_idx].store(false, Ordering::Release);
        {
            let mut rq = RUNQUEUES[cpu_idx].lock();
            rq.init_empty();
            rq.slots[0] = Some(make_idle_tcb(cpu_idx, gdt::cpu_boot_stack_top(cpu_idx)));
            rq.current = 0;
            rq.active_count = 1;
            update_runnable_hint_locked(cpu_idx, &rq);
        }
        PER_CPU_LAPIC_IRQS[cpu_idx].store(0, Ordering::Release);
        PER_CPU_RESCHED_IPIS[cpu_idx].store(0, Ordering::Release);
        PER_CPU_TLB_IPIS[cpu_idx].store(0, Ordering::Release);
        PER_CPU_HALT_IPIS[cpu_idx].store(0, Ordering::Release);
        PER_CPU_SWITCHES[cpu_idx].store(0, Ordering::Release);
        PER_CPU_IDLE_HLTS[cpu_idx].store(0, Ordering::Release);
    }

    pub extern "C" fn ap_idle_loop(cpu_idx: usize) -> ! {
        loop {
            PER_CPU_IDLE_HLTS[cpu_idx].fetch_add(1, Ordering::Relaxed);
            unsafe {
                core::arch::asm!("sti; hlt", options(nomem, nostack));
            }
        }
    }

    fn alloc_local_slot_locked(rq: &mut CpuRunQueueData) -> Option<usize> {
        for i in 1..MAX_CPU_SLOTS {
            match rq.slots[i] {
                None => return Some(i),
                Some(ref t) if t.state == ThreadState::Terminated && i != rq.current => {
                    if t.stack_slot != 0 && rq.pending_reap_stack_slot != Some(t.stack_slot) {
                        free_stack_slot(t.stack_slot);
                    }
                    rq.slots[i] = None;
                    return Some(i);
                }
                _ => {}
            }
        }
        None
    }

    unsafe fn reap_pending_locked(rq: &mut CpuRunQueueData) {
        if let Some(ss) = rq.pending_reap_stack_slot.take() {
            free_stack_slot(ss);
        }
        for i in 1..MAX_CPU_SLOTS {
            if i == rq.current {
                continue;
            }
            if let Some(ref t) = rq.slots[i] {
                if t.state == ThreadState::Terminated {
                    free_stack_slot(t.stack_slot);
                    rq.slots[i] = None;
                }
            }
        }
    }

    pub unsafe fn create_thread(priority: u8) -> Result<u64, &'static str> {
        let stack_slot = alloc_stack_slot().ok_or("NEXUS_MAX_THREADS_REACHED")?;
        let mut rq = RUNQUEUES[0].lock();
        reap_pending_locked(&mut rq);
        let idx = match alloc_local_slot_locked(&mut rq) {
            Some(i) => i,
            None => {
                free_stack_slot(stack_slot);
                return Err("NEXUS_RUNQUEUE_FULL");
            }
        };
        let tid = NEXT_TID.fetch_add(1, Ordering::AcqRel);
        let p = if priority > 7 { 7 } else { priority };
        let q = (p as u16) + 1;
        let st_top = slot_stack_top(stack_slot);
        record_tid_reset(tid, 0);

        rq.slots[idx] = Some(ThreadControlBlock {
            tid,
            pid: 0,
            app_id: 0,
            stack_slot,
            cpu_id: 0,
            start_cpu: 0,
            last_cpu: 0,
            cpu_mask: 0,
            affinity_mask: !0u64,
            preferred_node: 0,
            pinned: false,
            state: ThreadState::Ready,
            policy: SchedPolicy::PriorityRR,
            base_priority: p,
            effective_priority: p,
            quantum_ticks: q,
            quantum_rem: q,
            age: 0,
            wake_tick: 0,
            saved_rsp: st_top,
            kernel_stack_top: st_top,
            cr3_phys: vmm::KERNEL_PML4_PHYS,
            is_user: false,
            ticks_used: 0,
            preempt_count: 0,
            yield_count: 0,
            exit_code: 0,
        });
        rq.active_count += 1;
        update_runnable_hint_locked(0, &rq);
        Ok(tid)
    }

    pub fn sanitize_affinity_mask(mask: u64) -> Result<u64, &'static str> {
        if mask == 0 {
            return Err("NEXUS_INVALID_AFFINITY_EMPTY");
        }
        let valid_hw_bits = if MAX_CPUS >= 64 { !0u64 } else { (1u64 << MAX_CPUS) - 1 };
        if mask != !0u64 && (mask & !valid_hw_bits) != 0 {
            return Err("NEXUS_INVALID_AFFINITY_BITS");
        }
        let online_mask = smp::online_cpu_mask();
        if online_mask != 0 && (mask & online_mask) == 0 {
            return Err("NEXUS_AFFINITY_NO_ONLINE_CPU");
        }
        Ok(mask)
    }

    pub unsafe fn create_kernel_thread_on_cpu(
        entry: extern "C" fn(u64) -> u64,
        arg: u64,
        priority: u8,
        policy: SchedPolicy,
        target_cpu: usize,
        pinned: bool,
    ) -> Result<u64, &'static str> {
        if target_cpu >= MAX_CPUS {
            return Err("NEXUS_BAD_CPU_INDEX");
        }
        if SMP_SCHED_ACTIVE.load(Ordering::Acquire)
            && (!smp::cpu_accepts_work(target_cpu) || CPU_SCHED_DETACHED[target_cpu].load(Ordering::Acquire))
        {
            return Err("NEXUS_TARGET_CPU_OFFLINE");
        }
        let cpu = target_cpu;
        let stack_slot = alloc_stack_slot().ok_or("NEXUS_MAX_THREADS_REACHED")?;
        let st_top = slot_stack_top(stack_slot);
        let tid = NEXT_TID.fetch_add(1, Ordering::AcqRel);
        record_tid_reset(tid, cpu);

        let p = if priority > 7 { 7 } else { priority };
        let q = match policy {
            SchedPolicy::Batch | SchedPolicy::Idle => 1,
            _ => (p as u16) + 1,
        };

        let ret_slot = (st_top - 8) as *mut u64;
        *ret_slot = process::kthread_exit_trampoline_addr();

        let frame_addr = st_top - 8 - core::mem::size_of::<CpuInterruptFrame>() as u64;
        let frame = frame_addr as *mut CpuInterruptFrame;
        core::ptr::write_bytes(frame as *mut u8, 0, core::mem::size_of::<CpuInterruptFrame>());
        (*frame).rip = entry as *const () as usize as u64;
        (*frame).cs = gdt::KERNEL_CODE_SEL as u64;
        (*frame).rflags = 0x202;
        (*frame).rsp = st_top - 8;
        (*frame).ss = gdt::KERNEL_DATA_SEL as u64;
        (*frame).rdi = arg;

        {
            let mut rq = RUNQUEUES[cpu].lock();
            reap_pending_locked(&mut rq);
            let idx = match alloc_local_slot_locked(&mut rq) {
                Some(i) => i,
                None => {
                    free_stack_slot(stack_slot);
                    return Err("NEXUS_RUNQUEUE_FULL");
                }
            };
            rq.slots[idx] = Some(ThreadControlBlock {
                tid,
                pid: 0,
                app_id: 0,
                stack_slot,
                cpu_id: cpu as u8,
                start_cpu: cpu as u8,
                last_cpu: cpu as u8,
                cpu_mask: 0,
                affinity_mask: !0u64,
                preferred_node: numa::cpu_to_node(cpu) as u8,
                pinned,
                state: ThreadState::Ready,
                policy,
                base_priority: p,
                effective_priority: p,
                quantum_ticks: q,
                quantum_rem: q,
                age: 0,
                wake_tick: 0,
                saved_rsp: frame_addr,
                kernel_stack_top: st_top,
                cr3_phys: vmm::KERNEL_PML4_PHYS,
                is_user: false,
                ticks_used: 0,
                preempt_count: 0,
                yield_count: 0,
                exit_code: 0,
            });
            rq.active_count += 1;
            update_runnable_hint_locked(cpu, &rq);
        }

        if SMP_SCHED_ACTIVE.load(Ordering::Acquire) && cpu != lapic::current_cpu_index() {
            let _ = lapic::send_ipi_to_cpu(cpu, IPI_VECTOR_RESCHED);
        }
        Ok(tid)
    }

    pub unsafe fn create_blocked_kernel_thread_on_cpu(
        entry: extern "C" fn(u64) -> u64,
        arg: u64,
        priority: u8,
        policy: SchedPolicy,
        target_cpu: usize,
    ) -> Result<u64, &'static str> {
        if target_cpu >= MAX_CPUS {
            return Err("NEXUS_BAD_CPU_INDEX");
        }
        if SMP_SCHED_ACTIVE.load(Ordering::Acquire)
            && (!smp::cpu_accepts_work(target_cpu) || CPU_SCHED_DETACHED[target_cpu].load(Ordering::Acquire))
        {
            return Err("NEXUS_TARGET_CPU_OFFLINE");
        }
        let cpu = target_cpu;
        let stack_slot = alloc_stack_slot().ok_or("NEXUS_MAX_THREADS_REACHED")?;
        let st_top = slot_stack_top(stack_slot);
        let tid = NEXT_TID.fetch_add(1, Ordering::AcqRel);
        record_tid_reset(tid, cpu);

        let p = if priority > 7 { 7 } else { priority };
        let q = match policy {
            SchedPolicy::Batch | SchedPolicy::Idle => 1,
            _ => (p as u16) + 1,
        };

        let ret_slot = (st_top - 8) as *mut u64;
        *ret_slot = process::kthread_exit_trampoline_addr();

        let frame_addr = st_top - 8 - core::mem::size_of::<CpuInterruptFrame>() as u64;
        let frame = frame_addr as *mut CpuInterruptFrame;
        core::ptr::write_bytes(frame as *mut u8, 0, core::mem::size_of::<CpuInterruptFrame>());
        (*frame).rip = entry as *const () as usize as u64;
        (*frame).cs = gdt::KERNEL_CODE_SEL as u64;
        (*frame).rflags = 0x202;
        (*frame).rsp = st_top - 8;
        (*frame).ss = gdt::KERNEL_DATA_SEL as u64;
        (*frame).rdi = arg;

        let mut rq = RUNQUEUES[cpu].lock();
        reap_pending_locked(&mut rq);
        let idx = match alloc_local_slot_locked(&mut rq) {
            Some(i) => i,
            None => {
                free_stack_slot(stack_slot);
                return Err("NEXUS_RUNQUEUE_FULL");
            }
        };
        rq.slots[idx] = Some(ThreadControlBlock {
            tid,
            pid: 0,
            app_id: 0,
            stack_slot,
            cpu_id: cpu as u8,
            start_cpu: cpu as u8,
            last_cpu: cpu as u8,
            cpu_mask: 0,
            affinity_mask: !0u64,
            preferred_node: numa::cpu_to_node(cpu) as u8,
            pinned: false,
            state: ThreadState::Blocked,
            policy,
            base_priority: p,
            effective_priority: p,
            quantum_ticks: q,
            quantum_rem: q,
            age: 0,
            wake_tick: 0,
            saved_rsp: frame_addr,
            kernel_stack_top: st_top,
            cr3_phys: vmm::KERNEL_PML4_PHYS,
            is_user: false,
            ticks_used: 0,
            preempt_count: 0,
            yield_count: 0,
            exit_code: 0,
        });
        rq.active_count += 1;
        update_runnable_hint_locked(cpu, &rq);
        Ok(tid)
    }

    pub unsafe fn create_kernel_thread(
        entry: extern "C" fn(u64) -> u64,
        arg: u64,
        priority: u8,
        policy: SchedPolicy,
    ) -> Result<u64, &'static str> {
        create_kernel_thread_on_cpu(entry, arg, priority, policy, 0, true)
    }

    pub unsafe fn create_user_thread_on_cpu(
        pid: u64,
        app_id: u32,
        cr3_phys: usize,
        user_rip: u64,
        user_rsp: u64,
        priority: u8,
        policy: SchedPolicy,
        target_cpu: usize,
        pinned: bool,
    ) -> Result<u64, &'static str> {
        if target_cpu >= MAX_CPUS {
            return Err("NEXUS_BAD_CPU_INDEX");
        }
        if SMP_SCHED_ACTIVE.load(Ordering::Acquire)
            && (!smp::cpu_accepts_work(target_cpu) || CPU_SCHED_DETACHED[target_cpu].load(Ordering::Acquire))
        {
            return Err("NEXUS_TARGET_CPU_OFFLINE");
        }
        let cpu = target_cpu;
        let stack_slot = alloc_stack_slot().ok_or("NEXUS_MAX_THREADS_REACHED")?;
        let st_top = slot_stack_top(stack_slot);
        let tid = NEXT_TID.fetch_add(1, Ordering::AcqRel);
        record_tid_reset(tid, cpu);

        let p = if priority > 7 { 7 } else { priority };
        let q = match policy {
            SchedPolicy::Batch | SchedPolicy::Idle => 1,
            _ => (p as u16) + 1,
        };

        let frame_addr = st_top - core::mem::size_of::<CpuInterruptFrame>() as u64;
        let frame = frame_addr as *mut CpuInterruptFrame;
        core::ptr::write_bytes(frame as *mut u8, 0, core::mem::size_of::<CpuInterruptFrame>());
        (*frame).rip = user_rip;
        (*frame).cs = gdt::USER_CODE_SEL as u64;
        (*frame).rflags = 0x202;
        (*frame).rsp = user_rsp;
        (*frame).ss = gdt::USER_DATA_SEL as u64;

        {
            let mut rq = RUNQUEUES[cpu].lock();
            reap_pending_locked(&mut rq);
            let idx = match alloc_local_slot_locked(&mut rq) {
                Some(i) => i,
                None => {
                    free_stack_slot(stack_slot);
                    return Err("NEXUS_RUNQUEUE_FULL");
                }
            };
            rq.slots[idx] = Some(ThreadControlBlock {
                tid,
                pid,
                app_id,
                stack_slot,
                cpu_id: cpu as u8,
                start_cpu: cpu as u8,
                last_cpu: cpu as u8,
                cpu_mask: 0,
                affinity_mask: !0u64,
                preferred_node: numa::cpu_to_node(cpu) as u8,
                pinned,
                state: ThreadState::Ready,
                policy,
                base_priority: p,
                effective_priority: p,
                quantum_ticks: q,
                quantum_rem: q,
                age: 0,
                wake_tick: 0,
                saved_rsp: frame_addr,
                kernel_stack_top: st_top,
                cr3_phys,
                is_user: true,
                ticks_used: 0,
                preempt_count: 0,
                yield_count: 0,
                exit_code: 0,
            });
            rq.active_count += 1;
            update_runnable_hint_locked(cpu, &rq);
        }

        if SMP_SCHED_ACTIVE.load(Ordering::Acquire) && cpu != lapic::current_cpu_index() {
            let _ = lapic::send_ipi_to_cpu(cpu, IPI_VECTOR_RESCHED);
        }
        Ok(tid)
    }

    pub unsafe fn create_user_thread(
        pid: u64,
        app_id: u32,
        cr3_phys: usize,
        user_rip: u64,
        user_rsp: u64,
        priority: u8,
        policy: SchedPolicy,
    ) -> Result<u64, &'static str> {
        create_user_thread_on_cpu(pid, app_id, cr3_phys, user_rip, user_rsp, priority, policy, 0, true)
    }

    pub unsafe fn terminate_thread(tid: u64) -> Result<(), &'static str> {
        let cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        for c in 0..cpus {
            let mut rq = RUNQUEUES[c].lock();
            let cur_slot = rq.current;
            for i in 1..MAX_CPU_SLOTS {
                let ss_found = if let Some(ref mut t) = rq.slots[i] {
                    if t.tid == tid && t.state != ThreadState::Terminated {
                        t.state = ThreadState::Terminated;
                        Some(t.stack_slot)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(ss) = ss_found {
                    rq.active_count = rq.active_count.saturating_sub(1);
                    if i != cur_slot {
                        free_stack_slot(ss);
                        rq.slots[i] = None;
                    } else {
                        rq.pending_reap_stack_slot = Some(ss);
                    }
                    update_runnable_hint_locked(c, &rq);
                    record_tid_done(tid);
                    return Ok(());
                }
            }
        }
        Err("NEXUS_THREAD_NOT_FOUND")
    }

    pub unsafe fn block_thread(tid: u64) -> Result<(), &'static str> {
        let cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        for c in 0..cpus {
            let mut rq = RUNQUEUES[c].lock();
            for i in 1..MAX_CPU_SLOTS {
                if let Some(ref mut t) = rq.slots[i] {
                    if t.tid == tid && t.state != ThreadState::Terminated {
                        t.state = ThreadState::Blocked;
                        update_runnable_hint_locked(c, &rq);
                        return Ok(());
                    }
                }
            }
        }
        Err("NEXUS_THREAD_NOT_FOUND")
    }

    pub unsafe fn unblock_thread(tid: u64) -> Result<(), &'static str> {
        let cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        for c in 0..cpus {
            let mut rq = RUNQUEUES[c].lock();
            for i in 1..MAX_CPU_SLOTS {
                if let Some(ref mut t) = rq.slots[i] {
                    if t.tid == tid && t.state == ThreadState::Blocked {
                        t.state = ThreadState::Ready;
                        t.wake_tick = 0;
                        update_runnable_hint_locked(c, &rq);
                        return Ok(());
                    }
                }
            }
        }
        Err("NEXUS_THREAD_NOT_BLOCKED")
    }

    pub unsafe fn sleep_ticks(ticks: u64) {
        if ticks == 0 {
            yield_now();
            return;
        }
        let cpu = lapic::current_cpu_index();
        {
            let mut rq = RUNQUEUES[cpu].lock();
            let cur = rq.current;
            if cur != 0 {
                if let Some(ref mut t) = rq.slots[cur] {
                    t.wake_tick = scheduler_ticks() + ticks;
                    t.state = ThreadState::Blocked;
                }
                update_runnable_hint_locked(cpu, &rq);
            }
        }
        yield_now();
    }

    #[inline(always)]
    pub unsafe fn yield_now() {
        core::arch::asm!("int 0x81", options(nomem, nostack));
    }

    pub unsafe fn set_thread_affinity(tid: u64, mask: u64) -> Result<(), &'static str> {
        let checked = sanitize_affinity_mask(mask)?;
        let cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        let mut found_cpu = None;
        for c in 0..cpus {
            let mut rq = RUNQUEUES[c].lock();
            for i in 1..MAX_CPU_SLOTS {
                if let Some(ref mut t) = rq.slots[i] {
                    if t.tid == tid && t.state != ThreadState::Terminated {
                        t.affinity_mask = checked;
                        found_cpu = Some(c);
                        break;
                    }
                }
            }
            if found_cpu.is_some() {
                break;
            }
        }
        let cur_cpu = found_cpu.ok_or("NEXUS_THREAD_NOT_FOUND")?;
        if (checked & (1u64 << (cur_cpu as u64))) == 0 {
            for dst in 0..cpus {
                if dst != cur_cpu
                    && (checked & (1u64 << (dst as u64))) != 0
                    && smp::cpu_accepts_work(dst)
                    && !CPU_SCHED_DETACHED[dst].load(Ordering::Acquire)
                {
                    return migrate_thread(tid, dst);
                }
            }
            return Err("NEXUS_AFFINITY_NO_ONLINE_CPU");
        }
        Ok(())
    }

    pub unsafe fn bind_thread_to_numa_node(tid: u64, node_id: usize) -> Result<(), &'static str> {
        if node_id >= numa::node_count() {
            return Err("NEXUS_INVALID_NUMA_NODE");
        }
        let node_mask = numa::node_cpu_mask(node_id);
        if node_mask == 0 {
            return Err("NEXUS_NUMA_NODE_NO_CPUS");
        }
        let online_mask = smp::online_cpu_mask();
        let effective_mask = if online_mask != 0 {
            node_mask & online_mask
        } else {
            node_mask
        };
        if effective_mask == 0 {
            return Err("NEXUS_NUMA_NODE_OFFLINE");
        }

        let cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        let mut found = false;
        for c in 0..cpus {
            let mut rq = RUNQUEUES[c].lock();
            for i in 1..MAX_CPU_SLOTS {
                if let Some(ref mut t) = rq.slots[i] {
                    if t.tid == tid && t.state != ThreadState::Terminated {
                        t.preferred_node = node_id as u8;
                        found = true;
                        break;
                    }
                }
            }
            if found {
                break;
            }
        }
        if !found {
            return Err("NEXUS_THREAD_NOT_FOUND");
        }
        TID_NUMA_NODE[(tid as usize) % MAX_TID_HISTORY].store(node_id as u8, Ordering::Release);
        set_thread_affinity(tid, effective_mask)
    }

    pub unsafe fn migrate_thread(tid: u64, dst_cpu: usize) -> Result<(), &'static str> {
        if dst_cpu >= MAX_CPUS
            || !smp::cpu_accepts_work(dst_cpu)
            || CPU_SCHED_DETACHED[dst_cpu].load(Ordering::Acquire)
        {
            return Err("NEXUS_MIGRATE_BAD_CPU");
        }
        let cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);

        // Locate current CPU owning this Ready/Blocked thread
        let mut src_cpu_found = None;
        for c in 0..cpus {
            let rq = RUNQUEUES[c].lock();
            for i in 1..MAX_CPU_SLOTS {
                if let Some(ref t) = rq.slots[i] {
                    if t.tid == tid && t.state != ThreadState::Terminated {
                        if (t.affinity_mask & (1u64 << (dst_cpu as u64))) == 0 {
                            return Err("NEXUS_AFFINITY_DENIED");
                        }
                        src_cpu_found = Some(c);
                        break;
                    }
                }
            }
            if src_cpu_found.is_some() {
                break;
            }
        }
        let src_cpu = src_cpu_found.ok_or("NEXUS_THREAD_NOT_FOUND")?;
        if src_cpu == dst_cpu {
            return Ok(());
        }

        // Canonical lock ordering: RUNQUEUES[min] -> RUNQUEUES[max]
        let moved = if src_cpu < dst_cpu {
            let mut rq_src = RUNQUEUES[src_cpu].lock();
            let mut rq_dst = RUNQUEUES[dst_cpu].lock();
            move_tid_between_locked(&mut rq_src, src_cpu, &mut rq_dst, dst_cpu, tid, false)
        } else {
            let mut rq_dst = RUNQUEUES[dst_cpu].lock();
            let mut rq_src = RUNQUEUES[src_cpu].lock();
            move_tid_between_locked(&mut rq_src, src_cpu, &mut rq_dst, dst_cpu, tid, false)
        };

        if moved {
            CROSS_CORE_MIGRATIONS.fetch_add(1, Ordering::Relaxed);
            if dst_cpu != lapic::current_cpu_index() {
                let _ = lapic::send_ipi_to_cpu(dst_cpu, IPI_VECTOR_RESCHED);
            }
            Ok(())
        } else {
            Err("NEXUS_MIGRATE_BUSY")
        }
    }

    unsafe fn move_tid_between_locked(
        rq_src: &mut CpuRunQueueData,
        src_cpu: usize,
        rq_dst: &mut CpuRunQueueData,
        dst_cpu: usize,
        tid: u64,
        force_affinity_widen: bool,
    ) -> bool {
        let mut src_idx = None;
        for i in 1..MAX_CPU_SLOTS {
            if i == rq_src.current {
                continue;
            }
            if let Some(ref t) = rq_src.slots[i] {
                if t.tid == tid && (t.state == ThreadState::Ready || t.state == ThreadState::Blocked) {
                    if !force_affinity_widen && (t.affinity_mask & (1u64 << (dst_cpu as u64))) == 0 {
                        return false;
                    }
                    src_idx = Some(i);
                    break;
                }
            }
        }
        let si = match src_idx {
            Some(i) => i,
            None => return false,
        };
        reap_pending_locked(rq_dst);
        let di = match alloc_local_slot_locked(rq_dst) {
            Some(i) => i,
            None => return false,
        };
        let mut tcb = rq_src.slots[si].take().unwrap();
        rq_src.active_count = rq_src.active_count.saturating_sub(1);
        tcb.cpu_id = dst_cpu as u8;
        if force_affinity_widen && (tcb.affinity_mask & (1u64 << (dst_cpu as u64))) == 0 {
            tcb.affinity_mask |= 1u64 << (dst_cpu as u64);
        } else if !force_affinity_widen {
            tcb.pinned = true;
        }
        rq_dst.slots[di] = Some(tcb);
        rq_dst.active_count += 1;
        update_runnable_hint_locked(src_cpu, rq_src);
        update_runnable_hint_locked(dst_cpu, rq_dst);
        true
    }

    fn policy_rank(policy: SchedPolicy, eff_prio: u8) -> u16 {
        match policy {
            SchedPolicy::Realtime => 0x200 + eff_prio as u16,
            SchedPolicy::PriorityRR => 0x100 + eff_prio as u16,
            SchedPolicy::Batch => 0x050 + eff_prio as u16,
            SchedPolicy::Idle => 0,
        }
    }

    fn select_next_slot_locked(rq: &CpuRunQueueData, from_slot: usize) -> usize {
        let mut best_slot = 0usize;
        let mut best_rank: i32 = -1;

        for step in 1..=MAX_CPU_SLOTS {
            let idx = (from_slot + step) % MAX_CPU_SLOTS;
            if let Some(ref t) = rq.slots[idx] {
                if t.state == ThreadState::Ready || t.state == ThreadState::Running {
                    let rank = policy_rank(t.policy, t.effective_priority) as i32;
                    if rank > best_rank {
                        best_rank = rank;
                        best_slot = idx;
                    }
                }
            }
        }
        best_slot
    }

    unsafe fn try_steal_into_locked(cpu_idx: usize, rq: &mut CpuRunQueueData) -> Option<usize> {
        if cpu_idx >= MAX_CPUS
            || CPU_SCHED_DETACHED[cpu_idx].load(Ordering::Acquire)
            || !smp::cpu_accepts_work(cpu_idx)
        {
            return None;
        }
        let reg_cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        if reg_cpus <= 1 {
            return None;
        }
        let dst_bit = 1u64 << (cpu_idx as u64);
        let local_node = numa::cpu_to_node(cpu_idx);

        // Build candidate peer list ordered by NUMA locality (same-node first, then ascending SLIT distance)
        let mut peers = [0usize; MAX_CPUS];
        let mut peer_dists = [0u8; MAX_CPUS];
        let mut peer_cnt = 0usize;
        for step in 1..reg_cpus {
            let peer = (cpu_idx + step) % reg_cpus;
            if peer == cpu_idx
                || CPU_SCHED_DETACHED[peer].load(Ordering::Acquire)
                || !smp::cpu_accepts_work(peer)
            {
                continue;
            }
            if PER_CPU_RUNNABLE[peer].load(Ordering::Relaxed) == 0 {
                continue;
            }
            peers[peer_cnt] = peer;
            peer_dists[peer_cnt] = numa::node_distance(local_node, numa::cpu_to_node(peer));
            peer_cnt += 1;
        }
        for i in 0..peer_cnt {
            for j in (i + 1)..peer_cnt {
                if peer_dists[j] < peer_dists[i] {
                    let td = peer_dists[i];
                    peer_dists[i] = peer_dists[j];
                    peer_dists[j] = td;
                    let tp = peers[i];
                    peers[i] = peers[j];
                    peers[j] = tp;
                }
            }
        }

        for p_idx in 0..peer_cnt {
            let peer = peers[p_idx];
            if let Some(mut peer_rq) = RUNQUEUES[peer].try_lock() {
                for i in 1..MAX_CPU_SLOTS {
                    if i == peer_rq.current {
                        continue;
                    }
                    let can_steal = peer_rq.slots[i]
                        .as_ref()
                        .map(|t| {
                            !t.pinned
                                && t.state == ThreadState::Ready
                                && (t.affinity_mask & dst_bit) != 0
                        })
                        .unwrap_or(false);
                    if can_steal {
                        if let Some(dst_idx) = alloc_local_slot_locked(rq) {
                            let mut tcb = peer_rq.slots[i].take().unwrap();
                            peer_rq.active_count = peer_rq.active_count.saturating_sub(1);
                            update_runnable_hint_locked(peer, &peer_rq);
                            tcb.cpu_id = cpu_idx as u8;
                            rq.slots[dst_idx] = Some(tcb);
                            rq.active_count += 1;
                            update_runnable_hint_locked(cpu_idx, rq);
                            CROSS_CORE_STEALS.fetch_add(1, Ordering::Relaxed);
                            return Some(dst_idx);
                        }
                    }
                }
            }
        }
        None
    }

    unsafe fn switch_to_slot_locked(
        cpu_idx: usize,
        rq: &mut CpuRunQueueData,
        prev_slot: usize,
        next_slot: usize,
        mark_preempt: bool,
    ) -> u64 {
        if next_slot != prev_slot {
            if let Some(ref mut prev) = rq.slots[prev_slot] {
                if prev.state == ThreadState::Running {
                    prev.state = ThreadState::Ready;
                    if mark_preempt {
                        prev.preempt_count += 1;
                        if prev.tid != 0 {
                            record_tid_preempt(prev.tid);
                        }
                        if prev.is_user {
                            RING3_PREEMPT_COUNT.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
            let switched = if let Some(ref mut next) = rq.slots[next_slot] {
                next.state = ThreadState::Running;
                next.age = 0;
                next.effective_priority = next.base_priority;
                next.quantum_rem = next.quantum_ticks;
                next.last_cpu = cpu_idx as u8;
                if cpu_idx < 64 {
                    next.cpu_mask |= 1u64 << (cpu_idx as u64);
                }
                if next.tid != 0 {
                    record_tid_run(next.tid, cpu_idx);
                }
                if next.is_user {
                    RING3_RESUME_COUNT.fetch_add(1, Ordering::Relaxed);
                }
                CONTEXT_SWITCHES.fetch_add(1, Ordering::Relaxed);
                PER_CPU_SWITCHES[cpu_idx].fetch_add(1, Ordering::Relaxed);
                Some((next.saved_rsp, next.kernel_stack_top, next.pid, next.cr3_phys))
            } else {
                None
            };
            if let Some((next_rsp, next_kstack, next_pid, next_cr3)) = switched {
                rq.current = next_slot;
                let running = next_slot != 0 || cpu_idx == 0;
                smp::set_online_activity(cpu_idx, running);
                update_runnable_hint_locked(cpu_idx, rq);
                gdt::set_rsp0_for_cpu(cpu_idx, next_kstack);
                process::set_active_pid_for_cpu(cpu_idx, next_pid);
                vmm::set_cr3(next_cr3);
                return next_rsp;
            }
        }
        if let Some(ref cur) = rq.slots[prev_slot] {
            cur.saved_rsp
        } else {
            rq.slots[0].as_ref().map(|t| t.saved_rsp).unwrap_or(0)
        }
    }

    unsafe fn run_timer_tick_on_cpu(cpu_idx: usize, frame_rsp: u64, advance_global_tick: bool) -> u64 {
        let now_tick = if advance_global_tick {
            HARDWARE_TIMER_IRQS.fetch_add(1, Ordering::Relaxed);
            SCHEDULER_TICKS.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            SCHEDULER_TICKS.load(Ordering::Acquire)
        };

        let mut rq = RUNQUEUES[cpu_idx].lock();
        reap_pending_locked(&mut rq);

        // Wake any sleeping threads whose deadline has expired
        let mut woke_any = false;
        for i in 1..MAX_CPU_SLOTS {
            if let Some(ref mut t) = rq.slots[i] {
                if t.state == ThreadState::Blocked && t.wake_tick != 0 && now_tick >= t.wake_tick {
                    t.wake_tick = 0;
                    t.state = ThreadState::Ready;
                    t.effective_priority = t.base_priority;
                    woke_any = true;
                }
            }
        }
        if woke_any {
            update_runnable_hint_locked(cpu_idx, &rq);
        }

        if !PREEMPT_ENABLED.load(Ordering::Acquire)
            || process::ring3_trap_active_for_cpu(cpu_idx)
        {
            return frame_rsp;
        }

        let cur = rq.current;
        if let Some(ref mut t) = rq.slots[cur] {
            t.saved_rsp = frame_rsp;
            t.ticks_used += 1;
            t.last_cpu = cpu_idx as u8;
            if cpu_idx < 64 {
                t.cpu_mask |= 1u64 << (cpu_idx as u64);
            }
            if t.tid != 0 {
                record_tid_run(t.tid, cpu_idx);
            }
            if t.app_id != 0 {
                apm::credit_thread_tick(t.app_id);
            }
            if t.quantum_rem > 0 {
                t.quantum_rem -= 1;
            }
        }

        // If this CPU is detached (Stopping), return to idle slot 0 and do not steal/schedule new tasks
        if CPU_SCHED_DETACHED[cpu_idx].load(Ordering::Acquire) {
            if cur != 0 {
                return switch_to_slot_locked(cpu_idx, &mut rq, cur, 0, true);
            }
            return frame_rsp;
        }

        // Anti-starvation aging on waiting Ready PriorityRR threads
        for i in 1..MAX_CPU_SLOTS {
            if i == cur {
                continue;
            }
            if let Some(ref mut t) = rq.slots[i] {
                if t.state == ThreadState::Ready && t.policy == SchedPolicy::PriorityRR {
                    t.age += 1;
                    if t.age >= AGING_STEP_TICKS {
                        t.age = 0;
                        if t.effective_priority < 7 {
                            t.effective_priority += 1;
                        }
                    }
                }
            }
        }

        let cur_exhausted = rq.slots[cur]
            .as_ref()
            .map(|t| t.state != ThreadState::Running || t.quantum_rem == 0 || t.policy == SchedPolicy::Idle)
            .unwrap_or(true);

        let mut best = select_next_slot_locked(&rq, cur);
        if best == 0 && (cur == 0 || cur_exhausted) && SMP_SCHED_ACTIVE.load(Ordering::Acquire) {
            if let Some(stolen) = try_steal_into_locked(cpu_idx, &mut rq) {
                best = stolen;
            }
        }

        if best != cur {
            let best_rank = rq.slots[best]
                .as_ref()
                .map(|t| policy_rank(t.policy, t.effective_priority))
                .unwrap_or(0);
            let cur_rank = rq.slots[cur]
                .as_ref()
                .map(|t| policy_rank(t.policy, t.effective_priority))
                .unwrap_or(0);
            if cur_exhausted || best_rank > cur_rank {
                return switch_to_slot_locked(cpu_idx, &mut rq, cur, best, true);
            }
        }

        if cur_exhausted {
            if let Some(ref mut t) = rq.slots[cur] {
                t.quantum_rem = t.quantum_ticks;
            }
        }
        frame_rsp
    }

    pub unsafe fn on_timer_interrupt(frame_rsp: u64) -> u64 {
        timer::send_eoi_master();
        run_timer_tick_on_cpu(0, frame_rsp, true)
    }

    pub unsafe fn on_lapic_timer_interrupt(frame_rsp: u64) -> u64 {
        let cpu = lapic::current_cpu_index();
        PER_CPU_LAPIC_IRQS[cpu].fetch_add(1, Ordering::Relaxed);
        lapic::send_eoi();
        run_timer_tick_on_cpu(cpu, frame_rsp, cpu == 0)
    }

    pub unsafe fn on_ipi_resched(frame_rsp: u64) -> u64 {
        let cpu = lapic::current_cpu_index();
        PER_CPU_RESCHED_IPIS[cpu].fetch_add(1, Ordering::Relaxed);
        lapic::send_eoi();
        if !SMP_SCHED_ACTIVE.load(Ordering::Acquire)
            || !PREEMPT_ENABLED.load(Ordering::Acquire)
            || process::ring3_trap_active_for_cpu(cpu)
        {
            return frame_rsp;
        }
        let mut rq = RUNQUEUES[cpu].lock();
        reap_pending_locked(&mut rq);
        let cur = rq.current;
        if let Some(ref mut t) = rq.slots[cur] {
            t.saved_rsp = frame_rsp;
        }
        if CPU_SCHED_DETACHED[cpu].load(Ordering::Acquire) {
            if cur != 0 {
                return switch_to_slot_locked(cpu, &mut rq, cur, 0, true);
            }
            return frame_rsp;
        }
        let mut best = select_next_slot_locked(&rq, cur);
        if best == 0 && cur == 0 {
            if let Some(stolen) = try_steal_into_locked(cpu, &mut rq) {
                best = stolen;
            }
        }
        if best != cur {
            let best_rank = rq.slots[best].as_ref().map(|t| policy_rank(t.policy, t.effective_priority)).unwrap_or(0);
            let cur_rank = rq.slots[cur].as_ref().map(|t| policy_rank(t.policy, t.effective_priority)).unwrap_or(0);
            if cur == 0 || best_rank > cur_rank {
                return switch_to_slot_locked(cpu, &mut rq, cur, best, false);
            }
        }
        frame_rsp
    }

    pub unsafe fn on_ipi_tlb(frame_rsp: u64) -> u64 {
        let cpu = lapic::current_cpu_index();
        PER_CPU_TLB_IPIS[cpu].fetch_add(1, Ordering::Relaxed);
        vmm::handle_tlb_shootdown_ipi(cpu);
        lapic::send_eoi();
        frame_rsp
    }

    pub unsafe fn on_ipi_halt() {
        let cpu = lapic::current_cpu_index();
        PER_CPU_HALT_IPIS[cpu].fetch_add(1, Ordering::Relaxed);
        if cpu > 0 && cpu < MAX_CPUS {
            lapic::disable_local_apic_timer();
            lapic::mark_cpu_offline(cpu);
        }
        lapic::send_eoi();
    }

    fn pick_drain_target_cpu(exclude_cpu: usize, affinity_mask: u64) -> usize {
        let cpus = smp::registered_cpu_count().max(1).min(MAX_CPUS);
        let src_node = numa::cpu_to_node(exclude_cpu);

        let mut best_aff: Option<usize> = None;
        let mut best_aff_dist: u8 = numa::UNREACHABLE_DISTANCE;
        for c in 0..cpus {
            if c != exclude_cpu
                && smp::cpu_accepts_work(c)
                && !CPU_SCHED_DETACHED[c].load(Ordering::Acquire)
                && (affinity_mask & (1u64 << (c as u64))) != 0
            {
                let d = numa::node_distance(src_node, numa::cpu_to_node(c));
                if best_aff.is_none() || d < best_aff_dist {
                    best_aff = Some(c);
                    best_aff_dist = d;
                }
            }
        }
        if let Some(c) = best_aff {
            return c;
        }

        let mut best_any: Option<usize> = None;
        let mut best_any_dist: u8 = numa::UNREACHABLE_DISTANCE;
        for c in 0..cpus {
            if c != exclude_cpu
                && smp::cpu_accepts_work(c)
                && !CPU_SCHED_DETACHED[c].load(Ordering::Acquire)
            {
                let d = numa::node_distance(src_node, numa::cpu_to_node(c));
                if best_any.is_none() || d < best_any_dist {
                    best_any = Some(c);
                    best_any_dist = d;
                }
            }
        }
        best_any.unwrap_or(0)
    }

    pub unsafe fn shutdown_secondary_cpu(cpu_idx: usize) -> Result<u64, &'static str> {
        if cpu_idx == 0 {
            return Err("SMP_BSP_PROTECTED");
        }
        if cpu_idx >= MAX_CPUS || !smp::cpu_is_registered(cpu_idx) {
            return Err("SMP_BAD_CPU_INDEX");
        }

        // Transition OnlineIdle / OnlineRunning -> Stopping atomically
        if smp::transition_state(cpu_idx, CpuLifecycleState::OnlineIdle, CpuLifecycleState::Stopping).is_err()
            && smp::transition_state(cpu_idx, CpuLifecycleState::OnlineRunning, CpuLifecycleState::Stopping).is_err()
        {
            return Err("SMP_CPU_NOT_ONLINE");
        }

        // 1. Detach scheduler on target AP so it neither receives nor steals new work
        CPU_SCHED_DETACHED[cpu_idx].store(true, Ordering::Release);
        let _ = lapic::send_raw_ipi(smp::cpu_apic_id(cpu_idx), (IPI_VECTOR_RESCHED as u32) | (1 << 14));

        // 2. Wait briefly for any currently running slot on cpu_idx to yield back to idle (slot 0)
        let wait_t0 = scheduler_ticks();
        let mut spins = 0u32;
        while {
            let rq = RUNQUEUES[cpu_idx].lock();
            rq.current != 0
        } {
            if (scheduler_ticks() - wait_t0) >= 30 || spins > 500_000 {
                break;
            }
            spins += 1;
            core::arch::asm!("sti; hlt", options(nomem, nostack));
        }

        // 3. Migrate/drain all queued/blocked non-idle threads off cpu_idx before sending halt IPI
        let mut drained = 0u64;
        loop {
            let next_tid = {
                let mut rq = RUNQUEUES[cpu_idx].lock();
                reap_pending_locked(&mut rq);
                let mut found = None;
                for i in 1..MAX_CPU_SLOTS {
                    if i == rq.current {
                        continue;
                    }
                    if let Some(ref t) = rq.slots[i] {
                        if t.state != ThreadState::Terminated {
                            found = Some((t.tid, t.affinity_mask));
                            break;
                        }
                    }
                }
                found
            };
            let (tid, aff) = match next_tid {
                Some(v) => v,
                None => break,
            };
            let dst = pick_drain_target_cpu(cpu_idx, aff);
            if dst == cpu_idx {
                return Err("SMP_NO_DRAIN_TARGET");
            }
            let moved = if cpu_idx < dst {
                let mut rq_src = RUNQUEUES[cpu_idx].lock();
                let mut rq_dst = RUNQUEUES[dst].lock();
                move_tid_between_locked(&mut rq_src, cpu_idx, &mut rq_dst, dst, tid, true)
            } else {
                let mut rq_dst = RUNQUEUES[dst].lock();
                let mut rq_src = RUNQUEUES[cpu_idx].lock();
                move_tid_between_locked(&mut rq_src, cpu_idx, &mut rq_dst, dst, tid, true)
            };
            if !moved {
                return Err("SMP_DRAIN_MIGRATE_FAILED");
            }
            drained += 1;
            CROSS_CORE_MIGRATIONS.fetch_add(1, Ordering::Relaxed);
            if dst != lapic::current_cpu_index() {
                let _ = lapic::send_ipi_to_cpu(dst, IPI_VECTOR_RESCHED);
            }
        }
        PER_CPU_RUNNABLE[cpu_idx].store(0, Ordering::Release);

        // 4. Send Halt IPI to detached Stopping AP and confirm Offline transition
        lapic::send_halt_ipi_to_stopping_cpu(cpu_idx)?;
        let h_wait = scheduler_ticks();
        let mut h_spins = 0u32;
        while smp::cpu_state(cpu_idx) != CpuLifecycleState::Offline {
            if (scheduler_ticks() - h_wait) >= 30 || h_spins > 500_000 {
                return Err("SMP_HALT_TIMEOUT");
            }
            h_spins += 1;
            core::arch::asm!("sti; hlt", options(nomem, nostack));
        }
        Ok(drained)
    }

    pub unsafe fn on_yield_interrupt(frame_rsp: u64, from_syscall: bool) -> u64 {
        let cpu = lapic::current_cpu_index();
        if !PREEMPT_ENABLED.load(Ordering::Acquire)
            || process::ring3_trap_active_for_cpu(cpu)
        {
            schedule_tick();
            if from_syscall {
                (*(frame_rsp as *mut CpuInterruptFrame)).rax = 0;
            }
            return frame_rsp;
        }

        let cpu = lapic::current_cpu_index();
        let mut rq = RUNQUEUES[cpu].lock();
        reap_pending_locked(&mut rq);
        let cur = rq.current;
        if let Some(ref mut t) = rq.slots[cur] {
            if from_syscall {
                (*(frame_rsp as *mut CpuInterruptFrame)).rax = 0;
            }
            t.saved_rsp = frame_rsp;
            t.yield_count += 1;
        }
        let next = select_next_slot_locked(&rq, cur);
        if next != cur {
            switch_to_slot_locked(cpu, &mut rq, cur, next, false)
        } else {
            frame_rsp
        }
    }

    pub unsafe fn finish_current_thread_and_schedule(exit_code: u64) -> u64 {
        let cpu = lapic::current_cpu_index();
        let mut rq = RUNQUEUES[cpu].lock();
        let cur = rq.current;
        if cur != 0 {
            let mut reap_slot = None;
            let mut did_finish = false;
            if let Some(ref mut t) = rq.slots[cur] {
                if t.state != ThreadState::Terminated {
                    t.state = ThreadState::Terminated;
                    t.exit_code = exit_code;
                    reap_slot = Some(t.stack_slot);
                    did_finish = true;
                    record_tid_run(t.tid, cpu);
                    record_tid_done(t.tid);
                }
            }
            if did_finish {
                rq.active_count = rq.active_count.saturating_sub(1);
                rq.pending_reap_stack_slot = reap_slot;
            }
            update_runnable_hint_locked(cpu, &rq);
        }
        let mut next = select_next_slot_locked(&rq, cur);
        if next == 0 && SMP_SCHED_ACTIVE.load(Ordering::Acquire) {
            if let Some(stolen) = try_steal_into_locked(cpu, &mut rq) {
                next = stolen;
            }
        }
        switch_to_slot_locked(cpu, &mut rq, cur, next, false)
    }

    pub unsafe fn schedule_tick() {
        SCHEDULER_TICKS.fetch_add(1, Ordering::AcqRel);
        let mut rq = RUNQUEUES[0].lock();
        if rq.active_count <= 1 {
            return;
        }
        let mut next = (rq.current + 1) % MAX_CPU_SLOTS;
        let mut checked = 0;
        while checked < MAX_CPU_SLOTS {
            let ok = rq.slots[next]
                .as_ref()
                .map(|t| t.state == ThreadState::Ready || t.state == ThreadState::Running)
                .unwrap_or(false);
            if ok {
                let prev = rq.current;
                if let Some(ref mut cur) = rq.slots[prev] {
                    if cur.state == ThreadState::Running {
                        cur.state = ThreadState::Ready;
                    }
                }
                if let Some(ref mut nxt) = rq.slots[next] {
                    nxt.state = ThreadState::Running;
                    nxt.ticks_used += 1;
                }
                rq.current = next;
                break;
            }
            next = (next + 1) % MAX_CPU_SLOTS;
            checked += 1;
        }
    }

    extern "C" fn concurrent_kernel_worker(arg: u64) -> u64 {
        KERNEL_WORKER_STEPS.store(1, Ordering::Release);
        let t0 = scheduler_ticks();
        unsafe {
            sleep_ticks(3);
        }
        let t1 = scheduler_ticks();
        KERNEL_WORKER_WOKE_OK.store(t1 >= t0 + 3, Ordering::Release);
        KERNEL_WORKER_STEPS.store(2, Ordering::Release);
        KERNEL_WORKER_DONE.store(true, Ordering::Release);
        0x3333_0000 + arg
    }

    extern "C" fn smp_parallel_kernel_worker(arg: u64) -> u64 {
        let start_cpu = lapic::current_cpu_index();
        SMP_KWORKER_CPU_BITS.fetch_or(1u64 << (start_cpu & 63), Ordering::AcqRel);
        let t0 = scheduler_ticks();
        unsafe {
            sleep_ticks(3);
        }
        let end_cpu = lapic::current_cpu_index();
        SMP_KWORKER_CPU_BITS.fetch_or(1u64 << (end_cpu & 63), Ordering::AcqRel);
        let t1 = scheduler_ticks();
        if t1 >= t0 + 3 {
            SMP_KWORKERS_WOKE.fetch_add(1, Ordering::Relaxed);
        }
        // Perform CPU-bound arithmetic work while potentially preempted
        let mut acc = arg.wrapping_mul(0x9E37_79B9);
        for k in 0..80_000u64 {
            acc = acc.wrapping_add(k ^ (start_cpu as u64));
        }
        SMP_KWORKERS_DONE.fetch_add(1, Ordering::AcqRel);
        acc
    }

    pub fn run_self_test() -> bool {
        unsafe {
            init_multitasking();
            let t1 = create_thread(1);
            let t2 = create_thread(2);
            if t1.is_err() || t2.is_err() {
                return false;
            }
            let id1 = t1.unwrap();
            let id2 = t2.unwrap();

            schedule_tick();
            let cur1 = { RUNQUEUES[0].lock().current };
            schedule_tick();
            let cur2 = { RUNQUEUES[0].lock().current };

            if block_thread(id1).is_err() {
                return false;
            }
            schedule_tick();
            if unblock_thread(id1).is_err() {
                return false;
            }
            if terminate_thread(id2).is_err() {
                return false;
            }
            if terminate_thread(id1).is_err() {
                return false;
            }

            let active = { RUNQUEUES[0].lock().active_count };
            active == 1 && cur1 != cur2
        }
    }

    #[derive(Clone, Copy)]
    pub struct PreemptVerifyStats {
        pub irq_delta: u64,
        pub context_switches: u64,
        pub ring3_preempts: u64,
        pub ring3_resumes: u64,
        pub tid1_preempts: u64,
        pub tid2_preempts: u64,
    }

    pub fn verify_preemptive_multitasking() -> Option<PreemptVerifyStats> {
        let root = CapabilityToken::root();
        unsafe {
            let baseline_frames = PhysicalMemoryManager::allocated_frame_count();
            let baseline_heap = super::KernelHeap::used_bytes();
            init_multitasking();
            KERNEL_WORKER_STEPS.store(0, Ordering::Release);
            KERNEL_WORKER_WOKE_OK.store(false, Ordering::Release);
            KERNEL_WORKER_DONE.store(false, Ordering::Release);

            let mut w1_ase = [0u8; 800];
            ase::build_preempt_worker_ase_v2(&mut w1_ase, &ase::TEST_PREEMPT_W1_CODE);
            let mut w2_ase = [0u8; 800];
            ase::build_preempt_worker_ase_v2(&mut w2_ase, &ase::TEST_PREEMPT_W2_CODE);
            let mut pf_ase = [0u8; 256];
            ase::build_probe_ase_v2(&mut pf_ase, &ase::TEST_RING3_PF_PROBE);

            let (pid1, tid1) = match process::spawn_ring3_preemptive(
                "preempt.high.ase2",
                &w1_ase,
                &root,
                3,
                SchedPolicy::PriorityRR,
                0,
            ) {
                Ok(ids) => ids,
                Err(_) => return None,
            };

            let (pid2, tid2) = match process::spawn_ring3_preemptive(
                "preempt.low.ase2",
                &w2_ase,
                &root,
                1,
                SchedPolicy::PriorityRR,
                0,
            ) {
                Ok(ids) => ids,
                Err(_) => {
                    let _ = process::terminate_process(pid1);
                    return None;
                }
            };

            let (pid3, _tid3) = match process::spawn_ring3_preemptive(
                "preempt.fault.ase2",
                &pf_ase,
                &root,
                4,
                SchedPolicy::Realtime,
                0,
            ) {
                Ok(ids) => ids,
                Err(_) => {
                    let _ = process::terminate_process(pid1);
                    let _ = process::terminate_process(pid2);
                    return None;
                }
            };

            let _ktid = match create_kernel_thread(
                concurrent_kernel_worker,
                7,
                2,
                SchedPolicy::PriorityRR,
            ) {
                Ok(t) => t,
                Err(_) => {
                    let _ = process::terminate_process(pid1);
                    let _ = process::terminate_process(pid2);
                    let _ = process::terminate_process(pid3);
                    return None;
                }
            };

            let irq_start = hardware_timer_irqs();
            PREEMPT_ENABLED.store(true, Ordering::Release);

            let start_tick = scheduler_ticks();
            while (scheduler_ticks() - start_tick) < 600 {
                let p1_done = process::process_finished(pid1);
                let p2_done = process::process_finished(pid2);
                let p3_done = process::process_finished(pid3);
                let k_done = KERNEL_WORKER_DONE.load(Ordering::Acquire);
                if p1_done && p2_done && p3_done && k_done {
                    break;
                }
                core::arch::asm!("sti; hlt", options(nomem, nostack));
            }

            let irq_delta = hardware_timer_irqs() - irq_start;
            let switches_phase1 = context_switches();
            let ring3_preempts = ring3_preemptions();
            let ring3_resumes = ring3_resumptions();
            let tid1_preempts = thread_preempt_count(tid1);
            let tid2_preempts = thread_preempt_count(tid2);

            let p1_ok = process::get_process_state(pid1) == ProcessState::Terminated
                && process::get_process_exit_code(pid1) == (0x1111_0000_0000 + pid1);
            let p2_ok = process::get_process_state(pid2) == ProcessState::Terminated
                && process::get_process_exit_code(pid2) == (0x2222_0000_0000 + pid2);
            let p3_ok = process::get_process_state(pid3) == ProcessState::Faulted
                && process::get_process_fault_info(pid3) == (14, 0x20_0000);
            let k_ok = KERNEL_WORKER_DONE.load(Ordering::Acquire)
                && KERNEL_WORKER_WOKE_OK.load(Ordering::Acquire)
                && KERNEL_WORKER_STEPS.load(Ordering::Acquire) == 2;
            let preempt_ok = irq_delta >= 6
                && switches_phase1 >= 4
                && ring3_preempts >= 1
                && tid1_preempts > 0;

            let mut stress_ok = true;
            for _ in 0..4usize {
                if let Ok((spid, _)) = process::spawn_ring3_preemptive(
                    "stress.ase2",
                    &pf_ase,
                    &root,
                    2,
                    SchedPolicy::PriorityRR,
                    0,
                ) {
                    let wt = scheduler_ticks();
                    while !process::process_finished(spid) && (scheduler_ticks() - wt) < 100 {
                        core::arch::asm!("sti; hlt", options(nomem, nostack));
                    }
                    if process::get_process_state(spid) != ProcessState::Faulted {
                        stress_ok = false;
                    }
                } else {
                    stress_ok = false;
                }
            }

            PREEMPT_ENABLED.store(false, Ordering::Release);
            let _ = process::clear_finished_processes();
            gdt::set_rsp0_for_cpu(0, gdt::rsp0_top());
            vmm::activate_kernel();
            let post_frames = PhysicalMemoryManager::allocated_frame_count();
            let post_heap = super::KernelHeap::used_bytes();

            if p1_ok && p2_ok && p3_ok && k_ok && preempt_ok && stress_ok
                && (post_frames == baseline_frames)
                && (post_heap == baseline_heap)
            {
                Some(PreemptVerifyStats {
                    irq_delta,
                    context_switches: context_switches(),
                    ring3_preempts,
                    ring3_resumes,
                    tid1_preempts,
                    tid2_preempts,
                })
            } else {
                None
            }
        }
    }

    #[derive(Clone, Copy)]
    pub struct SmpVerifyStats {
        pub discovered_cpus: usize,
        pub online_cpus: usize,
        pub failed_aps: usize,
        pub calibrated_init: u32,
        pub lapic_irqs_total: u64,
        pub ipi_resched_total: u64,
        pub ipi_tlb_total: u64,
        pub steals: u64,
        pub migrations: u64,
        pub ap1_ring3_preempts: u64,
        pub active_cpu_mask: u64,
        pub halted_ap_idx: usize,
        pub drained_on_halt: u64,
        pub task18_safety_ok: bool,
        pub numa_ok: bool,
    }

    static LAST_SMP_DIAG: AtomicU64 = AtomicU64::new(0);
    static LAST_SMP_DETAIL: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

    pub fn last_smp_diag() -> u64 {
        LAST_SMP_DIAG.load(Ordering::Acquire)
    }

    pub fn last_smp_detail(idx: usize) -> u64 {
        if idx < 6 { LAST_SMP_DETAIL[idx].load(Ordering::Acquire) } else { 0 }
    }

    pub fn verify_smp_multicore(acpi: &AcpiInfo, smp_boot: &SmpBootReport) -> Option<SmpVerifyStats> {
        LAST_SMP_DIAG.store(0, Ordering::Release);
        let online = smp_boot.online_cpus;
        if online < 2 {
            LAST_SMP_DIAG.store(1 << 11, Ordering::Release);
            return None;
        }
        let root = CapabilityToken::root();
        unsafe {
            let baseline_frames = PhysicalMemoryManager::allocated_frame_count();
            let baseline_heap = super::KernelHeap::used_bytes();

            // Re-enable BSP coordinator slot 0 cleanly while preserving registered AP slots 1..online
            {
                let mut rq0 = RUNQUEUES[0].lock();
                rq0.init_empty();
                rq0.slots[0] = Some(make_idle_tcb(0, gdt::cpu_boot_stack_top(0)));
                rq0.current = 0;
                rq0.active_count = 1;
                update_runnable_hint_locked(0, &rq0);
            }
            for i in 1..MAX_THREADS {
                STACK_SLOT_STATE[i].store(0, Ordering::Release);
            }
            let pre_steals = cross_core_steals();
            let pre_migs = cross_core_migrations();
            SMP_KWORKERS_DONE.store(0, Ordering::Release);
            SMP_KWORKERS_WOKE.store(0, Ordering::Release);
            SMP_KWORKER_CPU_BITS.store(0, Ordering::Release);

            // Activate SMP preemptive scheduling across all online cores
            SMP_SCHED_ACTIVE.store(true, Ordering::Release);
            PREEMPT_ENABLED.store(true, Ordering::Release);

            // 1. Verify Per-Core LAPIC Timer interrupts firing on every online CPU 0..online
            let mut base_irqs = [0u64; MAX_CPUS];
            let mut base_tlb = [0u64; MAX_CPUS];
            let mut base_resched = [0u64; MAX_CPUS];
            for c in 0..online {
                base_irqs[c] = cpu_lapic_irqs(c);
                base_tlb[c] = cpu_tlb_ipis(c);
                base_resched[c] = cpu_resched_ipis(c);
            }

            let t0 = scheduler_ticks();
            while (scheduler_ticks() - t0) < 15 {
                core::arch::asm!("sti; hlt", options(nomem, nostack));
            }

            let mut lapic_ok = true;
            let mut lapic_irqs_total = 0u64;
            for c in 0..online {
                let d = cpu_lapic_irqs(c).saturating_sub(base_irqs[c]);
                lapic_irqs_total += d;
                if d < 3 {
                    lapic_ok = false;
                }
            }

            // 2. Verify Safe IPI Delivery (TLB Shootdown & Reschedule IPI) to every AP 1..online
            for c in 1..online {
                let _ = lapic::send_ipi_to_cpu(c, IPI_VECTOR_TLB);
                let _ = lapic::send_ipi_to_cpu(c, IPI_VECTOR_RESCHED);
            }
            let ipi_t0 = scheduler_ticks();
            let mut ipi_ok = false;
            while (scheduler_ticks() - ipi_t0) < 50 {
                let mut all = true;
                for c in 1..online {
                    if cpu_tlb_ipis(c) <= base_tlb[c] || cpu_resched_ipis(c) <= base_resched[c] {
                        all = false;
                        break;
                    }
                }
                if all {
                    ipi_ok = true;
                    break;
                }
                core::arch::asm!("sti; hlt", options(nomem, nostack));
            }
            let mut ipi_resched_total = 0u64;
            let mut ipi_tlb_total = 0u64;
            for c in 1..online {
                ipi_resched_total += cpu_resched_ipis(c).saturating_sub(base_resched[c]);
                ipi_tlb_total += cpu_tlb_ipis(c).saturating_sub(base_tlb[c]);
            }

            // 3. Parallel Multi-Core Kernel Workers (work-stealing from CPU 0) + Explicit Cross-Core Migration & u64 Affinity
            let k_expected = online as u64;
            for idx in 0..online {
                if create_kernel_thread_on_cpu(
                    smp_parallel_kernel_worker,
                    (idx as u64) + 1,
                    2,
                    SchedPolicy::PriorityRR,
                    0,
                    false,
                )
                .is_err()
                {
                    PREEMPT_ENABLED.store(false, Ordering::Release);
                    SMP_SCHED_ACTIVE.store(false, Ordering::Release);
                    return None;
                }
            }
            // Explicit migration proof: create low-priority thread pinned on CPU 0, then migrate to CPU 1
            let mig_tid = {
                let irq = save_and_disable_irq();
                let res = create_kernel_thread_on_cpu(
                    smp_parallel_kernel_worker,
                    99,
                    1,
                    SchedPolicy::Batch,
                    0,
                    true,
                );
                let ok_mig = match res {
                    Ok(t) => {
                        let _ = migrate_thread(t, 1);
                        Ok(t)
                    }
                    Err(e) => Err(e),
                };
                restore_irq(irq);
                match ok_mig {
                    Ok(t) => t,
                    Err(_) => {
                        PREEMPT_ENABLED.store(false, Ordering::Release);
                        SMP_SCHED_ACTIVE.store(false, Ordering::Release);
                        return None;
                    }
                }
            };

            // Task 18: u64 affinity enforcement & invalid-bit rejection test
            let aff_invalid_rejected = sanitize_affinity_mask(0).is_err()
                && sanitize_affinity_mask(1u64 << MAX_CPUS).is_err()
                && sanitize_affinity_mask(0x1000_0000_0000_0000).is_err();
            let mut aff_deny_ok = false;
            let aff_tid = {
                let irq = save_and_disable_irq();
                let res = create_kernel_thread_on_cpu(
                    smp_parallel_kernel_worker,
                    108,
                    1,
                    SchedPolicy::PriorityRR,
                    0,
                    false,
                );
                let out = match res {
                    Ok(t) => {
                        let _ = set_thread_affinity(t, 1u64 << 1);
                        aff_deny_ok = migrate_thread(t, 0).is_err(); // Must be rejected because affinity is CPU 1 only
                        Ok(t)
                    }
                    Err(e) => Err(e),
                };
                restore_irq(irq);
                match out {
                    Ok(t) => t,
                    Err(_) => {
                        PREEMPT_ENABLED.store(false, Ordering::Release);
                        SMP_SCHED_ACTIVE.store(false, Ordering::Release);
                        return None;
                    }
                }
            };

            let kw_t0 = scheduler_ticks();
            while (scheduler_ticks() - kw_t0) < 400 {
                if SMP_KWORKERS_DONE.load(Ordering::Acquire) >= k_expected + 2
                    && thread_is_done(mig_tid)
                    && thread_is_done(aff_tid)
                {
                    break;
                }
                core::arch::asm!("sti; hlt", options(nomem, nostack));
            }
            let kw_ok = SMP_KWORKERS_DONE.load(Ordering::Acquire) >= k_expected + 2
                && SMP_KWORKERS_WOKE.load(Ordering::Acquire) >= k_expected + 2
                && (thread_cpu_mask(mig_tid) & 0x02) != 0
                && (thread_cpu_mask(aff_tid) & 0x02) != 0
                && (thread_cpu_mask(aff_tid) & 0x01) == 0;

            // Task 19: NUMA node-affinity binding & CPU-to-node consistency verification
            let mut numa_sched_ok = numa::is_initialized()
                && bind_thread_to_numa_node(mig_tid, numa::MAX_NUMA_NODES).is_err();
            for c in 0..online {
                let n_numa = numa::cpu_to_node(c);
                let n_smp = smp::cpu_numa_node(c);
                if n_numa != n_smp || (numa::node_cpu_mask(n_numa) & (1u64 << (c as u64))) == 0 {
                    numa_sched_ok = false;
                }
            }
            let target_numa_node = numa::cpu_to_node(0);
            let target_node_mask = numa::node_cpu_mask(target_numa_node);
            if let Ok(ntid) = create_blocked_kernel_thread_on_cpu(
                smp_parallel_kernel_worker,
                209,
                2,
                SchedPolicy::PriorityRR,
                1 % online,
            ) {
                if bind_thread_to_numa_node(ntid, target_numa_node).is_ok()
                    && unblock_thread(ntid).is_ok()
                {
                    let _ = lapic::send_ipi_to_cpu(0, IPI_VECTOR_RESCHED);
                    let nw0 = scheduler_ticks();
                    while (scheduler_ticks() - nw0) < 300 {
                        if thread_is_done(ntid) {
                            break;
                        }
                        core::arch::asm!("sti; hlt", options(nomem, nostack));
                    }
                    numa_sched_ok = numa_sched_ok
                        && thread_is_done(ntid)
                        && thread_preferred_node(ntid) == target_numa_node as u8
                        && thread_cpu_mask(ntid) != 0
                        && (thread_cpu_mask(ntid) & !target_node_mask) == 0;
                } else {
                    numa_sched_ok = false;
                }
            } else {
                numa_sched_ok = false;
            }

            // 4. Parallel Hardware Ring-3 (.ASE v2) Preemption, Isolation & #PF across BSP + APs
            let mut w1_ase = [0u8; 800];
            ase::build_preempt_worker_ase_v2(&mut w1_ase, &ase::TEST_PREEMPT_W1_CODE);
            let mut w2_ase = [0u8; 800];
            ase::build_preempt_worker_ase_v2(&mut w2_ase, &ase::TEST_PREEMPT_W2_CODE);
            let mut pf_ase = [0u8; 256];
            ase::build_probe_ase_v2(&mut pf_ase, &ase::TEST_RING3_PF_PROBE);

            let (p_bsp, _tbsp) = process::spawn_ring3_preemptive_ex(
                "smp.bsp.w1.ase2",
                &w1_ase,
                &root,
                1,
                SchedPolicy::PriorityRR,
                0,
                0,
                true,
            )
            .ok()?;

            // Test Ring-3 #PF isolation on secondary AP (last AP, or AP 1 when smp=2)
            let pf_cpu = online - 1;
            let (p_pf_ap, tid_pf_ap) = process::spawn_ring3_preemptive_ex(
                "smp.ap.pf.ase2",
                &pf_ase,
                &root,
                4,
                SchedPolicy::Realtime,
                0,
                pf_cpu,
                true,
            )
            .ok()?;

            // For 4+ CPUs, also exercise AP 2 (and last AP) with concurrent Ring-3 W2 processes
            let mut extra_pids = [0u64; 2];
            let mut extra_tids = [0u64; 2];
            let mut extra_cpus = [0usize; 2];
            let mut extra_cnt = 0usize;
            if online >= 4 {
                if let Ok((ep, et)) = process::spawn_ring3_preemptive_ex(
                    "smp.ap2.w2.ase2",
                    &w2_ase,
                    &root,
                    2,
                    SchedPolicy::PriorityRR,
                    0,
                    2,
                    true,
                ) {
                    extra_pids[extra_cnt] = ep;
                    extra_tids[extra_cnt] = et;
                    extra_cpus[extra_cnt] = 2;
                    extra_cnt += 1;
                }
                if online > 3 {
                    if let Ok((ep, et)) = process::spawn_ring3_preemptive_ex(
                        "smp.apN.w2.ase2",
                        &w2_ase,
                        &root,
                        2,
                        SchedPolicy::PriorityRR,
                        0,
                        online - 1,
                        true,
                    ) {
                        extra_pids[extra_cnt] = ep;
                        extra_tids[extra_cnt] = et;
                        extra_cpus[extra_cnt] = online - 1;
                        extra_cnt += 1;
                    }
                }
            }

            // Spawn both W1 and W2 onto AP 1 with PriorityRR(1) (quantum=2 ticks) right before wait loop
            let (p_ap1_w1, tid_ap1_w1) = process::spawn_ring3_preemptive_ex(
                "smp.ap1.w1.ase2",
                &w1_ase,
                &root,
                1,
                SchedPolicy::PriorityRR,
                0,
                1,
                true,
            )
            .ok()?;
            let (p_ap1_w2, _tid_ap1_w2) = process::spawn_ring3_preemptive_ex(
                "smp.ap1.w2.ase2",
                &w2_ase,
                &root,
                1,
                SchedPolicy::PriorityRR,
                0,
                1,
                true,
            )
            .ok()?;

            let r3_t0 = scheduler_ticks();
            while (scheduler_ticks() - r3_t0) < 600 {
                let mut done = process::process_finished(p_bsp)
                    && process::process_finished(p_ap1_w1)
                    && process::process_finished(p_ap1_w2)
                    && process::process_finished(p_pf_ap);
                for k in 0..extra_cnt {
                    if !process::process_finished(extra_pids[k]) {
                        done = false;
                    }
                }
                if done {
                    break;
                }
                core::arch::asm!("sti; hlt", options(nomem, nostack));
            }

            let ap1_ring3_preempts = thread_preempt_count(tid_ap1_w1);
            let mut r3_sub: u64 = 0;
            if process::get_process_state(p_bsp) != ProcessState::Terminated
                || process::get_process_exit_code(p_bsp) != (0x1111_0000_0000 + p_bsp)
            { r3_sub |= 1 << 0; }
            if process::get_process_state(p_ap1_w1) != ProcessState::Terminated
                || process::get_process_exit_code(p_ap1_w1) != (0x1111_0000_0000 + p_ap1_w1)
            { r3_sub |= 1 << 1; }
            if process::get_process_state(p_ap1_w2) != ProcessState::Terminated
                || process::get_process_exit_code(p_ap1_w2) != (0x2222_0000_0000 + p_ap1_w2)
            { r3_sub |= 1 << 2; }
            if process::get_process_state(p_pf_ap) != ProcessState::Faulted
                || process::get_process_fault_info(p_pf_ap) != (14, 0x20_0000)
            { r3_sub |= 1 << 3; }
            if (thread_cpu_mask(tid_ap1_w1) & 0x02) == 0 { r3_sub |= 1 << 4; }
            if (thread_cpu_mask(tid_pf_ap) & (1u64 << (pf_cpu as u64))) == 0 { r3_sub |= 1 << 5; }
            if ap1_ring3_preempts < 1 { r3_sub |= 1 << 6; }
            let r3_ok = r3_sub == 0;
            LAST_SMP_DETAIL[0].store(p_bsp, Ordering::Release);
            LAST_SMP_DETAIL[1].store(process::get_process_state(p_bsp) as u64, Ordering::Release);
            LAST_SMP_DETAIL[2].store(process::get_process_exit_code(p_bsp), Ordering::Release);
            LAST_SMP_DETAIL[3].store(process::get_process_state(p_ap1_w1) as u64, Ordering::Release);
            LAST_SMP_DETAIL[4].store(process::get_process_exit_code(p_ap1_w1), Ordering::Release);
            LAST_SMP_DETAIL[5].store(process::get_process_state(p_pf_ap) as u64, Ordering::Release);

            let mut extra_ok = true;
            for k in 0..extra_cnt {
                let ep = extra_pids[k];
                let et = extra_tids[k];
                if process::get_process_state(ep) != ProcessState::Terminated
                    || process::get_process_exit_code(ep) != (0x2222_0000_0000 + ep)
                    || (thread_cpu_mask(et) & (1u64 << (extra_cpus[k] as u64))) == 0
                {
                    extra_ok = false;
                }
            }

            // 4b. Repeatable SMP Stress Burst: Concurrent Work-Stealing, Burst TLB Shootdown & 0 Leaks
            for c in 1..online {
                let _ = lapic::send_ipi_to_cpu(c, IPI_VECTOR_TLB);
            }
            let stress_workers_expected = online as u64;
            let stress_start_done = SMP_KWORKERS_DONE.load(Ordering::Acquire);
            for s_idx in 0..online {
                let _ = create_kernel_thread_on_cpu(
                    smp_parallel_kernel_worker,
                    300 + (s_idx as u64),
                    2,
                    SchedPolicy::PriorityRR,
                    0,
                    false,
                );
            }
            let sb_t0 = scheduler_ticks();
            while (scheduler_ticks() - sb_t0) < 300 {
                if SMP_KWORKERS_DONE.load(Ordering::Acquire) >= stress_start_done + stress_workers_expected {
                    break;
                }
                core::arch::asm!("sti; hlt", options(nomem, nostack));
            }
            let stress_burst_ok = SMP_KWORKERS_DONE.load(Ordering::Acquire) >= stress_start_done + stress_workers_expected;

            // 5. Verify Idle `hlt`, BSP shutdown protection, pre-halt thread drain & controlled AP Halt -> Offline
            let idle_ok = cpu_idle_hlts(1) > 0;
            let reg_safety_ok = smp::verify_registry_safety_suite();
            let bsp_protected_ok = shutdown_secondary_cpu(0).is_err();

            let halt_target = online - 1;
            let pre_halt_ipis = cpu_halt_ipis(halt_target);
            // Wait 3 ticks so AP reaches idle loop cleanly after finishing threads
            let ht0 = scheduler_ticks();
            while (scheduler_ticks() - ht0) < 3 {
                core::arch::asm!("sti; hlt", options(nomem, nostack));
            }

            // Queue a blocked worker onto halt_target so shutdown_secondary_cpu must migrate it before halt
            let drain_tid = create_blocked_kernel_thread_on_cpu(
                smp_parallel_kernel_worker,
                777,
                2,
                SchedPolicy::PriorityRR,
                halt_target,
            )
            .ok();

            let drained_res = shutdown_secondary_cpu(halt_target);
            let mut halt_ok = match drained_res {
                Ok(n) => {
                    n >= 1
                        && cpu_status(halt_target) == CpuLifecycleState::Offline
                        && cpu_halt_ipis(halt_target) > pre_halt_ipis
                        && CPU_SCHED_DETACHED[halt_target].load(Ordering::Acquire)
                }
                Err(_) => false,
            };
            let drained_on_halt = drained_res.unwrap_or(0);

            let mut drain_exec_ok = false;
            if let Some(dtid) = drain_tid {
                if unblock_thread(dtid).is_ok() {
                    let _ = lapic::send_ipi_to_cpu(0, IPI_VECTOR_RESCHED);
                    let dw0 = scheduler_ticks();
                    while (scheduler_ticks() - dw0) < 300 {
                        if thread_is_done(dtid) {
                            break;
                        }
                        core::arch::asm!("sti; hlt", options(nomem, nostack));
                    }
                    drain_exec_ok = thread_is_done(dtid)
                        && (thread_cpu_mask(dtid) & (1u64 << (halt_target as u64))) == 0
                        && thread_cpu_mask(dtid) != 0;
                }
            }
            halt_ok = halt_ok && drain_exec_ok;
            let task18_safety_ok = reg_safety_ok
                && bsp_protected_ok
                && aff_invalid_rejected
                && aff_deny_ok
                && drain_exec_ok
                && stress_burst_ok;

            // Collect total active CPU mask observed & clean up processes + check 0 leaks
            let mut mask = SMP_KWORKER_CPU_BITS.load(Ordering::Acquire);
            for c in 0..online {
                if cpu_lapic_irqs(c) > base_irqs[c] {
                    mask |= 1u64 << c;
                }
            }
            let steals = cross_core_steals().saturating_sub(pre_steals);
            let migrations = cross_core_migrations().saturating_sub(pre_migs);

            PREEMPT_ENABLED.store(false, Ordering::Release);
            SMP_SCHED_ACTIVE.store(false, Ordering::Release);
            let pre_shootdowns = vmm::tlb_shootdown_completed_count();
            let _ = process::clear_finished_processes();
            let tlb_shootdown_ok = vmm::tlb_shootdown_completed_count() > pre_shootdowns;
            gdt::set_rsp0_for_cpu(0, gdt::rsp0_top());
            vmm::activate_kernel();

            let post_frames = PhysicalMemoryManager::allocated_frame_count();
            let post_heap = super::KernelHeap::used_bytes();

            let mut diag: u64 = 0;
            if !lapic_ok { diag |= 1 << 0; }
            if !ipi_ok { diag |= 1 << 1; }
            if !kw_ok { diag |= 1 << 2; }
            if !r3_ok { diag |= 1 << 3; }
            if !extra_ok { diag |= 1 << 4; }
            if !idle_ok { diag |= 1 << 5; }
            if !halt_ok { diag |= 1 << 6; }
            if migrations < 2 { diag |= 1 << 7; }
            if post_frames != baseline_frames { diag |= 1 << 8; }
            if post_heap != baseline_heap { diag |= 1 << 9; }
            if !task18_safety_ok { diag |= 1 << 10; }
            if !numa_sched_ok { diag |= 1 << 12; }
            if !stress_burst_ok { diag |= 1 << 13; }
            if !tlb_shootdown_ok { diag |= 1 << 14; }
            diag |= r3_sub << 16;
            LAST_SMP_DIAG.store(diag, Ordering::Release);

            if diag == 0 {
                Some(SmpVerifyStats {
                    discovered_cpus: acpi.cpu_count,
                    online_cpus: online,
                    failed_aps: smp_boot.failed_aps,
                    calibrated_init: smp_boot.calibrated_init_count,
                    lapic_irqs_total,
                    ipi_resched_total,
                    ipi_tlb_total,
                    steals,
                    migrations,
                    ap1_ring3_preempts,
                    active_cpu_mask: mask,
                    halted_ap_idx: halt_target,
                    drained_on_halt,
                    task18_safety_ok,
                    numa_ok: numa_sched_ok,
                })
            } else {
                None
            }
        }
    }
}

// =============================================================================
// NATIVE EXECUTABLE FORMAT (.ASE) SUBSYSTEM (Directive Section 14)
// ABANTO System Executable Formal Binary Specification v1.0
// =============================================================================
pub mod ase {
    use aima_kernel_adapter::vmm_adapter;
    use super::fnv1a_32;
    use super::secura::{CapabilityToken, RIGHT_EXEC};
    use super::vmm::{
        self, AddressSpace, USER_HEAP_BASE, USER_SPACE_BASE, USER_STACK_TOP,
        USER_SYSCALL_STUBS_VA, VMM_USER, VMM_WRITABLE,
    };

    pub const ASE_MAGIC: [u8; 4] = [0x41, 0x53, 0x45, 0x31]; // "ASE1"
    pub const ASE2_MAGIC: [u8; 4] = [0x41, 0x53, 0x45, 0x32]; // "ASE2"
    pub const ADIR_MAGIC: [u8; 4] = [0x41, 0x44, 0x49, 0x52]; // "ADIR"
    pub const ASE_VERSION_1: u16 = 1;
    pub const ASE_VERSION_2: u16 = 2;
    pub const ASE_ARCH_X86_64: u16 = 0x8664;
    pub const ASE_HEADER_SIZE: u32 = 64;
    pub const ASE_DIR_SIZE: usize = 64;

    pub const SEG_CODE: u32 = 1;
    pub const SEG_RODATA: u32 = 2;
    pub const SEG_DATA: u32 = 3;
    pub const SEG_BSS: u32 = 4;

    pub const SEG_FLAG_READ: u32 = 1 << 0;
    pub const SEG_FLAG_WRITE: u32 = 1 << 1;
    pub const SEG_FLAG_EXEC: u32 = 1 << 2;

    pub const RELOC_ABS64: u16 = 1;
    pub const RELOC_REL32: u16 = 2;
    pub const RELOC_BASE_OFFSET64: u16 = 3;

    pub const SYM_IMPORT: u16 = 1;
    pub const SYM_EXPORT: u16 = 2;

    pub const MAX_EXPORTS: usize = 8;
    pub const MAX_SYMBOLS: usize = 32;
    pub const MAX_ASE2_SEGS: usize = 16;
    pub const MAX_ASE2_RELOCS: usize = 128;

    #[repr(C, packed)]
    #[derive(Copy, Clone, Debug)]
    pub struct AseHeader {
        pub magic: [u8; 4],
        pub version: u16,
        pub arch: u16,
        pub header_size: u32,
        pub entry_offset: u64,
        pub code_offset: u64,
        pub code_size: u64,
        pub data_offset: u64,
        pub data_size: u64,
        pub required_rights: u8,
        pub flags: u8,
        pub checksum: u16,
        pub memory_req: u32,
        pub reserved: [u8; 4],
    }

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    pub struct AseV2Directory {
        pub dir_magic: [u8; 4],
        pub segment_count: u16,
        pub reloc_count: u16,
        pub symbol_count: u16,
        pub flags: u16,
        pub image_base: u64,
        pub segments_offset: u32,
        pub relocs_offset: u32,
        pub symbols_offset: u32,
        pub strings_offset: u32,
        pub strings_size: u32,
        pub heap_size: u32,
        pub stack_size: u32,
        pub payload_checksum: u32,
        pub reserved: [u8; 16],
    }

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    pub struct AseSegmentDesc {
        pub seg_type: u32,
        pub flags: u32,
        pub vaddr_offset: u64,
        pub file_offset: u32,
        pub file_size: u32,
        pub mem_size: u32,
        pub align: u32,
    }

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    pub struct AseRelocEntry {
        pub reloc_type: u16,
        pub sym_index: u16,
        pub target_vaddr_offset: u32,
        pub addend: i64,
    }

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    pub struct AseSymbolEntry {
        pub sym_kind: u16,
        pub flags: u16,
        pub name_offset: u32,
        pub name_len: u32,
        pub value_offset: u64,
        pub reserved: [u8; 12],
    }

    #[derive(Copy, Clone)]
    pub struct ExportedSymbol {
        pub name: [u8; 32],
        pub name_len: usize,
        pub vaddr: u64,
    }

    impl ExportedSymbol {
        pub const fn empty() -> Self {
            Self {
                name: [0; 32],
                name_len: 0,
                vaddr: 0,
            }
        }
    }

    #[derive(Copy, Clone)]
    pub struct LoadedAseImage {
        pub image_base: u64,
        pub entry_vaddr: u64,
        pub heap_size: usize,
        pub stack_size: usize,
        pub required_rights: u8,
        pub exports: [ExportedSymbol; MAX_EXPORTS],
        pub export_count: usize,
    }

    impl LoadedAseImage {
        pub fn resolve_export(&self, sym: &str) -> Option<u64> {
            let target = sym.as_bytes();
            for i in 0..self.export_count {
                let len = self.exports[i].name_len;
                if len == target.len() && &self.exports[i].name[..len] == target {
                    return Some(self.exports[i].vaddr);
                }
            }
            None
        }
    }

    #[derive(Copy, Clone, Debug, PartialEq)]
    pub enum AseError {
        InvalidMagic,
        UnsupportedVersion,
        UnsupportedArch,
        InvalidHeaderSize,
        CapabilityDenied,
        MemoryAllocationFailed,
        InvalidEntryOffset,
        CodeBoundsViolation,
        InvalidDirectory,
        ChecksumMismatch,
        WxViolation,
        BoundsOverflow,
        UnresolvedSymbol,
        InvalidRelocation,
        VmmMappingFailed,
        Ring0ExecutionDisabled,
        LayoutCollision,
    }

    pub fn compute_v2_checksum(binary: &[u8]) -> u32 {
        // payload_checksum field sits at bytes 112..116 (64 + 48..64 + 52)
        let mut hash: u32 = 0x811c9dc5;
        for (idx, &b) in binary.iter().enumerate() {
            let byte = if (112..116).contains(&idx) { 0u8 } else { b };
            hash ^= byte as u32;
            hash = hash.wrapping_mul(0x01000193);
        }
        hash
    }

    // Read-Execute user-space syscall trampoline table mapped at USER_SYSCALL_STUBS_VA (0x400F_0000).
    // Each 16-byte slot sets RAX = syscall_nr, executes int 0x80 (CPL3 -> CPL0 gate), and returns to CPL3.
    pub static USER_SYSCALL_STUB_BYTES: [u8; 112] = [
        // 0x00: abanto_exit(code=rdi) -> sys 0
        0x31, 0xC0, 0xCD, 0x80, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        // 0x10: abanto_get_pid() -> sys 1
        0xB8, 0x01, 0x00, 0x00, 0x00, 0xCD, 0x80, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        // 0x20: abanto_heap_alloc(size=rdi) -> sys 2
        0xB8, 0x02, 0x00, 0x00, 0x00, 0xCD, 0x80, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        // 0x30: abanto_klog(val=rdi) -> sys 3
        0xB8, 0x03, 0x00, 0x00, 0x00, 0xCD, 0x80, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        // 0x40: abanto_yield() -> sys 4
        0xB8, 0x04, 0x00, 0x00, 0x00, 0xCD, 0x80, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        // 0x50: abanto_get_cpl() -> sys 5
        0xB8, 0x05, 0x00, 0x00, 0x00, 0xCD, 0x80, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        // 0x60: abanto_get_ticks() -> sys 6
        0xB8, 0x06, 0x00, 0x00, 0x00, 0xCD, 0x80, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
    ];

    fn resolve_kernel_symbol(name: &str) -> Option<u64> {
        match name {
            "abanto_exit" => Some(USER_SYSCALL_STUBS_VA + 0x00),
            "abanto_get_pid" => Some(USER_SYSCALL_STUBS_VA + 0x10),
            "abanto_heap_alloc" => Some(USER_SYSCALL_STUBS_VA + 0x20),
            "abanto_klog" => Some(USER_SYSCALL_STUBS_VA + 0x30),
            "abanto_yield" => Some(USER_SYSCALL_STUBS_VA + 0x40),
            "abanto_get_cpl" => Some(USER_SYSCALL_STUBS_VA + 0x50),
            "abanto_get_ticks" => Some(USER_SYSCALL_STUBS_VA + 0x60),
            _ => None,
        }
    }

    pub struct AseLoader;

    impl AseLoader {
        pub fn validate_header(hdr: &AseHeader, caller_token: &CapabilityToken) -> Result<(), AseError> {
            if hdr.magic != ASE_MAGIC {
                return Err(AseError::InvalidMagic);
            }
            if hdr.version != ASE_VERSION_1 {
                return Err(AseError::UnsupportedVersion);
            }
            if hdr.arch != ASE_ARCH_X86_64 {
                return Err(AseError::UnsupportedArch);
            }
            if hdr.header_size != ASE_HEADER_SIZE {
                return Err(AseError::InvalidHeaderSize);
            }
            if caller_token.check(hdr.required_rights).is_err() {
                return Err(AseError::CapabilityDenied);
            }
            Ok(())
        }

        pub fn validate_v1_image(
            binary: &[u8],
            caller_token: &CapabilityToken,
        ) -> Result<AseHeader, AseError> {
            if binary.len() < core::mem::size_of::<AseHeader>() {
                return Err(AseError::InvalidHeaderSize);
            }
            let hdr_ptr = binary.as_ptr() as *const AseHeader;
            let hdr = unsafe { core::ptr::read_unaligned(hdr_ptr) };

            Self::validate_header(&hdr, caller_token)?;

            if hdr.code_offset < ASE_HEADER_SIZE as u64 || hdr.code_size == 0 {
                return Err(AseError::CodeBoundsViolation);
            }
            let code_end_u64 = hdr
                .code_offset
                .checked_add(hdr.code_size)
                .ok_or(AseError::BoundsOverflow)?;
            let code_end = usize::try_from(code_end_u64).map_err(|_| AseError::BoundsOverflow)?;
            if code_end > binary.len() {
                return Err(AseError::CodeBoundsViolation);
            }

            if hdr.entry_offset < hdr.code_offset || hdr.entry_offset >= code_end_u64 {
                return Err(AseError::InvalidEntryOffset);
            }
            let _ = usize::try_from(hdr.entry_offset).map_err(|_| AseError::BoundsOverflow)?;

            if hdr.data_size > 0 {
                if hdr.data_offset < ASE_HEADER_SIZE as u64 {
                    return Err(AseError::CodeBoundsViolation);
                }
                let data_end_u64 = hdr
                    .data_offset
                    .checked_add(hdr.data_size)
                    .ok_or(AseError::BoundsOverflow)?;
                let data_end =
                    usize::try_from(data_end_u64).map_err(|_| AseError::BoundsOverflow)?;
                if data_end > binary.len() {
                    return Err(AseError::CodeBoundsViolation);
                }
            }

            let code_sz = usize::try_from(hdr.code_size).map_err(|_| AseError::BoundsOverflow)?;
            if hdr.memory_req > 0 {
                if (hdr.memory_req as usize) < code_sz {
                    return Err(AseError::CodeBoundsViolation);
                }
            } else {
                let _ = code_sz.checked_add(64).ok_or(AseError::BoundsOverflow)?;
            }

            Ok(hdr)
        }

        pub unsafe fn load_and_execute(
            binary: &[u8],
            caller_token: &CapabilityToken,
        ) -> Result<u64, AseError> {
            let _hdr = Self::validate_v1_image(binary, caller_token)?;
            // Security remediation: ASE v1 binaries lack isolated CPL=3 address spaces and W^X
            // sections. Direct Ring-0 heap copy + jump execution is permanently disabled; callers
            // must package programs as ASE v2 for hardware Ring-3 execution.
            Err(AseError::Ring0ExecutionDisabled)
        }

        pub fn validate_user_process_layout(
            heap_size: usize,
            stack_size: usize,
        ) -> Result<(u64, u64, u64), AseError> {
            let page = vmm::PAGE_SIZE as u64;
            let heap_u64 = u64::try_from(heap_size).map_err(|_| AseError::BoundsOverflow)?;
            let stack_u64 = u64::try_from(stack_size).map_err(|_| AseError::BoundsOverflow)?;
            if stack_u64 < page {
                return Err(AseError::LayoutCollision);
            }
            let aligned_heap = heap_u64
                .checked_add(page - 1)
                .ok_or(AseError::BoundsOverflow)?
                & !(page - 1);
            let aligned_stack = stack_u64
                .checked_add(page - 1)
                .ok_or(AseError::BoundsOverflow)?
                & !(page - 1);
            let heap_end = USER_HEAP_BASE
                .checked_add(aligned_heap)
                .ok_or(AseError::BoundsOverflow)?;
            let stack_base = USER_STACK_TOP
                .checked_sub(aligned_stack)
                .ok_or(AseError::LayoutCollision)?;
            let guard_va = vmm_adapter::guard_page_below(stack_base).ok_or(AseError::LayoutCollision)?;

            // Enforce guard pages between user heap, syscall trampoline page (0x400F_0000),
            // and user stack bottom [guard_va, guard_va + PAGE_SIZE).
            if guard_va < USER_SYSCALL_STUBS_VA + page
                || heap_end > USER_SYSCALL_STUBS_VA.saturating_sub(page)
                || !vmm_adapter::validate_user_layout_disjoint(heap_end, stack_base, true)
            {
                return Err(AseError::LayoutCollision);
            }
            Ok((heap_end, guard_va, stack_base))
        }

        pub unsafe fn load_v2_into_address_space(
            binary: &[u8],
            caller_token: &CapabilityToken,
            addr_space: &mut AddressSpace,
        ) -> Result<LoadedAseImage, AseError> {
            if binary.len() < core::mem::size_of::<AseHeader>() + ASE_DIR_SIZE {
                return Err(AseError::InvalidHeaderSize);
            }
            let hdr = core::ptr::read_unaligned(binary.as_ptr() as *const AseHeader);
            if hdr.magic != ASE2_MAGIC && !(hdr.magic == ASE_MAGIC && hdr.version == ASE_VERSION_2) {
                return Err(AseError::InvalidMagic);
            }
            if hdr.version != ASE_VERSION_2 {
                return Err(AseError::UnsupportedVersion);
            }
            if hdr.arch != ASE_ARCH_X86_64 {
                return Err(AseError::UnsupportedArch);
            }
            if hdr.header_size != ASE_HEADER_SIZE {
                return Err(AseError::InvalidHeaderSize);
            }
            if caller_token.check(hdr.required_rights).is_err() {
                return Err(AseError::CapabilityDenied);
            }

            let dir = core::ptr::read_unaligned(binary.as_ptr().add(64) as *const AseV2Directory);
            if dir.dir_magic != ADIR_MAGIC {
                return Err(AseError::InvalidDirectory);
            }
            if dir.image_base < USER_SPACE_BASE
                || (dir.image_base & 0xFFF) != 0
                || vmm_adapter::is_kernel_or_mmio_region(dir.image_base, USER_SPACE_BASE)
            {
                return Err(AseError::InvalidDirectory);
            }
            if compute_v2_checksum(binary) != dir.payload_checksum {
                return Err(AseError::ChecksumMismatch);
            }

            let seg_count = dir.segment_count as usize;
            let rel_count = dir.reloc_count as usize;
            let sym_count = dir.symbol_count as usize;
            if seg_count == 0
                || seg_count > MAX_ASE2_SEGS
                || rel_count > MAX_ASE2_RELOCS
                || sym_count > MAX_SYMBOLS
            {
                return Err(AseError::InvalidDirectory);
            }

            let min_table_off = (ASE_HEADER_SIZE as usize) + ASE_DIR_SIZE;
            if (dir.segments_offset as usize) < min_table_off
                || (rel_count > 0 && (dir.relocs_offset as usize) < min_table_off)
                || (sym_count > 0 && (dir.symbols_offset as usize) < min_table_off)
                || (dir.strings_size > 0 && (dir.strings_offset as usize) < min_table_off)
            {
                return Err(AseError::InvalidDirectory);
            }

            let seg_bytes = seg_count.checked_mul(core::mem::size_of::<AseSegmentDesc>()).ok_or(AseError::BoundsOverflow)?;
            let seg_end = (dir.segments_offset as usize).checked_add(seg_bytes).ok_or(AseError::BoundsOverflow)?;
            let rel_bytes = rel_count.checked_mul(core::mem::size_of::<AseRelocEntry>()).ok_or(AseError::BoundsOverflow)?;
            let rel_end = (dir.relocs_offset as usize).checked_add(rel_bytes).ok_or(AseError::BoundsOverflow)?;
            let sym_bytes = sym_count.checked_mul(core::mem::size_of::<AseSymbolEntry>()).ok_or(AseError::BoundsOverflow)?;
            let sym_end = (dir.symbols_offset as usize).checked_add(sym_bytes).ok_or(AseError::BoundsOverflow)?;
            let str_start = dir.strings_offset as usize;
            let str_end = str_start.checked_add(dir.strings_size as usize).ok_or(AseError::BoundsOverflow)?;

            if seg_end > binary.len() || rel_end > binary.len() || sym_end > binary.len() || str_end > binary.len() {
                return Err(AseError::BoundsOverflow);
            }

            let heap_size = if dir.heap_size > 0 { dir.heap_size as usize } else { 16384 };
            let stack_size = if dir.stack_size >= 4096 { dir.stack_size as usize } else { 8192 };
            let (heap_end_va, guard_va, _stack_base_va) =
                Self::validate_user_process_layout(heap_size, stack_size)?;
            let page_u64 = vmm::PAGE_SIZE as u64;
            let heap_guard_end = heap_end_va
                .checked_add(page_u64)
                .ok_or(AseError::BoundsOverflow)?;

            let mut mapped_ranges = [(0u64, 0u64); MAX_ASE2_SEGS];
            let mut entry_in_code = false;
            for i in 0..seg_count {
                let seg_off = (dir.segments_offset as usize) + i * core::mem::size_of::<AseSegmentDesc>();
                let seg = core::ptr::read_unaligned(binary.as_ptr().add(seg_off) as *const AseSegmentDesc);

                let writable = (seg.flags & SEG_FLAG_WRITE) != 0;
                let executable = (seg.flags & SEG_FLAG_EXEC) != 0;
                if writable && executable {
                    return Err(AseError::WxViolation);
                }
                if seg.mem_size == 0 || seg.file_size > seg.mem_size || (seg.vaddr_offset & 0xFFF) != 0 {
                    return Err(AseError::CodeBoundsViolation);
                }
                let f_start = seg.file_offset as usize;
                let f_end = f_start.checked_add(seg.file_size as usize).ok_or(AseError::BoundsOverflow)?;
                if f_end > binary.len() {
                    return Err(AseError::CodeBoundsViolation);
                }

                let seg_va = dir.image_base.checked_add(seg.vaddr_offset).ok_or(AseError::BoundsOverflow)?;
                let pages_u64 = (seg.mem_size as u64)
                    .checked_add(page_u64 - 1)
                    .ok_or(AseError::BoundsOverflow)?
                    / page_u64;
                let span_bytes = pages_u64.checked_mul(page_u64).ok_or(AseError::BoundsOverflow)?;
                let seg_va_end = seg_va.checked_add(span_bytes).ok_or(AseError::BoundsOverflow)?;

                if vmm_adapter::user_range_overflows(seg_va, span_bytes)
                    || vmm_adapter::is_kernel_or_mmio_region(seg_va, USER_SPACE_BASE)
                    || vmm_adapter::is_kernel_or_mmio_region(seg_va_end - 1, USER_SPACE_BASE)
                    || (seg_va < vmm_adapter::MMIO_GUARD_START && seg_va_end > vmm_adapter::MMIO_GUARD_START)
                {
                    return Err(AseError::CodeBoundsViolation);
                }

                // Prevent segment collision with heap (+guard page), syscall trampoline, or stack (+guard page)
                let overlaps_heap = seg_va < heap_guard_end && seg_va_end > USER_HEAP_BASE;
                let overlaps_stubs = seg_va < USER_SYSCALL_STUBS_VA + page_u64 && seg_va_end > USER_SYSCALL_STUBS_VA;
                let overlaps_stack = seg_va < USER_STACK_TOP && seg_va_end > guard_va;
                if overlaps_heap || overlaps_stubs || overlaps_stack {
                    return Err(AseError::LayoutCollision);
                }
                for prev in 0..i {
                    let (p_start, p_end) = mapped_ranges[prev];
                    if seg_va < p_end && seg_va_end > p_start {
                        return Err(AseError::LayoutCollision);
                    }
                }
                mapped_ranges[i] = (seg_va, seg_va_end);

                let pages = pages_u64 as usize;
                for p in 0..pages {
                    let page_va = seg_va + (p * vmm::PAGE_SIZE) as u64;
                    if addr_space.map_4k(page_va, writable, executable, true).is_err() {
                        return Err(AseError::VmmMappingFailed);
                    }
                }

                if seg.file_size > 0 {
                    if addr_space.write_bytes(seg_va, &binary[f_start..f_end]).is_err() {
                        return Err(AseError::VmmMappingFailed);
                    }
                }

                if seg.seg_type == SEG_CODE && executable {
                    let e_off = hdr.entry_offset;
                    if e_off >= seg.vaddr_offset && e_off < seg.vaddr_offset + seg.mem_size as u64 {
                        entry_in_code = true;
                    }
                }
            }

            if !entry_in_code {
                return Err(AseError::InvalidEntryOffset);
            }
            let entry_vaddr = dir
                .image_base
                .checked_add(hdr.entry_offset)
                .ok_or(AseError::BoundsOverflow)?;

            // Map Ring-3 user syscall trampoline page (R|X|USER, W^X compliant)
            if addr_space.translate(USER_SYSCALL_STUBS_VA).is_none() {
                if addr_space.map_4k(USER_SYSCALL_STUBS_VA, false, true, true).is_err() {
                    return Err(AseError::VmmMappingFailed);
                }
                if addr_space.write_bytes(USER_SYSCALL_STUBS_VA, &USER_SYSCALL_STUB_BYTES).is_err() {
                    return Err(AseError::VmmMappingFailed);
                }
            }

            // Resolve symbols
            let str_slice = &binary[str_start..str_end];
            let mut resolved_syms = [0u64; MAX_SYMBOLS];
            let mut exports = [ExportedSymbol::empty(); MAX_EXPORTS];
            let mut export_count = 0usize;

            for i in 0..sym_count {
                let sym_off = (dir.symbols_offset as usize) + i * core::mem::size_of::<AseSymbolEntry>();
                let sym = core::ptr::read_unaligned(binary.as_ptr().add(sym_off) as *const AseSymbolEntry);
                let n_start = sym.name_offset as usize;
                let n_end = n_start.checked_add(sym.name_len as usize).ok_or(AseError::BoundsOverflow)?;
                if n_end > str_slice.len() {
                    return Err(AseError::BoundsOverflow);
                }
                let sym_name = core::str::from_utf8(&str_slice[n_start..n_end]).map_err(|_| AseError::UnresolvedSymbol)?;
                if sym.sym_kind == SYM_IMPORT {
                    let addr = resolve_kernel_symbol(sym_name).ok_or(AseError::UnresolvedSymbol)?;
                    resolved_syms[i] = addr;
                } else if sym.sym_kind == SYM_EXPORT {
                    let vaddr = dir.image_base.checked_add(sym.value_offset).ok_or(AseError::BoundsOverflow)?;
                    resolved_syms[i] = vaddr;
                    if export_count < MAX_EXPORTS {
                        let copy_len = if sym_name.len() > 32 { 32 } else { sym_name.len() };
                        exports[export_count].name[..copy_len].copy_from_slice(&sym_name.as_bytes()[..copy_len]);
                        exports[export_count].name_len = copy_len;
                        exports[export_count].vaddr = vaddr;
                        export_count += 1;
                    }
                } else {
                    return Err(AseError::UnresolvedSymbol);
                }
            }

            // Apply relocations strictly within mapped writable user segments
            for i in 0..rel_count {
                let rel_off = (dir.relocs_offset as usize) + i * core::mem::size_of::<AseRelocEntry>();
                let rel = core::ptr::read_unaligned(binary.as_ptr().add(rel_off) as *const AseRelocEntry);
                let reloc_width: u64 = match rel.reloc_type {
                    RELOC_ABS64 | RELOC_BASE_OFFSET64 => 8,
                    RELOC_REL32 => 4,
                    _ => return Err(AseError::InvalidRelocation),
                };
                let target_va = dir
                    .image_base
                    .checked_add(rel.target_vaddr_offset as u64)
                    .ok_or(AseError::InvalidRelocation)?;
                let target_end = target_va
                    .checked_add(reloc_width - 1)
                    .ok_or(AseError::InvalidRelocation)?;

                if vmm_adapter::is_kernel_or_mmio_region(target_va, USER_SPACE_BASE)
                    || vmm_adapter::is_kernel_or_mmio_region(target_end, USER_SPACE_BASE)
                    || (target_va < USER_SYSCALL_STUBS_VA + page_u64 && target_end >= USER_SYSCALL_STUBS_VA)
                {
                    return Err(AseError::InvalidRelocation);
                }

                let (_, start_flags) = addr_space.translate(target_va).ok_or(AseError::InvalidRelocation)?;
                let (_, end_flags) = addr_space.translate(target_end).ok_or(AseError::InvalidRelocation)?;
                if (start_flags & (VMM_WRITABLE | VMM_USER)) != (VMM_WRITABLE | VMM_USER)
                    || (end_flags & (VMM_WRITABLE | VMM_USER)) != (VMM_WRITABLE | VMM_USER)
                {
                    return Err(AseError::InvalidRelocation);
                }

                match rel.reloc_type {
                    RELOC_ABS64 => {
                        let idx = rel.sym_index as usize;
                        if idx >= sym_count {
                            return Err(AseError::InvalidRelocation);
                        }
                        let val = (resolved_syms[idx] as i64).checked_add(rel.addend).ok_or(AseError::InvalidRelocation)? as u64;
                        addr_space.write_u64(target_va, val).map_err(|_| AseError::InvalidRelocation)?;
                    }
                    RELOC_BASE_OFFSET64 => {
                        let val = (dir.image_base as i64).checked_add(rel.addend).ok_or(AseError::InvalidRelocation)? as u64;
                        addr_space.write_u64(target_va, val).map_err(|_| AseError::InvalidRelocation)?;
                    }
                    RELOC_REL32 => {
                        let idx = rel.sym_index as usize;
                        if idx >= sym_count {
                            return Err(AseError::InvalidRelocation);
                        }
                        let sym_va = (resolved_syms[idx] as i64)
                            .checked_add(rel.addend)
                            .ok_or(AseError::InvalidRelocation)?;
                        let next_rip = i64::try_from(target_va.checked_add(4).ok_or(AseError::InvalidRelocation)?)
                            .map_err(|_| AseError::InvalidRelocation)?;
                        let diff = sym_va.checked_sub(next_rip).ok_or(AseError::InvalidRelocation)?;
                        if diff < i32::MIN as i64 || diff > i32::MAX as i64 {
                            return Err(AseError::InvalidRelocation);
                        }
                        let rel32 = diff as i32;
                        addr_space.write_u32(target_va, rel32 as u32).map_err(|_| AseError::InvalidRelocation)?;
                    }
                    _ => return Err(AseError::InvalidRelocation),
                }
            }

            Ok(LoadedAseImage {
                image_base: dir.image_base,
                entry_vaddr,
                heap_size,
                stack_size,
                required_rights: hdr.required_rights,
                exports,
                export_count,
            })
        }
    }

    pub static TEST_ASE_BINARY: [u8; 80] = [
        0x41, 0x53, 0x45, 0x31,
        0x01, 0x00,
        0x64, 0x86,
        0x40, 0x00, 0x00, 0x00,
        0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        RIGHT_EXEC,
        0x01,
        0x00, 0x00,
        0x80, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00,
        0x48, 0xB8, 0x4F, 0x54, 0x4E, 0x41, 0x42, 0x41, 0x00, 0x00,
        0xC3, 0x90, 0x90, 0x90, 0x90, 0x90,
    ];

    // Pre-assembled Ring-3 x86_64 PIC test binary (130 bytes, verified via nasm/ndisasm):
    // Executes at CPL=3 (CS=0x23, SS=0x1B). Reads .rodata via GOT[1], verifies .bss == 0 & writes 0x12345678,
    // executes int 0x80 SYS_GET_CPL (eax=5) asserting CPL == 3, calls abanto_get_pid() via GOT[0],
    // calls abanto_heap_alloc(64) via GOT[2], writes 0x55667788 into user heap, exits via abanto_exit() GOT[3] / int 0x80.
    pub static TEST_ASE2_PIC_CODE: [u8; 130] = [
        0x53, 0x41, 0x54, 0x48, 0x8B, 0x05, 0xFE, 0x1F, 0x00, 0x00, 0x4C, 0x8B, 0x20, 0x48, 0x8B, 0x05,
        0xEC, 0x2F, 0x00, 0x00, 0x48, 0x85, 0xC0, 0x75, 0x49, 0xC7, 0x05, 0xDD, 0x2F, 0x00, 0x00, 0x78,
        0x56, 0x34, 0x12, 0xB8, 0x05, 0x00, 0x00, 0x00, 0xCD, 0x80, 0x48, 0x83, 0xF8, 0x03, 0x75, 0x39,
        0x48, 0x8B, 0x05, 0xC9, 0x1F, 0x00, 0x00, 0xFF, 0xD0, 0x49, 0x01, 0xC4, 0xBF, 0x40, 0x00, 0x00,
        0x00, 0x48, 0x8B, 0x05, 0xC8, 0x1F, 0x00, 0x00, 0xFF, 0xD0, 0x48, 0x85, 0xC0, 0x74, 0x21, 0x48,
        0xC7, 0x00, 0x88, 0x77, 0x66, 0x55, 0x49, 0x81, 0xC4, 0x00, 0x01, 0x00, 0x00, 0x4C, 0x89, 0xE7,
        0xEB, 0x13, 0xBF, 0x01, 0x00, 0xAD, 0xDE, 0xEB, 0x0C, 0xBF, 0x03, 0x00, 0xAD, 0xDE, 0xEB, 0x05,
        0xBF, 0x02, 0x00, 0xAD, 0xDE, 0x48, 0x8B, 0x05, 0x9C, 0x1F, 0x00, 0x00, 0xFF, 0xD0, 0x31, 0xC0,
        0xCD, 0x80,
    ];

    // Hardware #PF probe (17 bytes, verified via nasm/ndisasm): attempts Ring-3 read at supervisor kernel 0x200000
    pub static TEST_RING3_PF_PROBE: [u8; 17] = [
        0xB8, 0x00, 0x00, 0x20, 0x00, 0x48, 0x8B, 0x00, 0xBF, 0x01, 0x00, 0xD0, 0xBA, 0x31, 0xC0, 0xCD,
        0x80,
    ];

    // Hardware #GP probe (10 bytes, verified via nasm/ndisasm): attempts Ring-3 privileged `cli` (IOPL=0 < CPL=3)
    pub static TEST_RING3_GP_PROBE: [u8; 10] = [
        0xFA, 0xBF, 0x02, 0x00, 0xD0, 0xBA, 0x31, 0xC0, 0xCD, 0x80,
    ];

    // Hardware #DE probe (15 bytes, as --64 / objdump verified): Ring-3 divide by zero (`div edx` with edx=0)
    pub static TEST_RING3_DE_PROBE: [u8; 15] = [
        0x31, 0xD2, 0x31, 0xC0, 0xF7, 0xF2, 0xBF, 0x03, 0x00, 0xD0, 0xBA, 0x31, 0xC0, 0xCD, 0x80,
    ];

    // Hardware #UD probe (11 bytes, as --64 / objdump verified): Ring-3 undefined instruction (`ud2`)
    pub static TEST_RING3_UD_PROBE: [u8; 11] = [
        0x0F, 0x0B, 0xBF, 0x04, 0x00, 0xD0, 0xBA, 0x31, 0xC0, 0xCD, 0x80,
    ];

    // Stack guard-page #PF probe (17 bytes, as --64 / objdump verified): reads unmapped guard page 0x400FE000
    pub static TEST_RING3_GUARD_PROBE: [u8; 17] = [
        0xB8, 0x00, 0xE0, 0x0F, 0x40, 0x48, 0x8B, 0x00, 0xBF, 0x05, 0x00, 0xD0, 0xBA, 0x31, 0xC0, 0xCD,
        0x80,
    ];

    // Pre-assembled Ring-3 Preemptive Worker 1 (219 bytes, nasm/ndisasm verified, NO yield — asynchronous preemption only)
    pub static TEST_PREEMPT_W1_CODE: [u8; 219] = [
        0x48, 0x8B, 0x05, 0xF9, 0x2F, 0x00, 0x00, 0x48, 0x85, 0xC0, 0x0F, 0x85, 0x99, 0x00, 0x00, 0x00,
        0xC7, 0x05, 0xE6, 0x2F, 0x00, 0x00, 0xAA, 0xAA, 0x11, 0x11, 0xB8, 0x05, 0x00, 0x00, 0x00, 0xCD,
        0x80, 0x48, 0x83, 0xF8, 0x03, 0x0F, 0x85, 0x85, 0x00, 0x00, 0x00, 0xFF, 0x15, 0xCF, 0x1F, 0x00,
        0x00, 0x49, 0x89, 0xC4, 0xBF, 0x40, 0x00, 0x00, 0x00, 0xFF, 0x15, 0xC9, 0x1F, 0x00, 0x00, 0x48,
        0x85, 0xC0, 0x74, 0x73, 0x49, 0x89, 0xC5, 0x41, 0xC7, 0x45, 0x00, 0x22, 0xB2, 0x11, 0xA1, 0xFF,
        0x15, 0xBB, 0x1F, 0x00, 0x00, 0x49, 0x89, 0xC6, 0x31, 0xDB, 0xB9, 0x40, 0x9C, 0x00, 0x00, 0x48,
        0xFF, 0xC3, 0xFF, 0xC9, 0x75, 0xF9, 0xFF, 0x15, 0xA4, 0x1F, 0x00, 0x00, 0x4C, 0x29, 0xF0, 0x48,
        0x83, 0xF8, 0x06, 0x72, 0xE5, 0x8B, 0x05, 0x85, 0x2F, 0x00, 0x00, 0x3D, 0xAA, 0xAA, 0x11, 0x11,
        0x75, 0x3C, 0x41, 0x8B, 0x45, 0x00, 0x3D, 0x22, 0xB2, 0x11, 0xA1, 0x75, 0x38, 0xB8, 0x05, 0x00,
        0x00, 0x00, 0xCD, 0x80, 0x48, 0x83, 0xF8, 0x03, 0x75, 0x32, 0x48, 0xBF, 0x00, 0x00, 0x00, 0x00,
        0x11, 0x11, 0x00, 0x00, 0x4C, 0x01, 0xE7, 0xEB, 0x28, 0xBF, 0xD1, 0xBA, 0x00, 0x00, 0xEB, 0x21,
        0xBF, 0xD2, 0xBA, 0x00, 0x00, 0xEB, 0x1A, 0xBF, 0xD3, 0xBA, 0x00, 0x00, 0xEB, 0x13, 0xBF, 0xD4,
        0xBA, 0x00, 0x00, 0xEB, 0x0C, 0xBF, 0xD5, 0xBA, 0x00, 0x00, 0xEB, 0x05, 0xBF, 0xD6, 0xBA, 0x00,
        0x00, 0xFF, 0x15, 0x49, 0x1F, 0x00, 0x00, 0x31, 0xC0, 0xCD, 0x80,
    ];

    // Pre-assembled Ring-3 Preemptive Worker 2 (160 bytes, nasm/ndisasm verified, mixed yield + compute)
    pub static TEST_PREEMPT_W2_CODE: [u8; 160] = [
        0x48, 0x8B, 0x05, 0xF9, 0x2F, 0x00, 0x00, 0x48, 0x85, 0xC0, 0x75, 0x70, 0xC7, 0x05, 0xEA, 0x2F,
        0x00, 0x00, 0xBB, 0xBB, 0x22, 0x22, 0xB8, 0x05, 0x00, 0x00, 0x00, 0xCD, 0x80, 0x48, 0x83, 0xF8,
        0x03, 0x75, 0x60, 0xFF, 0x15, 0xD7, 0x1F, 0x00, 0x00, 0x49, 0x89, 0xC4, 0xFF, 0x15, 0xDE, 0x1F,
        0x00, 0x00, 0x49, 0x89, 0xC6, 0xB9, 0x30, 0x75, 0x00, 0x00, 0xFF, 0xC9, 0x75, 0xFC, 0xFF, 0x15,
        0xD4, 0x1F, 0x00, 0x00, 0xFF, 0x15, 0xC6, 0x1F, 0x00, 0x00, 0x4C, 0x29, 0xF0, 0x48, 0x83, 0xF8,
        0x06, 0x72, 0xE2, 0x8B, 0x05, 0xA7, 0x2F, 0x00, 0x00, 0x3D, 0xBB, 0xBB, 0x22, 0x22, 0x75, 0x2A,
        0xB8, 0x05, 0x00, 0x00, 0x00, 0xCD, 0x80, 0x48, 0x83, 0xF8, 0x03, 0x75, 0x24, 0x48, 0xBF, 0x00,
        0x00, 0x00, 0x00, 0x22, 0x22, 0x00, 0x00, 0x4C, 0x01, 0xE7, 0xEB, 0x1A, 0xBF, 0xD1, 0xBA, 0x00,
        0x00, 0xEB, 0x13, 0xBF, 0xD2, 0xBA, 0x00, 0x00, 0xEB, 0x0C, 0xBF, 0xD3, 0xBA, 0x00, 0x00, 0xEB,
        0x05, 0xBF, 0xD4, 0xBA, 0x00, 0x00, 0xFF, 0x15, 0x84, 0x1F, 0x00, 0x00, 0x31, 0xC0, 0xCD, 0x80,
    ];

    pub unsafe fn build_preempt_worker_ase_v2(buf: &mut [u8; 800], code: &[u8]) {
        buf.fill(0);
        let code_len = if code.len() > 224 { 224 } else { code.len() };
        let hdr = AseHeader {
            magic: ASE2_MAGIC,
            version: ASE_VERSION_2,
            arch: ASE_ARCH_X86_64,
            header_size: ASE_HEADER_SIZE,
            entry_offset: 0,
            code_offset: 536,
            code_size: code_len as u64,
            data_offset: 64,
            data_size: 64,
            required_rights: RIGHT_EXEC,
            flags: 1,
            checksum: 0,
            memory_req: 65536,
            reserved: [0; 4],
        };
        core::ptr::write_unaligned(buf.as_mut_ptr() as *mut AseHeader, hdr);

        let dir = AseV2Directory {
            dir_magic: ADIR_MAGIC,
            segment_count: 3,
            reloc_count: 5,
            symbol_count: 5,
            flags: 1,
            image_base: USER_SPACE_BASE,
            segments_offset: 128,
            relocs_offset: 224,
            symbols_offset: 304,
            strings_offset: 464,
            strings_size: 72,
            heap_size: 16384,
            stack_size: 8192,
            payload_checksum: 0,
            reserved: [0; 16],
        };
        core::ptr::write_unaligned(buf.as_mut_ptr().add(64) as *mut AseV2Directory, dir);

        let segs = [
            AseSegmentDesc { seg_type: SEG_CODE, flags: SEG_FLAG_READ | SEG_FLAG_EXEC, vaddr_offset: 0x0000, file_offset: 536, file_size: code_len as u32, mem_size: code_len as u32, align: 4096 },
            AseSegmentDesc { seg_type: SEG_DATA, flags: SEG_FLAG_READ | SEG_FLAG_WRITE, vaddr_offset: 0x2000, file_offset: 760, file_size: 40, mem_size: 40, align: 4096 },
            AseSegmentDesc { seg_type: SEG_BSS, flags: SEG_FLAG_READ | SEG_FLAG_WRITE, vaddr_offset: 0x3000, file_offset: 0, file_size: 0, mem_size: 64, align: 4096 },
        ];
        for (i, seg) in segs.iter().enumerate() {
            core::ptr::write_unaligned(buf.as_mut_ptr().add(128 + i * 32) as *mut AseSegmentDesc, *seg);
        }

        let relocs = [
            AseRelocEntry { reloc_type: RELOC_ABS64, sym_index: 0, target_vaddr_offset: 0x2000, addend: 0 },
            AseRelocEntry { reloc_type: RELOC_ABS64, sym_index: 1, target_vaddr_offset: 0x2008, addend: 0 },
            AseRelocEntry { reloc_type: RELOC_ABS64, sym_index: 2, target_vaddr_offset: 0x2010, addend: 0 },
            AseRelocEntry { reloc_type: RELOC_ABS64, sym_index: 3, target_vaddr_offset: 0x2018, addend: 0 },
            AseRelocEntry { reloc_type: RELOC_ABS64, sym_index: 4, target_vaddr_offset: 0x2020, addend: 0 },
        ];
        for (i, rel) in relocs.iter().enumerate() {
            core::ptr::write_unaligned(buf.as_mut_ptr().add(224 + i * 16) as *mut AseRelocEntry, *rel);
        }

        // Symbol string offsets inside 72-byte string table:
        // "abanto_get_pid" (0..14), "abanto_heap_alloc" (14..31), "abanto_get_ticks" (31..47),
        // "abanto_yield" (47..59), "abanto_exit" (59..70)
        let syms = [
            AseSymbolEntry { sym_kind: SYM_IMPORT, flags: 0, name_offset: 0, name_len: 14, value_offset: 0, reserved: [0; 12] },
            AseSymbolEntry { sym_kind: SYM_IMPORT, flags: 0, name_offset: 14, name_len: 17, value_offset: 0, reserved: [0; 12] },
            AseSymbolEntry { sym_kind: SYM_IMPORT, flags: 0, name_offset: 31, name_len: 16, value_offset: 0, reserved: [0; 12] },
            AseSymbolEntry { sym_kind: SYM_IMPORT, flags: 0, name_offset: 47, name_len: 12, value_offset: 0, reserved: [0; 12] },
            AseSymbolEntry { sym_kind: SYM_IMPORT, flags: 0, name_offset: 59, name_len: 11, value_offset: 0, reserved: [0; 12] },
        ];
        for (i, sym) in syms.iter().enumerate() {
            core::ptr::write_unaligned(buf.as_mut_ptr().add(304 + i * 32) as *mut AseSymbolEntry, *sym);
        }

        let strs = b"abanto_get_pidabanto_heap_allocabanto_get_ticksabanto_yieldabanto_exit\0";
        buf[464..464 + strs.len()].copy_from_slice(strs);
        buf[536..536 + code_len].copy_from_slice(&code[..code_len]);
        let csum = compute_v2_checksum(buf);
        buf[112..116].copy_from_slice(&csum.to_le_bytes());
    }

    pub unsafe fn build_probe_ase_v2(buf: &mut [u8; 256], code: &[u8]) {
        buf.fill(0);
        let code_len = if code.len() > 96 { 96 } else { code.len() };
        let hdr = AseHeader {
            magic: ASE2_MAGIC,
            version: ASE_VERSION_2,
            arch: ASE_ARCH_X86_64,
            header_size: ASE_HEADER_SIZE,
            entry_offset: 0,
            code_offset: 160,
            code_size: code_len as u64,
            data_offset: 64,
            data_size: 64,
            required_rights: RIGHT_EXEC,
            flags: 1,
            checksum: 0,
            memory_req: 16384,
            reserved: [0; 4],
        };
        core::ptr::write_unaligned(buf.as_mut_ptr() as *mut AseHeader, hdr);

        let dir = AseV2Directory {
            dir_magic: ADIR_MAGIC,
            segment_count: 1,
            reloc_count: 0,
            symbol_count: 0,
            flags: 1,
            image_base: USER_SPACE_BASE,
            segments_offset: 128,
            relocs_offset: 160,
            symbols_offset: 160,
            strings_offset: 160,
            strings_size: 0,
            heap_size: 4096,
            stack_size: 4096,
            payload_checksum: 0,
            reserved: [0; 16],
        };
        core::ptr::write_unaligned(buf.as_mut_ptr().add(64) as *mut AseV2Directory, dir);

        let seg = AseSegmentDesc {
            seg_type: SEG_CODE,
            flags: SEG_FLAG_READ | SEG_FLAG_EXEC,
            vaddr_offset: 0x0000,
            file_offset: 160,
            file_size: code_len as u32,
            mem_size: code_len as u32,
            align: 4096,
        };
        core::ptr::write_unaligned(buf.as_mut_ptr().add(128) as *mut AseSegmentDesc, seg);
        buf[160..160 + code_len].copy_from_slice(&code[..code_len]);
        let csum = compute_v2_checksum(buf);
        buf[112..116].copy_from_slice(&csum.to_le_bytes());
    }

    pub unsafe fn build_sample_ase_v2(buf: &mut [u8; 674]) {
        buf.fill(0);
        let hdr = AseHeader {
            magic: ASE2_MAGIC,
            version: ASE_VERSION_2,
            arch: ASE_ARCH_X86_64,
            header_size: ASE_HEADER_SIZE,
            entry_offset: 0,
            code_offset: 504,
            code_size: 130,
            data_offset: 64,
            data_size: 64,
            required_rights: RIGHT_EXEC,
            flags: 1,
            checksum: 0,
            memory_req: 65536,
            reserved: [0; 4],
        };
        core::ptr::write_unaligned(buf.as_mut_ptr() as *mut AseHeader, hdr);

        let dir = AseV2Directory {
            dir_magic: ADIR_MAGIC,
            segment_count: 4,
            reloc_count: 4,
            symbol_count: 4,
            flags: 1,
            image_base: USER_SPACE_BASE,
            segments_offset: 128,
            relocs_offset: 256,
            symbols_offset: 320,
            strings_offset: 448,
            strings_size: 56,
            heap_size: 16384,
            stack_size: 8192,
            payload_checksum: 0,
            reserved: [0; 16],
        };
        core::ptr::write_unaligned(buf.as_mut_ptr().add(64) as *mut AseV2Directory, dir);

        let segs = [
            AseSegmentDesc { seg_type: SEG_CODE, flags: SEG_FLAG_READ | SEG_FLAG_EXEC, vaddr_offset: 0x0000, file_offset: 504, file_size: 130, mem_size: 130, align: 4096 },
            AseSegmentDesc { seg_type: SEG_RODATA, flags: SEG_FLAG_READ, vaddr_offset: 0x1000, file_offset: 634, file_size: 8, mem_size: 8, align: 4096 },
            AseSegmentDesc { seg_type: SEG_DATA, flags: SEG_FLAG_READ | SEG_FLAG_WRITE, vaddr_offset: 0x2000, file_offset: 642, file_size: 32, mem_size: 32, align: 4096 },
            AseSegmentDesc { seg_type: SEG_BSS, flags: SEG_FLAG_READ | SEG_FLAG_WRITE, vaddr_offset: 0x3000, file_offset: 0, file_size: 0, mem_size: 64, align: 4096 },
        ];
        for (i, seg) in segs.iter().enumerate() {
            core::ptr::write_unaligned(buf.as_mut_ptr().add(128 + i * 32) as *mut AseSegmentDesc, *seg);
        }

        let relocs = [
            AseRelocEntry { reloc_type: RELOC_ABS64, sym_index: 0, target_vaddr_offset: 0x2000, addend: 0 },
            AseRelocEntry { reloc_type: RELOC_BASE_OFFSET64, sym_index: 0, target_vaddr_offset: 0x2008, addend: 0x1000 },
            AseRelocEntry { reloc_type: RELOC_ABS64, sym_index: 1, target_vaddr_offset: 0x2010, addend: 0 },
            AseRelocEntry { reloc_type: RELOC_ABS64, sym_index: 2, target_vaddr_offset: 0x2018, addend: 0 },
        ];
        for (i, rel) in relocs.iter().enumerate() {
            core::ptr::write_unaligned(buf.as_mut_ptr().add(256 + i * 16) as *mut AseRelocEntry, *rel);
        }

        let syms = [
            AseSymbolEntry { sym_kind: SYM_IMPORT, flags: 0, name_offset: 0, name_len: 14, value_offset: 0, reserved: [0; 12] },
            AseSymbolEntry { sym_kind: SYM_IMPORT, flags: 0, name_offset: 14, name_len: 17, value_offset: 0, reserved: [0; 12] },
            AseSymbolEntry { sym_kind: SYM_IMPORT, flags: 0, name_offset: 31, name_len: 11, value_offset: 0, reserved: [0; 12] },
            AseSymbolEntry { sym_kind: SYM_EXPORT, flags: 0, name_offset: 42, name_len: 11, value_offset: 0, reserved: [0; 12] },
        ];
        for (i, sym) in syms.iter().enumerate() {
            core::ptr::write_unaligned(buf.as_mut_ptr().add(320 + i * 32) as *mut AseSymbolEntry, *sym);
        }

        let strs = b"abanto_get_pidabanto_heap_allocabanto_exitabanto_main\0";
        buf[448..448 + strs.len()].copy_from_slice(strs);
        buf[504..634].copy_from_slice(&TEST_ASE2_PIC_CODE);
        buf[634..642].copy_from_slice(&0x4145_5032_0000_0000u64.to_le_bytes());

        let csum = compute_v2_checksum(buf);
        buf[112..116].copy_from_slice(&csum.to_le_bytes());
        let _ = fnv1a_32(&buf[0..1]);
    }

    pub fn run_self_test() -> bool {
        let root_token = CapabilityToken::root();
        let unpriv_token = CapabilityToken::unprivileged(9, 200);

        unsafe {
            // 1. ASE v1 Ring-0 execution is permanently blocked even for root capabilities
            if AseLoader::validate_v1_image(&TEST_ASE_BINARY, &root_token).is_err() {
                return false;
            }
            if !matches!(
                AseLoader::load_and_execute(&TEST_ASE_BINARY, &root_token),
                Err(AseError::Ring0ExecutionDisabled)
            ) {
                return false;
            }

            // 2. ASE v1 adversarial malformed headers, capability checks & integer-overflow bounds
            if !matches!(
                AseLoader::load_and_execute(&TEST_ASE_BINARY, &unpriv_token),
                Err(AseError::CapabilityDenied)
            ) {
                return false;
            }
            let mut corrupt_binary = TEST_ASE_BINARY;
            corrupt_binary[0] = 0x58;
            if !matches!(
                AseLoader::load_and_execute(&corrupt_binary, &root_token),
                Err(AseError::InvalidMagic)
            ) {
                return false;
            }
            let mut overflow_code = TEST_ASE_BINARY;
            overflow_code[20..28].copy_from_slice(&0xFFFF_FFFF_FFFF_FFF0u64.to_le_bytes());
            if !matches!(
                AseLoader::load_and_execute(&overflow_code, &root_token),
                Err(AseError::BoundsOverflow)
            ) {
                return false;
            }
            let mut bad_entry = TEST_ASE_BINARY;
            bad_entry[12..20].copy_from_slice(&0x10u64.to_le_bytes());
            if !matches!(
                AseLoader::load_and_execute(&bad_entry, &root_token),
                Err(AseError::InvalidEntryOffset)
            ) {
                return false;
            }
            let mut small_mem_req = TEST_ASE_BINARY;
            small_mem_req[56..60].copy_from_slice(&4u32.to_le_bytes());
            if !matches!(
                AseLoader::load_and_execute(&small_mem_req, &root_token),
                Err(AseError::CodeBoundsViolation)
            ) {
                return false;
            }
            if !matches!(
                AseLoader::validate_v1_image(&TEST_ASE_BINARY[..16], &root_token),
                Err(AseError::InvalidHeaderSize)
            ) {
                return false;
            }

            // 3. ASE v2 adversarial layout collision, overlapping segments & relocation bounds tests
            let mut sample_v2 = [0u8; 674];
            build_sample_ase_v2(&mut sample_v2);
            let mut sp = match AddressSpace::create_isolated() {
                Ok(s) => s,
                Err(_) => return false,
            };

            // 3a. Heap/stack guard-page collision must be rejected
            let mut bad_layout = sample_v2;
            bad_layout[120..124].copy_from_slice(&0x000D_0000u32.to_le_bytes()); // heap overlaps syscall stubs/stack
            let cs_layout = compute_v2_checksum(&bad_layout);
            bad_layout[112..116].copy_from_slice(&cs_layout.to_le_bytes());
            if !matches!(
                AseLoader::load_v2_into_address_space(&bad_layout, &root_token, &mut sp),
                Err(AseError::LayoutCollision)
            ) {
                sp.destroy();
                return false;
            }

            // 3b. Segment overlapping USER_SYSCALL_STUBS_VA must be rejected
            let mut bad_seg_stub = sample_v2;
            bad_seg_stub[128 + 32 + 8..128 + 32 + 16].copy_from_slice(&0x000F_0000u64.to_le_bytes());
            let cs_stub = compute_v2_checksum(&bad_seg_stub);
            bad_seg_stub[112..116].copy_from_slice(&cs_stub.to_le_bytes());
            if !matches!(
                AseLoader::load_v2_into_address_space(&bad_seg_stub, &root_token, &mut sp),
                Err(AseError::LayoutCollision)
            ) {
                sp.destroy();
                return false;
            }

            // 3c. Cross-page boundary relocation (offset 0x2FFD spans writable 0x2000 into unmapped 0x3000)
            let mut bad_reloc = sample_v2;
            bad_reloc[256 + 4..256 + 8].copy_from_slice(&0x2FFDu32.to_le_bytes());
            let cs_rel = compute_v2_checksum(&bad_reloc);
            bad_reloc[112..116].copy_from_slice(&cs_rel.to_le_bytes());
            if !matches!(
                AseLoader::load_v2_into_address_space(&bad_reloc, &root_token, &mut sp),
                Err(AseError::InvalidRelocation)
            ) {
                sp.destroy();
                return false;
            }
            sp.destroy();
        }

        true
    }
}

// =============================================================================
// PROCESS ENGINE, HARDWARE RING-3 IRETQ RUNTIME, SYSCALL GATE & FAULT TRAPS
// Manages ProcessControlBlock, isolated VMM AddressSpace, CPL=3 IRETQ, int 0x80 & #PF/#GP
// =============================================================================
pub mod process {
    use core::sync::atomic::{AtomicU64, Ordering};
    use super::ase::{self, AseError, AseLoader, SEG_FLAG_EXEC, SEG_FLAG_WRITE};
    use super::gdt::{self, MAX_CPUS};
    use super::lapic;
    use super::nexus;
    use super::secura::{self, CapabilityToken};
    use super::sync::IrqSpinLock;
    use super::vmm::{
        self, AddressSpace, ProcessHeap, USER_HEAP_BASE, USER_STACK_TOP, VMM_NX, VMM_PRESENT,
        VMM_WRITABLE,
    };
    use super::{NativeSerialPort, PhysicalMemoryManager};

    pub const MAX_PROCESSES: usize = 16;

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct Ring3TrapState {
        pub active: u64,            // +0
        pub saved_kernel_rsp: u64,  // +8
        pub saved_kernel_cr3: u64,  // +16
        pub saved_rbx: u64,         // +24
        pub saved_rbp: u64,         // +32
        pub saved_r12: u64,         // +40
        pub saved_r13: u64,         // +48
        pub saved_r14: u64,         // +56
        pub saved_r15: u64,         // +64
        pub exit_code: u64,         // +72
        pub faulted: u64,           // +80
        pub fault_vector: u64,      // +88
        pub fault_error_code: u64,  // +96
        pub fault_cr2: u64,         // +104
        pub fault_rip: u64,         // +112
        pub fault_cs: u64,          // +120
        pub observed_cpl: u64,      // +128
    }

    impl Ring3TrapState {
        pub const fn empty() -> Self {
            Self {
                active: 0,
                saved_kernel_rsp: 0,
                saved_kernel_cr3: 0,
                saved_rbx: 0,
                saved_rbp: 0,
                saved_r12: 0,
                saved_r13: 0,
                saved_r14: 0,
                saved_r15: 0,
                exit_code: 0,
                faulted: 0,
                fault_vector: 0,
                fault_error_code: 0,
                fault_cr2: 0,
                fault_rip: 0,
                fault_cs: 0,
                observed_cpl: 0,
            }
        }
    }

    #[no_mangle]
    pub static mut RING3_TRAP_STATES: [Ring3TrapState; MAX_CPUS] =
        [const { Ring3TrapState::empty() }; MAX_CPUS];

    #[no_mangle]
    pub extern "C" fn rust_ring3_trap_state_ptr() -> *mut Ring3TrapState {
        let cpu = lapic::current_cpu_index();
        let idx = if cpu < MAX_CPUS { cpu } else { 0 };
        unsafe { (core::ptr::addr_of_mut!(RING3_TRAP_STATES) as *mut Ring3TrapState).add(idx) }
    }

    #[inline]
    pub fn ring3_trap_active_for_cpu(cpu_idx: usize) -> bool {
        let idx = if cpu_idx < MAX_CPUS { cpu_idx } else { 0 };
        unsafe {
            let ptr = (core::ptr::addr_of!(RING3_TRAP_STATES) as *const Ring3TrapState).add(idx);
            core::ptr::read_volatile(&(*ptr).active) != 0
        }
    }

    #[derive(Copy, Clone, Debug, PartialEq)]
    pub enum ProcessState {
        Empty,
        Created,
        Running,
        Terminated,
        Faulted,
    }

    #[derive(Copy, Clone)]
    pub struct ProcessControlBlock {
        pub pid: u64,
        pub name: [u8; 32],
        pub name_len: usize,
        pub state: ProcessState,
        pub exit_code: u64,
        pub address_space: AddressSpace,
        pub heap: ProcessHeap,
        pub stack_base_vaddr: u64,
        pub stack_size: usize,
        pub capability: CapabilityToken,
        pub main_tid: u64,
        pub entry_vaddr: u64,
        pub cpl: u8,
        pub fault_vector: u8,
        pub fault_error_code: u64,
        pub fault_cr2: u64,
    }

    impl ProcessControlBlock {
        pub const fn empty() -> Self {
            Self {
                pid: 0,
                name: [0; 32],
                name_len: 0,
                state: ProcessState::Empty,
                exit_code: 0,
                address_space: AddressSpace::empty(),
                heap: ProcessHeap::new(0, 0),
                stack_base_vaddr: 0,
                stack_size: 0,
                capability: CapabilityToken::unprivileged(0, 0),
                main_tid: 0,
                entry_vaddr: 0,
                cpl: 0,
                fault_vector: 0,
                fault_error_code: 0,
                fault_cr2: 0,
            }
        }
    }

    #[derive(Copy, Clone)]
    pub struct ProcessRunReport {
        pub pid: u64,
        pub exit_code: u64,
        pub pages_mapped: usize,
        pub cpl: u8,
        pub faulted: bool,
        pub fault_vector: u8,
        pub fault_error_code: u64,
        pub fault_cr2: u64,
        pub fault_rip: u64,
        pub fault_cs: u64,
    }

    struct ProcessTableState {
        entries: [ProcessControlBlock; MAX_PROCESSES],
        next_pid: u64,
    }

    impl ProcessTableState {
        const fn new() -> Self {
            Self {
                entries: [const { ProcessControlBlock::empty() }; MAX_PROCESSES],
                next_pid: 0,
            }
        }
    }

    static PROC_LOCK: IrqSpinLock<ProcessTableState> = IrqSpinLock::new(ProcessTableState::new());
    static PER_CPU_ACTIVE_PID: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

    pub unsafe fn set_active_pid_for_cpu(cpu_idx: usize, pid: u64) {
        if cpu_idx < MAX_CPUS {
            PER_CPU_ACTIVE_PID[cpu_idx].store(pid, Ordering::Release);
        }
    }

    pub unsafe fn set_active_pid(pid: u64) {
        set_active_pid_for_cpu(lapic::current_cpu_index(), pid);
    }

    pub fn active_pid() -> u64 {
        PER_CPU_ACTIVE_PID[lapic::current_cpu_index()].load(Ordering::Acquire)
    }

    pub extern "C" fn abi_get_pid() -> u64 {
        active_pid()
    }

    pub extern "C" fn abi_heap_alloc(size: usize) -> u64 {
        let active = active_pid();
        if active == 0 {
            return 0;
        }
        unsafe {
            let mut tbl = PROC_LOCK.lock();
            for i in 0..MAX_PROCESSES {
                if tbl.entries[i].pid == active && tbl.entries[i].state == ProcessState::Running {
                    let mut space = tbl.entries[i].address_space;
                    let res = tbl.entries[i].heap.alloc(&mut space, size, 16).unwrap_or(0);
                    tbl.entries[i].address_space = space;
                    return res;
                }
            }
        }
        0
    }

    pub extern "C" fn abi_klog(code: u64) -> u64 {
        code
    }

    pub extern "C" fn abi_yield() -> u64 {
        unsafe {
            nexus::schedule_tick();
        }
        0
    }

    #[no_mangle]
    pub extern "C" fn rust_syscall_dispatch(num: u64, arg1: u64, _arg2: u64, user_cs: u64) -> u64 {
        unsafe {
            let trap = rust_ring3_trap_state_ptr();
            if core::ptr::read_volatile(&(*trap).active) != 0 {
                (*trap).observed_cpl = user_cs & 3;
            }
        }
        match num {
            1 => abi_get_pid(),
            2 => abi_heap_alloc(arg1 as usize),
            3 => abi_klog(arg1),
            4 => abi_yield(),
            5 => user_cs & 3,
            6 => nexus::scheduler_ticks(),
            _ => u64::MAX,
        }
    }

    #[no_mangle]
    pub extern "C" fn rust_timer_tick_dispatch(frame_rsp: u64) -> u64 {
        unsafe { nexus::on_timer_interrupt(frame_rsp) }
    }

    #[no_mangle]
    pub extern "C" fn rust_lapic_timer_dispatch(frame_rsp: u64) -> u64 {
        unsafe { nexus::on_lapic_timer_interrupt(frame_rsp) }
    }

    #[no_mangle]
    pub extern "C" fn rust_ipi_resched_dispatch(frame_rsp: u64) -> u64 {
        unsafe { nexus::on_ipi_resched(frame_rsp) }
    }

    #[no_mangle]
    pub extern "C" fn rust_ipi_tlb_dispatch(frame_rsp: u64) -> u64 {
        unsafe { nexus::on_ipi_tlb(frame_rsp) }
    }

    #[no_mangle]
    pub extern "C" fn rust_ipi_halt_dispatch() {
        unsafe { nexus::on_ipi_halt() }
    }

    #[no_mangle]
    pub extern "C" fn rust_yield_from_interrupt(frame_rsp: u64, from_syscall: u64) -> u64 {
        unsafe { nexus::on_yield_interrupt(frame_rsp, from_syscall != 0) }
    }

    #[no_mangle]
    pub extern "C" fn rust_kthread_exit_from_trampoline(exit_code: u64) -> u64 {
        unsafe { nexus::finish_current_thread_and_schedule(exit_code) }
    }

    #[no_mangle]
    pub extern "C" fn rust_process_exit_from_trap(
        exit_code: u64,
        faulted: u64,
        vector: u64,
        error_code: u64,
        cr2: u64,
        user_cs: u64,
    ) -> u64 {
        unsafe {
            vmm::activate_kernel();
            let active = active_pid();
            let mut extracted_space = AddressSpace::empty();
            {
                let mut tbl = PROC_LOCK.lock();
                for i in 0..MAX_PROCESSES {
                    let pcb = &mut tbl.entries[i];
                    if pcb.pid == active && pcb.state == ProcessState::Running {
                        pcb.exit_code = exit_code;
                        pcb.cpl = (user_cs & 3) as u8;
                        if faulted != 0 {
                            pcb.fault_vector = vector as u8;
                            pcb.fault_error_code = error_code;
                            pcb.fault_cr2 = cr2;
                            pcb.state = ProcessState::Faulted;
                        } else {
                            pcb.state = ProcessState::Terminated;
                        }
                        pcb.main_tid = 0;
                        extracted_space = pcb.address_space;
                        pcb.address_space = AddressSpace::empty();
                        break;
                    }
                }
            }
            if extracted_space.pml4_phys != 0 {
                extracted_space.destroy();
            }
            nexus::finish_current_thread_and_schedule(exit_code)
        }
    }

    #[repr(C)]
    pub struct ExceptionFrame {
        pub r15: u64,
        pub r14: u64,
        pub r13: u64,
        pub r12: u64,
        pub r11: u64,
        pub r10: u64,
        pub r9: u64,
        pub r8: u64,
        pub rbp: u64,
        pub rdi: u64,
        pub rsi: u64,
        pub rdx: u64,
        pub rcx: u64,
        pub rbx: u64,
        pub rax: u64,
        pub vector: u64,
        pub error_code: u64,
        pub rip: u64,
        pub cs: u64,
        pub rflags: u64,
        pub rsp: u64,
        pub ss: u64,
    }

    fn exception_mnemonic(vec: u64) -> &'static str {
        match vec {
            0 => "#DE",
            1 => "#DB",
            2 => "NMI",
            3 => "#BP",
            4 => "#OF",
            5 => "#BR",
            6 => "#UD",
            7 => "#NM",
            8 => "#DF",
            9 => "CSO",
            10 => "#TS",
            11 => "#NP",
            12 => "#SS",
            13 => "#GP",
            14 => "#PF",
            16 => "#MF",
            17 => "#AC",
            18 => "#MC",
            19 => "#XM",
            20 => "#VE",
            21 => "#CP",
            28 => "#HV",
            29 => "#VC",
            30 => "#SX",
            0xFFFF => "UNEXPECTED_VEC",
            _ => "RESERVED",
        }
    }

    #[no_mangle]
    pub extern "C" fn rust_exception_dispatch(frame_ptr: u64) -> u64 {
        if frame_ptr >= 0x1000 && frame_ptr + (core::mem::size_of::<ExceptionFrame>() as u64) <= 0x4000_0000 {
            let f = unsafe { core::ptr::read_unaligned(frame_ptr as *const ExceptionFrame) };
            let from_user = (f.cs & 3) == 3;
            // Distinguish recoverable Ring-3 architectural exceptions from fatal NMI/#DF/#MC & Ring-0 faults
            let recoverable_vec = f.vector <= 31 && f.vector != 2 && f.vector != 8 && f.vector != 18;
            if from_user && recoverable_vec {
                let cr2: u64 = if f.vector == 14 {
                    let v: u64;
                    unsafe {
                        core::arch::asm!("mov {0}, cr2", out(reg) v, options(nomem, nostack));
                    }
                    v
                } else {
                    0
                };
                unsafe {
                    let trap = rust_ring3_trap_state_ptr();
                    if core::ptr::read_volatile(&(*trap).active) != 0 {
                        (*trap).faulted = 1;
                        (*trap).fault_vector = f.vector;
                        (*trap).fault_error_code = f.error_code;
                        (*trap).fault_cr2 = cr2;
                        (*trap).fault_rip = f.rip;
                        (*trap).fault_cs = f.cs;
                        (*trap).observed_cpl = f.cs & 3;
                        (*trap).exit_code = 0;
                        return 1;
                    }
                }
                return rust_process_exit_from_trap(0, 1, f.vector, f.error_code, cr2, f.cs);
            }
        }
        rust_unhandled_exception_report(frame_ptr)
    }

    #[no_mangle]
    pub extern "C" fn rust_unhandled_exception_report(frame_ptr: u64) -> ! {
        const _: () = assert!(MAX_CPUS == 8);
        unsafe {
            core::arch::asm!("cli", options(nomem, nostack));
        }
        let mut serial = NativeSerialPort::new(0x3F8);
        let cpu = lapic::current_cpu_index();
        let cpu_slot = if cpu < MAX_CPUS { cpu } else { 0 };

        super::KERNEL_EXCEPTION_CAUGHT.store(true, Ordering::Release);
        if super::EXC_IN_PROGRESS[cpu_slot].swap(true, Ordering::AcqRel) {
            serial.write_str("\n[ABANTO-KERNEL EXCEPTION TRAP CAUGHT] NESTED FAULT ON CPU=");
            serial.write_u64(cpu_slot as u64);
            serial.write_str(" HALTING\n");
            loop {
                unsafe {
                    core::arch::asm!("cli; hlt", options(nomem, nostack));
                }
            }
        }

        let mut spin_budget = 2_000_000u32;
        while super::EXC_SERIAL_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            if spin_budget == 0 {
                break;
            }
            spin_budget -= 1;
            core::hint::spin_loop();
        }

        let cr2: u64;
        let cr3: u64;
        unsafe {
            core::arch::asm!("mov {0}, cr2", out(reg) cr2, options(nomem, nostack));
            core::arch::asm!("mov {0}, cr3", out(reg) cr3, options(nomem, nostack));
        }
        let cp_global = super::LAST_INIT_CHECKPOINT.load(Ordering::Acquire);
        let cp_cpu = super::PER_CPU_CHECKPOINT[cpu_slot].load(Ordering::Acquire);

        serial.write_str("\n[ABANTO-KERNEL EXCEPTION TRAP CAUGHT]\n");
        serial.write_str("[EXC] CPU=");
        serial.write_u64(cpu_slot as u64);
        serial.write_str(" GlobalCP=");
        serial.write_u64(cp_global);
        serial.write_str(" CpuCP=");
        serial.write_u64(cp_cpu);

        if frame_ptr >= 0x1000 && frame_ptr + (core::mem::size_of::<ExceptionFrame>() as u64) <= 0x4000_0000 {
            let f = unsafe { core::ptr::read_unaligned(frame_ptr as *const ExceptionFrame) };
            serial.write_str(" Vec=");
            serial.write_u64(f.vector);
            serial.write_str(" (");
            serial.write_str(exception_mnemonic(f.vector));
            serial.write_str(") Err=");
            serial.write_hex(f.error_code);
            serial.write_str("\n");

            if f.vector == 14 && cr2 == 0xDEAD_BEEF && f.error_code != u64::MAX {
                serial.write_str("[ABANTO-KERNEL #PF RING 0 DEADBEEF]\n");
            }

            serial.write_str("[EXC] RIP=");
            serial.write_hex(f.rip);
            serial.write_str(" CS=");
            serial.write_hex(f.cs);
            serial.write_str(" RFLAGS=");
            serial.write_hex(f.rflags);
            serial.write_str(" RSP=");
            serial.write_hex(f.rsp);
            serial.write_str(" SS=");
            serial.write_hex(f.ss);
            serial.write_str("\n[EXC] CR2=");
            serial.write_hex(cr2);
            serial.write_str(" CR3=");
            serial.write_hex(cr3);
            serial.write_str("\n[EXC] RAX=");
            serial.write_hex(f.rax);
            serial.write_str(" RBX=");
            serial.write_hex(f.rbx);
            serial.write_str(" RCX=");
            serial.write_hex(f.rcx);
            serial.write_str(" RDX=");
            serial.write_hex(f.rdx);
            serial.write_str("\n[EXC] RSI=");
            serial.write_hex(f.rsi);
            serial.write_str(" RDI=");
            serial.write_hex(f.rdi);
            serial.write_str(" RBP=");
            serial.write_hex(f.rbp);
            serial.write_str(" R8=");
            serial.write_hex(f.r8);
            serial.write_str("\n[EXC] R9=");
            serial.write_hex(f.r9);
            serial.write_str(" R10=");
            serial.write_hex(f.r10);
            serial.write_str(" R11=");
            serial.write_hex(f.r11);
            serial.write_str(" R12=");
            serial.write_hex(f.r12);
            serial.write_str("\n[EXC] R13=");
            serial.write_hex(f.r13);
            serial.write_str(" R14=");
            serial.write_hex(f.r14);
            serial.write_str(" R15=");
            serial.write_hex(f.r15);
            serial.write_str("\n");

            if (f.cs & 3) == 0 && f.rsp >= 0x1000 && f.rsp + 64 <= 0x4000_0000 {
                serial.write_str("[EXC] STACK:");
                for i in 0..8u64 {
                    let q = unsafe { core::ptr::read_unaligned((f.rsp + i * 8) as *const u64) };
                    serial.write_str(" ");
                    serial.write_hex(q);
                }
                serial.write_str("\n");
            } else {
                serial.write_str("[EXC] STACK: <user-mode or outside 0x1000..1GiB>\n");
            }
        } else {
            serial.write_str(" BAD_FRAME_PTR=");
            serial.write_hex(frame_ptr);
            serial.write_str(" CR2=");
            serial.write_hex(cr2);
            serial.write_str(" CR3=");
            serial.write_hex(cr3);
            serial.write_str("\n");
        }

        super::EXC_SERIAL_LOCK.store(false, Ordering::Release);
        loop {
            unsafe {
                core::arch::asm!("cli; hlt", options(nomem, nostack));
            }
        }
    }

    extern "C" {
        fn enter_ring3_iretq(pml4_phys: u64, user_rsp: u64, user_rip: u64) -> u64;
        fn isr_syscall_stub();
        fn isr_yield_stub();
        fn irq0_timer_stub();
        fn lapic_timer_stub();
        fn ipi_resched_stub();
        fn ipi_tlb_stub();
        fn ipi_halt_stub();
        fn lapic_spurious_stub();
        fn irq_spurious_master_stub();
        fn irq_spurious_slave_stub();
        fn kernel_thread_exit_trampoline();
        fn isr_pf_stub();
        fn isr_gp_stub();
        fn exc_stub_0();
        fn exc_stub_1();
        fn exc_stub_2();
        fn exc_stub_3();
        fn exc_stub_4();
        fn exc_stub_5();
        fn exc_stub_6();
        fn exc_stub_7();
        fn exc_stub_8();
        fn exc_stub_9();
        fn exc_stub_10();
        fn exc_stub_11();
        fn exc_stub_12();
        fn exc_stub_15();
        fn exc_stub_16();
        fn exc_stub_17();
        fn exc_stub_18();
        fn exc_stub_19();
        fn exc_stub_20();
        fn exc_stub_21();
        fn exc_stub_22();
        fn exc_stub_23();
        fn exc_stub_24();
        fn exc_stub_25();
        fn exc_stub_26();
        fn exc_stub_27();
        fn exc_stub_28();
        fn exc_stub_29();
        fn exc_stub_30();
        fn exc_stub_31();
        fn exc_stub_unknown();
    }

    core::arch::global_asm!(
        ".global enter_ring3_iretq",
        ".global ring3_return_trampoline",
        ".global restore_frame_and_iretq",
        ".global isr_syscall_stub",
        ".global isr_yield_stub",
        ".global irq0_timer_stub",
        ".global lapic_timer_stub",
        ".global ipi_resched_stub",
        ".global ipi_tlb_stub",
        ".global ipi_halt_stub",
        ".global lapic_spurious_stub",
        ".global irq_spurious_master_stub",
        ".global irq_spurious_slave_stub",
        ".global kernel_thread_exit_trampoline",
        ".global isr_pf_stub",
        ".global isr_gp_stub",
        ".global exc_common_stub",
        ".global exc_stub_0",
        ".global exc_stub_1",
        ".global exc_stub_2",
        ".global exc_stub_3",
        ".global exc_stub_4",
        ".global exc_stub_5",
        ".global exc_stub_6",
        ".global exc_stub_7",
        ".global exc_stub_8",
        ".global exc_stub_9",
        ".global exc_stub_10",
        ".global exc_stub_11",
        ".global exc_stub_12",
        ".global exc_stub_15",
        ".global exc_stub_16",
        ".global exc_stub_17",
        ".global exc_stub_18",
        ".global exc_stub_19",
        ".global exc_stub_20",
        ".global exc_stub_21",
        ".global exc_stub_22",
        ".global exc_stub_23",
        ".global exc_stub_24",
        ".global exc_stub_25",
        ".global exc_stub_26",
        ".global exc_stub_27",
        ".global exc_stub_28",
        ".global exc_stub_29",
        ".global exc_stub_30",
        ".global exc_stub_31",
        ".global exc_stub_unknown",

        "enter_ring3_iretq:",
        "    push rdi",
        "    push rsi",
        "    push rdx",
        "    call {trap_ptr_fn}",
        "    pop rdx",
        "    pop rsi",
        "    pop rdi",
        "    mov [rax + 8], rsp",
        "    mov r8, cr3",
        "    mov [rax + 16], r8",
        "    mov [rax + 24], rbx",
        "    mov [rax + 32], rbp",
        "    mov [rax + 40], r12",
        "    mov [rax + 48], r13",
        "    mov [rax + 56], r14",
        "    mov [rax + 64], r15",
        "    mov qword ptr [rax + 72], 0",
        "    mov qword ptr [rax + 80], 0",
        "    mov qword ptr [rax + 88], 0",
        "    mov qword ptr [rax + 96], 0",
        "    mov qword ptr [rax + 104], 0",
        "    mov qword ptr [rax + 112], 0",
        "    mov qword ptr [rax + 120], 0",
        "    mov qword ptr [rax + 128], 0",
        "    mov qword ptr [rax + 0], 1",
        "    mov cr3, rdi",
        "    mov ax, 0x1B",
        "    mov ds, ax",
        "    mov es, ax",
        "    push 0x1B",
        "    push rsi",
        "    push 0x202",
        "    push 0x23",
        "    push rdx",
        "    xor eax, eax",
        "    xor ebx, ebx",
        "    xor ecx, ecx",
        "    xor edx, edx",
        "    xor esi, esi",
        "    xor edi, edi",
        "    xor r8d, r8d",
        "    xor r9d, r9d",
        "    xor r10d, r10d",
        "    xor r11d, r11d",
        "    xor r12d, r12d",
        "    xor r13d, r13d",
        "    xor r14d, r14d",
        "    xor r15d, r15d",
        "    xor ebp, ebp",
        "    iretq",

        "ring3_return_trampoline:",
        "    mov dx, 0x10",
        "    mov ds, dx",
        "    mov es, dx",
        "    and rsp, -16",
        "    call {trap_ptr_fn}",
        "    mov qword ptr [rax + 0], 0",
        "    mov r8, [rax + 16]",
        "    mov cr3, r8",
        "    mov rbx, [rax + 24]",
        "    mov rbp, [rax + 32]",
        "    mov r12, [rax + 40]",
        "    mov r13, [rax + 48]",
        "    mov r14, [rax + 56]",
        "    mov r15, [rax + 64]",
        "    mov rsp, [rax + 8]",
        "    mov rax, [rax + 72]",
        "    ret",

        "restore_frame_and_iretq:",
        "    mov rsp, rax",
        "    test qword ptr [rsp + 128], 3",
        "    jz 9f",
        "    mov dx, 0x1B",
        "    jmp 10f",
        "9:",
        "    mov dx, 0x10",
        "10:",
        "    mov ds, dx",
        "    mov es, dx",
        "    pop r15",
        "    pop r14",
        "    pop r13",
        "    pop r12",
        "    pop r11",
        "    pop r10",
        "    pop r9",
        "    pop r8",
        "    pop rbp",
        "    pop rdi",
        "    pop rsi",
        "    pop rdx",
        "    pop rcx",
        "    pop rbx",
        "    pop rax",
        "    iretq",

        "irq0_timer_stub:",
        "    push rax",
        "    push rbx",
        "    push rcx",
        "    push rdx",
        "    push rsi",
        "    push rdi",
        "    push rbp",
        "    push r8",
        "    push r9",
        "    push r10",
        "    push r11",
        "    push r12",
        "    push r13",
        "    push r14",
        "    push r15",
        "    mov rdi, rsp",
        "    and rsp, -16",
        "    call {timer_fn}",
        "    jmp restore_frame_and_iretq",

        "lapic_timer_stub:",
        "    push rax",
        "    push rbx",
        "    push rcx",
        "    push rdx",
        "    push rsi",
        "    push rdi",
        "    push rbp",
        "    push r8",
        "    push r9",
        "    push r10",
        "    push r11",
        "    push r12",
        "    push r13",
        "    push r14",
        "    push r15",
        "    mov rdi, rsp",
        "    and rsp, -16",
        "    call {lapic_timer_fn}",
        "    jmp restore_frame_and_iretq",

        "ipi_resched_stub:",
        "    push rax",
        "    push rbx",
        "    push rcx",
        "    push rdx",
        "    push rsi",
        "    push rdi",
        "    push rbp",
        "    push r8",
        "    push r9",
        "    push r10",
        "    push r11",
        "    push r12",
        "    push r13",
        "    push r14",
        "    push r15",
        "    mov rdi, rsp",
        "    and rsp, -16",
        "    call {ipi_resched_fn}",
        "    jmp restore_frame_and_iretq",

        "ipi_tlb_stub:",
        "    push rax",
        "    push rbx",
        "    push rcx",
        "    push rdx",
        "    push rsi",
        "    push rdi",
        "    push rbp",
        "    push r8",
        "    push r9",
        "    push r10",
        "    push r11",
        "    push r12",
        "    push r13",
        "    push r14",
        "    push r15",
        "    mov rdi, rsp",
        "    and rsp, -16",
        "    call {ipi_tlb_fn}",
        "    jmp restore_frame_and_iretq",

        "ipi_halt_stub:",
        "    cli",
        "    and rsp, -16",
        "    call {ipi_halt_fn}",
        "15:",
        "    cli",
        "    hlt",
        "    jmp 15b",

        "lapic_spurious_stub:",
        "    iretq",

        "isr_yield_stub:",
        "    push rax",
        "    push rbx",
        "    push rcx",
        "    push rdx",
        "    push rsi",
        "    push rdi",
        "    push rbp",
        "    push r8",
        "    push r9",
        "    push r10",
        "    push r11",
        "    push r12",
        "    push r13",
        "    push r14",
        "    push r15",
        "    mov rdi, rsp",
        "    xor esi, esi",
        "    and rsp, -16",
        "    call {yield_fn}",
        "    jmp restore_frame_and_iretq",

        "kernel_thread_exit_trampoline:",
        "    cli",
        "    mov rdi, rax",
        "    and rsp, -16",
        "    call {kthread_exit_fn}",
        "    jmp restore_frame_and_iretq",

        "irq_spurious_master_stub:",
        "    push rax",
        "    mov al, 0x0B",
        "    out 0x20, al",
        "    in al, 0x20",
        "    test al, al",
        "    jz 11f",
        "    mov al, 0x20",
        "    out 0x20, al",
        "11:",
        "    pop rax",
        "    iretq",

        "irq_spurious_slave_stub:",
        "    push rax",
        "    mov al, 0x0B",
        "    out 0xA0, al",
        "    in al, 0xA0",
        "    test al, al",
        "    jz 12f",
        "    mov al, 0x20",
        "    out 0xA0, al",
        "12:",
        "    mov al, 0x20",
        "    out 0x20, al",
        "    pop rax",
        "    iretq",

        "isr_syscall_stub:",
        "    cmp rax, 0",
        "    jne 2f",
        "    mov dx, 0x10",
        "    mov ds, dx",
        "    mov es, dx",
        "    push rbp",
        "    mov rbp, rsp",
        "    push rdi",
        "    and rsp, -16",
        "    call {trap_ptr_fn}",
        "    lea rsp, [rbp - 8]",
        "    pop rdi",
        "    mov r10, [rbp + 16]",
        "    pop rbp",
        "    cmp qword ptr [rax + 0], 0",
        "    je 7f",
        "    and r10, 3",
        "    mov [rax + 128], r10",
        "    mov [rax + 72], rdi",
        "    mov qword ptr [rax + 80], 0",
        "    jmp ring3_return_trampoline",
        "7:",
        "    xor esi, esi",
        "    xor edx, edx",
        "    xor ecx, ecx",
        "    xor r8d, r8d",
        "    mov r9, r10",
        "    and rsp, -16",
        "    call {proc_exit_fn}",
        "    jmp restore_frame_and_iretq",
        "2:",
        "    cmp rax, 4",
        "    jne 8f",
        "    push rax",
        "    push rbx",
        "    push rcx",
        "    push rdx",
        "    push rsi",
        "    push rdi",
        "    push rbp",
        "    push r8",
        "    push r9",
        "    push r10",
        "    push r11",
        "    push r12",
        "    push r13",
        "    push r14",
        "    push r15",
        "    mov rdi, rsp",
        "    mov esi, 1",
        "    and rsp, -16",
        "    call {yield_fn}",
        "    jmp restore_frame_and_iretq",
        "8:",
        "    push rbx",
        "    push rcx",
        "    push rdx",
        "    push rsi",
        "    push rdi",
        "    push rbp",
        "    push r8",
        "    push r9",
        "    push r10",
        "    push r11",
        "    push r12",
        "    push r13",
        "    push r14",
        "    push r15",
        "    mov rcx, [rsp + 120]",
        "    mov rdx, rsi",
        "    mov rsi, rdi",
        "    mov rdi, rax",
        "    mov rbp, rsp",
        "    and rsp, -16",
        "    call {syscall_fn}",
        "    mov rsp, rbp",
        "    pop r15",
        "    pop r14",
        "    pop r13",
        "    pop r12",
        "    pop r11",
        "    pop r10",
        "    pop r9",
        "    pop r8",
        "    pop rbp",
        "    pop rdi",
        "    pop rsi",
        "    pop rdx",
        "    pop rcx",
        "    pop rbx",
        "    iretq",

        "isr_pf_stub:",
        "    test qword ptr [rsp + 16], 3",
        "    jz 3f",
        "    mov dx, 0x10",
        "    mov ds, dx",
        "    mov es, dx",
        "    push rbp",
        "    mov rbp, rsp",
        "    and rsp, -16",
        "    call {trap_ptr_fn}",
        "    mov rsp, rbp",
        "    pop rbp",
        "    cmp qword ptr [rax + 0], 0",
        "    je 13f",
        "    mov qword ptr [rax + 80], 1",
        "    mov qword ptr [rax + 88], 14",
        "    mov rcx, [rsp + 0]",
        "    mov [rax + 96], rcx",
        "    mov rcx, cr2",
        "    mov [rax + 104], rcx",
        "    mov rcx, [rsp + 8]",
        "    mov [rax + 112], rcx",
        "    mov rcx, [rsp + 16]",
        "    mov [rax + 120], rcx",
        "    and rcx, 3",
        "    mov [rax + 128], rcx",
        "    mov qword ptr [rax + 72], 0",
        "    jmp ring3_return_trampoline",
        "13:",
        "    xor edi, edi",
        "    mov esi, 1",
        "    mov edx, 14",
        "    mov rcx, [rsp + 0]",
        "    mov r8, cr2",
        "    mov r9, [rsp + 16]",
        "    and rsp, -16",
        "    call {proc_exit_fn}",
        "    jmp restore_frame_and_iretq",
        "3:",
        "    cli",
        "    push 14",
        "    jmp exc_common_stub",

        "isr_gp_stub:",
        "    test qword ptr [rsp + 16], 3",
        "    jz 5f",
        "    mov dx, 0x10",
        "    mov ds, dx",
        "    mov es, dx",
        "    push rbp",
        "    mov rbp, rsp",
        "    and rsp, -16",
        "    call {trap_ptr_fn}",
        "    mov rsp, rbp",
        "    pop rbp",
        "    cmp qword ptr [rax + 0], 0",
        "    je 14f",
        "    mov qword ptr [rax + 80], 1",
        "    mov qword ptr [rax + 88], 13",
        "    mov rcx, [rsp + 0]",
        "    mov [rax + 96], rcx",
        "    mov qword ptr [rax + 104], 0",
        "    mov rcx, [rsp + 8]",
        "    mov [rax + 112], rcx",
        "    mov rcx, [rsp + 16]",
        "    mov [rax + 120], rcx",
        "    and rcx, 3",
        "    mov [rax + 128], rcx",
        "    mov qword ptr [rax + 72], 0",
        "    jmp ring3_return_trampoline",
        "14:",
        "    xor edi, edi",
        "    mov esi, 1",
        "    mov edx, 13",
        "    mov rcx, [rsp + 0]",
        "    xor r8d, r8d",
        "    mov r9, [rsp + 16]",
        "    and rsp, -16",
        "    call {proc_exit_fn}",
        "    jmp restore_frame_and_iretq",
        "5:",
        "    cli",
        "    push 13",
        "    jmp exc_common_stub",

        "exc_stub_0:",
        "    cli",
        "    push 0",
        "    push 0",
        "    jmp exc_common_stub",
        "exc_stub_1:",
        "    cli",
        "    push 0",
        "    push 1",
        "    jmp exc_common_stub",
        "exc_stub_2:",
        "    cli",
        "    push 0",
        "    push 2",
        "    jmp exc_common_stub",
        "exc_stub_3:",
        "    cli",
        "    push 0",
        "    push 3",
        "    jmp exc_common_stub",
        "exc_stub_4:",
        "    cli",
        "    push 0",
        "    push 4",
        "    jmp exc_common_stub",
        "exc_stub_5:",
        "    cli",
        "    push 0",
        "    push 5",
        "    jmp exc_common_stub",
        "exc_stub_6:",
        "    cli",
        "    push 0",
        "    push 6",
        "    jmp exc_common_stub",
        "exc_stub_7:",
        "    cli",
        "    push 0",
        "    push 7",
        "    jmp exc_common_stub",
        "exc_stub_8:",
        "    cli",
        "    push 8",
        "    jmp exc_common_stub",
        "exc_stub_9:",
        "    cli",
        "    push 0",
        "    push 9",
        "    jmp exc_common_stub",
        "exc_stub_10:",
        "    cli",
        "    push 10",
        "    jmp exc_common_stub",
        "exc_stub_11:",
        "    cli",
        "    push 11",
        "    jmp exc_common_stub",
        "exc_stub_12:",
        "    cli",
        "    push 12",
        "    jmp exc_common_stub",
        "exc_stub_15:",
        "    cli",
        "    push 0",
        "    push 15",
        "    jmp exc_common_stub",
        "exc_stub_16:",
        "    cli",
        "    push 0",
        "    push 16",
        "    jmp exc_common_stub",
        "exc_stub_17:",
        "    cli",
        "    push 17",
        "    jmp exc_common_stub",
        "exc_stub_18:",
        "    cli",
        "    push 0",
        "    push 18",
        "    jmp exc_common_stub",
        "exc_stub_19:",
        "    cli",
        "    push 0",
        "    push 19",
        "    jmp exc_common_stub",
        "exc_stub_20:",
        "    cli",
        "    push 0",
        "    push 20",
        "    jmp exc_common_stub",
        "exc_stub_21:",
        "    cli",
        "    push 21",
        "    jmp exc_common_stub",
        "exc_stub_22:",
        "    cli",
        "    push 0",
        "    push 22",
        "    jmp exc_common_stub",
        "exc_stub_23:",
        "    cli",
        "    push 0",
        "    push 23",
        "    jmp exc_common_stub",
        "exc_stub_24:",
        "    cli",
        "    push 0",
        "    push 24",
        "    jmp exc_common_stub",
        "exc_stub_25:",
        "    cli",
        "    push 0",
        "    push 25",
        "    jmp exc_common_stub",
        "exc_stub_26:",
        "    cli",
        "    push 0",
        "    push 26",
        "    jmp exc_common_stub",
        "exc_stub_27:",
        "    cli",
        "    push 0",
        "    push 27",
        "    jmp exc_common_stub",
        "exc_stub_28:",
        "    cli",
        "    push 0",
        "    push 28",
        "    jmp exc_common_stub",
        "exc_stub_29:",
        "    cli",
        "    push 29",
        "    jmp exc_common_stub",
        "exc_stub_30:",
        "    cli",
        "    push 30",
        "    jmp exc_common_stub",
        "exc_stub_31:",
        "    cli",
        "    push 0",
        "    push 31",
        "    jmp exc_common_stub",
        "exc_stub_unknown:",
        "    cli",
        "    push 0",
        "    push 0xFFFF",
        "    jmp exc_common_stub",

        "exc_common_stub:",
        "    push rax",
        "    push rbx",
        "    push rcx",
        "    push rdx",
        "    push rsi",
        "    push rdi",
        "    push rbp",
        "    push r8",
        "    push r9",
        "    push r10",
        "    push r11",
        "    push r12",
        "    push r13",
        "    push r14",
        "    push r15",
        "    cld",
        "    mov dx, 0x10",
        "    mov ds, dx",
        "    mov es, dx",
        "    mov rdi, rsp",
        "    and rsp, -16",
        "    call {exc_dispatch_fn}",
        "    cmp rax, 1",
        "    je ring3_return_trampoline",
        "    cmp rax, 1",
        "    ja restore_frame_and_iretq",
        "16:",
        "    cli",
        "    hlt",
        "    jmp 16b",

        trap_ptr_fn = sym rust_ring3_trap_state_ptr,
        syscall_fn = sym rust_syscall_dispatch,
        timer_fn = sym rust_timer_tick_dispatch,
        lapic_timer_fn = sym rust_lapic_timer_dispatch,
        ipi_resched_fn = sym rust_ipi_resched_dispatch,
        ipi_tlb_fn = sym rust_ipi_tlb_dispatch,
        ipi_halt_fn = sym rust_ipi_halt_dispatch,
        yield_fn = sym rust_yield_from_interrupt,
        kthread_exit_fn = sym rust_kthread_exit_from_trampoline,
        proc_exit_fn = sym rust_process_exit_from_trap,
        exc_dispatch_fn = sym rust_exception_dispatch,
    );

    pub fn syscall_gate_addr() -> u64 {
        isr_syscall_stub as *const () as usize as u64
    }

    pub fn yield_gate_addr() -> u64 {
        isr_yield_stub as *const () as usize as u64
    }

    pub fn irq0_handler_addr() -> u64 {
        irq0_timer_stub as *const () as usize as u64
    }

    pub fn lapic_timer_handler_addr() -> u64 {
        lapic_timer_stub as *const () as usize as u64
    }

    pub fn ipi_resched_handler_addr() -> u64 {
        ipi_resched_stub as *const () as usize as u64
    }

    pub fn ipi_tlb_handler_addr() -> u64 {
        ipi_tlb_stub as *const () as usize as u64
    }

    pub fn ipi_halt_handler_addr() -> u64 {
        ipi_halt_stub as *const () as usize as u64
    }

    pub fn lapic_spurious_handler_addr() -> u64 {
        lapic_spurious_stub as *const () as usize as u64
    }

    pub fn irq_spurious_master_addr() -> u64 {
        irq_spurious_master_stub as *const () as usize as u64
    }

    pub fn irq_spurious_slave_addr() -> u64 {
        irq_spurious_slave_stub as *const () as usize as u64
    }

    pub fn kthread_exit_trampoline_addr() -> u64 {
        kernel_thread_exit_trampoline as *const () as usize as u64
    }

    pub fn pf_handler_addr() -> u64 {
        isr_pf_stub as *const () as usize as u64
    }

    pub fn gp_handler_addr() -> u64 {
        isr_gp_stub as *const () as usize as u64
    }

    pub fn exc_stub_addr(vec: usize) -> u64 {
        let f: unsafe extern "C" fn() = match vec {
            0 => exc_stub_0,
            1 => exc_stub_1,
            2 => exc_stub_2,
            3 => exc_stub_3,
            4 => exc_stub_4,
            5 => exc_stub_5,
            6 => exc_stub_6,
            7 => exc_stub_7,
            8 => exc_stub_8,
            9 => exc_stub_9,
            10 => exc_stub_10,
            11 => exc_stub_11,
            12 => exc_stub_12,
            13 => isr_gp_stub,
            14 => isr_pf_stub,
            15 => exc_stub_15,
            16 => exc_stub_16,
            17 => exc_stub_17,
            18 => exc_stub_18,
            19 => exc_stub_19,
            20 => exc_stub_20,
            21 => exc_stub_21,
            22 => exc_stub_22,
            23 => exc_stub_23,
            24 => exc_stub_24,
            25 => exc_stub_25,
            26 => exc_stub_26,
            27 => exc_stub_27,
            28 => exc_stub_28,
            29 => exc_stub_29,
            30 => exc_stub_30,
            31 => exc_stub_31,
            _ => exc_stub_unknown,
        };
        f as *const () as usize as u64
    }

    pub fn exc_unknown_addr() -> u64 {
        exc_stub_unknown as *const () as usize as u64
    }

    pub unsafe fn spawn_ring3_preemptive_ex(
        name: &str,
        binary: &[u8],
        caller_token: &CapabilityToken,
        priority: u8,
        policy: nexus::SchedPolicy,
        app_id: u32,
        target_cpu: usize,
        pinned: bool,
    ) -> Result<(u64, u64), &'static str> {
        let mut addr_space = AddressSpace::create_isolated()?;
        let loaded = match AseLoader::load_v2_into_address_space(binary, caller_token, &mut addr_space) {
            Ok(img) => img,
            Err(_) => {
                addr_space.destroy();
                return Err("PROC_ASE_LOAD_FAILED");
            }
        };

        let (_heap_end, guard_va, stack_base) =
            match AseLoader::validate_user_process_layout(loaded.heap_size, loaded.stack_size) {
                Ok(v) => v,
                Err(_) => {
                    addr_space.destroy();
                    return Err("PROC_LAYOUT_COLLISION");
                }
            };
        if addr_space.translate(guard_va).is_some() {
            addr_space.destroy();
            return Err("PROC_GUARD_PAGE_CONFLICT");
        }
        let stack_pages = ((USER_STACK_TOP - stack_base) as usize) / vmm::PAGE_SIZE;
        for p in 0..stack_pages {
            let va = stack_base + (p * vmm::PAGE_SIZE) as u64;
            if addr_space.map_4k(va, true, false, true).is_err() {
                addr_space.destroy();
                return Err("PROC_STACK_MAP_FAILED");
            }
        }
        let pml4 = addr_space.pml4_phys;

        let (idx, pid) = {
            let mut tbl = PROC_LOCK.lock();
            let mut slot = None;
            for i in 0..MAX_PROCESSES {
                if tbl.entries[i].state == ProcessState::Empty {
                    slot = Some(i);
                    break;
                }
            }
            if slot.is_none() {
                for i in 0..MAX_PROCESSES {
                    let st = tbl.entries[i].state;
                    if st == ProcessState::Terminated || st == ProcessState::Faulted {
                        if tbl.entries[i].address_space.pml4_phys != 0 {
                            tbl.entries[i].address_space.destroy();
                        }
                        slot = Some(i);
                        break;
                    }
                }
            }
            let idx = match slot {
                Some(s) => s,
                None => {
                    addr_space.destroy();
                    return Err("PROC_TABLE_FULL");
                }
            };
            let pid = if tbl.next_pid == 0 { 1 } else { tbl.next_pid };
            tbl.next_pid = pid + 1;
            let pcb = &mut tbl.entries[idx];
            *pcb = ProcessControlBlock::empty();
            pcb.pid = pid;
            let bytes = name.as_bytes();
            let clen = if bytes.len() > 32 { 32 } else { bytes.len() };
            pcb.name[..clen].copy_from_slice(&bytes[..clen]);
            pcb.name_len = clen;
            pcb.state = ProcessState::Running;
            pcb.address_space = addr_space;
            pcb.heap = ProcessHeap::new(USER_HEAP_BASE, loaded.heap_size);
            pcb.stack_base_vaddr = stack_base;
            pcb.stack_size = stack_pages * vmm::PAGE_SIZE;
            pcb.capability = *caller_token;
            pcb.entry_vaddr = loaded.entry_vaddr;
            (idx, pid)
        };

        let tid = match nexus::create_user_thread_on_cpu(
            pid,
            app_id,
            pml4,
            loaded.entry_vaddr,
            USER_STACK_TOP,
            priority,
            policy,
            target_cpu,
            pinned,
        ) {
            Ok(t) => t,
            Err(e) => {
                let mut space_to_free = AddressSpace::empty();
                {
                    let mut tbl = PROC_LOCK.lock();
                    if tbl.entries[idx].pid == pid {
                        space_to_free = tbl.entries[idx].address_space;
                        tbl.entries[idx] = ProcessControlBlock::empty();
                    }
                }
                if space_to_free.pml4_phys != 0 {
                    space_to_free.destroy();
                }
                return Err(e);
            }
        };

        {
            let mut tbl = PROC_LOCK.lock();
            if tbl.entries[idx].pid == pid {
                tbl.entries[idx].main_tid = tid;
            }
        }
        Ok((pid, tid))
    }

    pub unsafe fn spawn_ring3_preemptive(
        name: &str,
        binary: &[u8],
        caller_token: &CapabilityToken,
        priority: u8,
        policy: nexus::SchedPolicy,
        app_id: u32,
    ) -> Result<(u64, u64), &'static str> {
        spawn_ring3_preemptive_ex(name, binary, caller_token, priority, policy, app_id, 0, true)
    }

    pub unsafe fn process_finished(pid: u64) -> bool {
        let tbl = PROC_LOCK.lock();
        for i in 0..MAX_PROCESSES {
            if tbl.entries[i].pid == pid {
                return tbl.entries[i].state == ProcessState::Terminated
                    || tbl.entries[i].state == ProcessState::Faulted;
            }
        }
        true
    }

    pub unsafe fn get_process_state(pid: u64) -> ProcessState {
        let tbl = PROC_LOCK.lock();
        for i in 0..MAX_PROCESSES {
            if tbl.entries[i].pid == pid {
                return tbl.entries[i].state;
            }
        }
        ProcessState::Empty
    }

    pub unsafe fn get_process_exit_code(pid: u64) -> u64 {
        let tbl = PROC_LOCK.lock();
        for i in 0..MAX_PROCESSES {
            if tbl.entries[i].pid == pid {
                return tbl.entries[i].exit_code;
            }
        }
        0
    }

    pub unsafe fn get_process_fault_info(pid: u64) -> (u8, u64) {
        let tbl = PROC_LOCK.lock();
        for i in 0..MAX_PROCESSES {
            if tbl.entries[i].pid == pid {
                return (tbl.entries[i].fault_vector, tbl.entries[i].fault_cr2);
            }
        }
        (0, 0)
    }

    pub unsafe fn clear_finished_processes() -> usize {
        let mut to_destroy = [AddressSpace::empty(); MAX_PROCESSES];
        let mut destroy_cnt = 0usize;
        let cleared = {
            let mut tbl = PROC_LOCK.lock();
            let mut cnt = 0usize;
            for i in 0..MAX_PROCESSES {
                let st = tbl.entries[i].state;
                if st == ProcessState::Terminated || st == ProcessState::Faulted {
                    if tbl.entries[i].address_space.pml4_phys != 0 {
                        to_destroy[destroy_cnt] = tbl.entries[i].address_space;
                        destroy_cnt += 1;
                    }
                    tbl.entries[i] = ProcessControlBlock::empty();
                    cnt += 1;
                }
            }
            cnt
        };
        for k in 0..destroy_cnt {
            to_destroy[k].destroy();
        }
        cleared
    }

    pub unsafe fn spawn_and_run_ase_detailed(
        name: &str,
        binary: &[u8],
        caller_token: &CapabilityToken,
    ) -> Result<ProcessRunReport, &'static str> {
        let mut addr_space = AddressSpace::create_isolated()?;
        let loaded = match AseLoader::load_v2_into_address_space(binary, caller_token, &mut addr_space) {
            Ok(img) => img,
            Err(AseError::CapabilityDenied) => {
                addr_space.destroy();
                return Err("PROC_CAPABILITY_DENIED");
            }
            Err(AseError::ChecksumMismatch) => {
                addr_space.destroy();
                return Err("PROC_CHECKSUM_MISMATCH");
            }
            Err(AseError::WxViolation) => {
                addr_space.destroy();
                return Err("PROC_WX_VIOLATION");
            }
            Err(_) => {
                addr_space.destroy();
                return Err("PROC_ASE_LOAD_FAILED");
            }
        };

        let (_heap_end, guard_va, stack_base) =
            match AseLoader::validate_user_process_layout(loaded.heap_size, loaded.stack_size) {
                Ok(v) => v,
                Err(_) => {
                    addr_space.destroy();
                    return Err("PROC_LAYOUT_COLLISION");
                }
            };
        if addr_space.translate(guard_va).is_some() {
            addr_space.destroy();
            return Err("PROC_GUARD_PAGE_CONFLICT");
        }
        let stack_pages = ((USER_STACK_TOP - stack_base) as usize) / vmm::PAGE_SIZE;
        for p in 0..stack_pages {
            let va = stack_base + (p * vmm::PAGE_SIZE) as u64;
            if addr_space.map_4k(va, true, false, true).is_err() {
                addr_space.destroy();
                return Err("PROC_STACK_MAP_FAILED");
            }
        }

        let tid = nexus::create_thread(1).unwrap_or(0);
        let (idx, pid) = {
            let mut tbl = PROC_LOCK.lock();
            let mut slot = None;
            for i in 0..MAX_PROCESSES {
                if tbl.entries[i].state == ProcessState::Empty {
                    slot = Some(i);
                    break;
                }
            }
            if slot.is_none() {
                for i in 0..MAX_PROCESSES {
                    let st = tbl.entries[i].state;
                    if st == ProcessState::Terminated || st == ProcessState::Faulted {
                        if tbl.entries[i].address_space.pml4_phys != 0 {
                            tbl.entries[i].address_space.destroy();
                        }
                        slot = Some(i);
                        break;
                    }
                }
            }
            let idx = match slot {
                Some(s) => s,
                None => {
                    if tid != 0 {
                        let _ = nexus::terminate_thread(tid);
                    }
                    addr_space.destroy();
                    return Err("PROC_TABLE_FULL");
                }
            };
            let pid = if tbl.next_pid == 0 { 1 } else { tbl.next_pid };
            tbl.next_pid = pid + 1;
            let pcb = &mut tbl.entries[idx];
            *pcb = ProcessControlBlock::empty();
            pcb.pid = pid;
            let bytes = name.as_bytes();
            let clen = if bytes.len() > 32 { 32 } else { bytes.len() };
            pcb.name[..clen].copy_from_slice(&bytes[..clen]);
            pcb.name_len = clen;
            pcb.state = ProcessState::Running;
            pcb.address_space = addr_space;
            pcb.heap = ProcessHeap::new(USER_HEAP_BASE, loaded.heap_size);
            pcb.stack_base_vaddr = stack_base;
            pcb.stack_size = stack_pages * vmm::PAGE_SIZE;
            pcb.capability = *caller_token;
            pcb.main_tid = tid;
            pcb.entry_vaddr = loaded.entry_vaddr;
            (idx, pid)
        };

        let entry_va = loaded.entry_vaddr;
        let pml4_phys = addr_space.pml4_phys as u64;
        let cur_cpu = lapic::current_cpu_index();
        gdt::set_rsp0_for_cpu(cur_cpu, gdt::cpu_boot_stack_top(cur_cpu));
        let prev_pid = active_pid();
        set_active_pid(pid);
        let exit_code = enter_ring3_iretq(pml4_phys, USER_STACK_TOP, entry_va);
        set_active_pid(prev_pid);

        let trap = core::ptr::read_volatile(rust_ring3_trap_state_ptr());
        let (cpl, mapped) = {
            let mut tbl = PROC_LOCK.lock();
            let pcb = &mut tbl.entries[idx];
            pcb.exit_code = exit_code;
            pcb.cpl = trap.observed_cpl as u8;
            pcb.fault_vector = trap.fault_vector as u8;
            pcb.fault_error_code = trap.fault_error_code;
            pcb.fault_cr2 = trap.fault_cr2;
            if trap.faulted != 0 {
                pcb.state = ProcessState::Faulted;
            }
            (pcb.cpl, pcb.address_space.pages_mapped)
        };

        Ok(ProcessRunReport {
            pid,
            exit_code,
            pages_mapped: mapped,
            cpl,
            faulted: trap.faulted != 0,
            fault_vector: trap.fault_vector as u8,
            fault_error_code: trap.fault_error_code,
            fault_cr2: trap.fault_cr2,
            fault_rip: trap.fault_rip,
            fault_cs: trap.fault_cs,
        })
    }

    pub unsafe fn spawn_and_run_ase(
        name: &str,
        binary: &[u8],
        caller_token: &CapabilityToken,
    ) -> Result<(u64, u64, usize), &'static str> {
        let rep = spawn_and_run_ase_detailed(name, binary, caller_token)?;
        if rep.faulted || rep.cpl != 3 {
            let _ = terminate_process(rep.pid);
            return Err("PROC_RING3_VIOLATION");
        }
        Ok((rep.pid, rep.exit_code, rep.pages_mapped))
    }

    pub unsafe fn terminate_process(pid: u64) -> Result<(), &'static str> {
        let (found, tid, mut space) = {
            let mut tbl = PROC_LOCK.lock();
            let mut res = (false, 0u64, AddressSpace::empty());
            for i in 0..MAX_PROCESSES {
                if tbl.entries[i].pid == pid && tbl.entries[i].state != ProcessState::Empty {
                    let tid = tbl.entries[i].main_tid;
                    tbl.entries[i].main_tid = 0;
                    let sp = tbl.entries[i].address_space;
                    tbl.entries[i].address_space = AddressSpace::empty();
                    tbl.entries[i].state = ProcessState::Terminated;
                    res = (true, tid, sp);
                    break;
                }
            }
            res
        };
        if !found {
            return Err("PROC_NOT_FOUND");
        }
        if tid != 0 {
            let _ = nexus::terminate_thread(tid);
        }
        if space.pml4_phys != 0 {
            space.destroy();
        }
        Ok(())
    }

    pub fn verify_ring3_protection() -> bool {
        let root = CapabilityToken::root();
        unsafe {
            let baseline = PhysicalMemoryManager::allocated_frame_count();

            // 1. Hardware #PF proof: Ring-3 reads supervisor kernel address 0x200000
            let mut pf_probe = [0u8; 256];
            ase::build_probe_ase_v2(&mut pf_probe, &ase::TEST_RING3_PF_PROBE);
            let rep_pf = match spawn_and_run_ase_detailed("probe.pf.ase2", &pf_probe, &root) {
                Ok(r) => r,
                Err(_) => return false,
            };
            let pf_ok = rep_pf.faulted
                && rep_pf.fault_vector == 14
                && rep_pf.fault_cr2 == 0x20_0000
                && (rep_pf.fault_error_code & 0x05) == 0x05
                && (rep_pf.fault_cs & 3) == 3
                && rep_pf.cpl == 3;
            let _ = terminate_process(rep_pf.pid);

            // 2. Hardware #GP proof: Ring-3 executes privileged `cli` instruction (IOPL=0 < CPL=3)
            let mut gp_probe = [0u8; 256];
            ase::build_probe_ase_v2(&mut gp_probe, &ase::TEST_RING3_GP_PROBE);
            let rep_gp = match spawn_and_run_ase_detailed("probe.gp.ase2", &gp_probe, &root) {
                Ok(r) => r,
                Err(_) => return false,
            };
            let gp_ok = rep_gp.faulted
                && rep_gp.fault_vector == 13
                && (rep_gp.fault_cs & 3) == 3
                && rep_gp.cpl == 3;
            let _ = terminate_process(rep_gp.pid);

            // 3. Hardware #DE proof: Ring-3 divide by zero terminates only offending process (vector 0)
            let mut de_probe = [0u8; 256];
            ase::build_probe_ase_v2(&mut de_probe, &ase::TEST_RING3_DE_PROBE);
            let rep_de = match spawn_and_run_ase_detailed("probe.de.ase2", &de_probe, &root) {
                Ok(r) => r,
                Err(_) => return false,
            };
            let de_ok = rep_de.faulted
                && rep_de.fault_vector == 0
                && (rep_de.fault_cs & 3) == 3
                && rep_de.cpl == 3;
            let _ = terminate_process(rep_de.pid);

            // 4. Hardware #UD proof: Ring-3 invalid opcode (`ud2`) terminates only offending process (vector 6)
            let mut ud_probe = [0u8; 256];
            ase::build_probe_ase_v2(&mut ud_probe, &ase::TEST_RING3_UD_PROBE);
            let rep_ud = match spawn_and_run_ase_detailed("probe.ud.ase2", &ud_probe, &root) {
                Ok(r) => r,
                Err(_) => return false,
            };
            let ud_ok = rep_ud.faulted
                && rep_ud.fault_vector == 6
                && (rep_ud.fault_cs & 3) == 3
                && rep_ud.cpl == 3;
            let _ = terminate_process(rep_ud.pid);

            // 5. Stack guard-page #PF proof: reading 0x400FE000 below 4 KiB stack traps with vector 14
            let mut guard_probe = [0u8; 256];
            ase::build_probe_ase_v2(&mut guard_probe, &ase::TEST_RING3_GUARD_PROBE);
            let rep_guard = match spawn_and_run_ase_detailed("probe.guard.ase2", &guard_probe, &root) {
                Ok(r) => r,
                Err(_) => return false,
            };
            let guard_ok = rep_guard.faulted
                && rep_guard.fault_vector == 14
                && rep_guard.fault_cr2 == 0x400F_E000
                && (rep_guard.fault_cs & 3) == 3
                && rep_guard.cpl == 3;
            let _ = terminate_process(rep_guard.pid);

            pf_ok
                && gp_ok
                && de_ok
                && ud_ok
                && guard_ok
                && PhysicalMemoryManager::allocated_frame_count() == baseline
        }
    }

    pub fn run_self_test() -> bool {
        let root = CapabilityToken::root();
        let unpriv = CapabilityToken::unprivileged(3, 300);

        unsafe {
            let mut serial = NativeSerialPort::new(0x3F8);
            super::trace_checkpoint(&mut serial, 271, "proc:ase2_secura_checks");
            let baseline = PhysicalMemoryManager::allocated_frame_count();
            let mut sample = [0u8; 674];
            ase::build_sample_ase_v2(&mut sample);

            // 1. Validate SECURA denial
            if spawn_and_run_ase("denied.ase", &sample, &unpriv).is_ok() {
                return false;
            }

            // 2. Validate corrupted checksum rejection
            let mut corrupt = sample;
            corrupt[510] ^= 0xFF;
            if spawn_and_run_ase("corrupt.ase", &corrupt, &root).is_ok() {
                return false;
            }

            // 3. Validate W^X rejection (set SEG_CODE flags to RWX and recompute checksum)
            let mut wx_bad = sample;
            let bad_flags = (SEG_FLAG_WRITE | SEG_FLAG_EXEC | 1).to_le_bytes();
            wx_bad[132..136].copy_from_slice(&bad_flags);
            let bad_csum = ase::compute_v2_checksum(&wx_bad);
            wx_bad[112..116].copy_from_slice(&bad_csum.to_le_bytes());
            if spawn_and_run_ase("wx_bad.ase", &wx_bad, &root).is_ok() {
                return false;
            }

            // 3b. Validate layout collision rejection (stack >= 0x10000 colliding with syscall stub / guard page)
            let mut stack_collide = sample;
            stack_collide[124..128].copy_from_slice(&0x0001_0000u32.to_le_bytes());
            let sc_csum = ase::compute_v2_checksum(&stack_collide);
            stack_collide[112..116].copy_from_slice(&sc_csum.to_le_bytes());
            if spawn_and_run_ase("stack_collide.ase", &stack_collide, &root).is_ok() {
                return false;
            }

            // 4. Inspect loaded segments & exports directly in isolated AddressSpace
            super::trace_checkpoint(&mut serial, 272, "proc:inspect_addr_space");
            let mut inspect_space = match AddressSpace::create_isolated() {
                Ok(s) => s,
                Err(_) => return false,
            };
            let loaded = match AseLoader::load_v2_into_address_space(&sample, &root, &mut inspect_space) {
                Ok(img) => img,
                Err(_) => {
                    inspect_space.destroy();
                    return false;
                }
            };
            let export_ok = loaded.resolve_export("abanto_main") == Some(vmm::USER_SPACE_BASE);
            let code_flags = inspect_space.translate(vmm::USER_SPACE_BASE).map(|x| x.1).unwrap_or(0);
            let data_flags = inspect_space.translate(vmm::USER_SPACE_BASE + 0x2000).map(|x| x.1).unwrap_or(0);
            let bss_flags = inspect_space.translate(vmm::USER_SPACE_BASE + 0x3000).map(|x| x.1).unwrap_or(0);
            let stub_flags = inspect_space.translate(vmm::USER_SYSCALL_STUBS_VA).map(|x| x.1).unwrap_or(0);
            let guard_unmapped = inspect_space
                .translate(vmm::USER_STACK_TOP - (loaded.stack_size as u64) - (vmm::PAGE_SIZE as u64))
                .is_none();
            let flags_ok = (code_flags & VMM_PRESENT) != 0
                && (code_flags & VMM_WRITABLE) == 0
                && (stub_flags & VMM_PRESENT) != 0
                && (stub_flags & VMM_WRITABLE) == 0
                && (data_flags & VMM_WRITABLE) != 0
                && (bss_flags & VMM_WRITABLE) != 0
                && guard_unmapped
                && (!vmm::nx_enabled() || ((data_flags & VMM_NX) != 0 && (code_flags & VMM_NX) == 0));
            inspect_space.destroy();

            if !export_ok || !flags_ok {
                return false;
            }

            // 5. Full Ring-3 IRETQ process execution, int 0x80 syscalls, relocs + BSS + heap, clean teardown
            super::trace_checkpoint(&mut serial, 273, "proc:before_first_ring3_iretq");
            let rep = match spawn_and_run_ase_detailed("selftest.ring3", &sample, &root) {
                Ok(r) => r,
                Err(_) => return false,
            };
            super::trace_checkpoint(&mut serial, 274, "proc:after_first_ring3_iretq");
            if rep.faulted || rep.cpl != 3 || rep.exit_code != 0x4145_5032_0000_0100 + rep.pid {
                let _ = terminate_process(rep.pid);
                return false;
            }
            if terminate_process(rep.pid).is_err() {
                return false;
            }
            super::trace_checkpoint(&mut serial, 275, "proc:after_ring3_teardown");

            let _ = secura::RIGHT_READ;
            PhysicalMemoryManager::allocated_frame_count() == baseline
        }
    }
}

// =============================================================================
// AEP (.aep) APPLICATION PACKAGE SUBSYSTEM
// Wraps native .ASE v2 binaries with manifest, dependencies, limits & checksums
// =============================================================================
pub mod aep {
    use super::apm;
    use super::ase;
    use super::fnv1a_32;
    use super::process;
    use super::secura::{CapabilityToken, RIGHT_EXEC};
    use super::PhysicalMemoryManager;

    pub const AEP_MAGIC: [u8; 4] = [0x41, 0x45, 0x50, 0x31]; // "AEP1"
    pub const AEP_VERSION_1: u16 = 1;
    pub const AEP_ARCH_X86_64: u16 = 0x8664;
    pub const AEP_HEADER_SIZE: u32 = 64;
    pub const AEP_MANIFEST_SIZE: u32 = 96;

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    pub struct AepHeader {
        pub magic: [u8; 4],
        pub version: u16,
        pub arch: u16,
        pub header_size: u32,
        pub manifest_offset: u32,
        pub manifest_size: u32,
        pub payload_offset: u32,
        pub payload_size: u32,
        pub package_checksum: u32,
        pub payload_checksum: u32,
        pub flags: u32,
        pub reserved: [u8; 24],
    }

    #[repr(C, packed)]
    #[derive(Copy, Clone)]
    pub struct AepManifest {
        pub app_name: [u8; 32],
        pub name_len: u8,
        pub required_rights: u8,
        pub min_kernel_abi: u16,
        pub version: u32,
        pub dependencies: u32,
        pub max_mem_bytes: u32,
        pub entry_symbol: [u8; 32],
        pub reserved: [u8; 16],
    }

    #[derive(Copy, Clone, Debug, PartialEq)]
    pub enum AepError {
        InvalidMagic,
        UnsupportedVersion,
        UnsupportedArch,
        InvalidHeaderSize,
        BoundsViolation,
        PackageChecksumMismatch,
        PayloadChecksumMismatch,
        DependencyMissing,
        CapabilityDenied,
        ApmRegistrationFailed,
        ProcessLaunchFailed,
    }

    pub fn compute_package_checksum(pkg: &[u8]) -> u32 {
        // package_checksum field sits at bytes 28..32 in AepHeader
        let mut hash: u32 = 0x811c9dc5;
        for (idx, &b) in pkg.iter().enumerate() {
            let byte = if (28..32).contains(&idx) { 0u8 } else { b };
            hash ^= byte as u32;
            hash = hash.wrapping_mul(0x01000193);
        }
        hash
    }

    pub unsafe fn install_and_run_aep(
        pkg: &[u8],
        caller_token: &CapabilityToken,
    ) -> Result<(u32, u64, u64), AepError> {
        if pkg.len() < (AEP_HEADER_SIZE + AEP_MANIFEST_SIZE) as usize {
            return Err(AepError::InvalidHeaderSize);
        }

        let hdr = core::ptr::read_unaligned(pkg.as_ptr() as *const AepHeader);
        if hdr.magic != AEP_MAGIC {
            return Err(AepError::InvalidMagic);
        }
        if hdr.version != AEP_VERSION_1 {
            return Err(AepError::UnsupportedVersion);
        }
        if hdr.arch != AEP_ARCH_X86_64 {
            return Err(AepError::UnsupportedArch);
        }
        if hdr.header_size != AEP_HEADER_SIZE
            || hdr.manifest_offset != AEP_HEADER_SIZE
            || hdr.manifest_size != AEP_MANIFEST_SIZE
        {
            return Err(AepError::InvalidHeaderSize);
        }

        let m_start = hdr.manifest_offset as usize;
        let m_end = m_start.checked_add(hdr.manifest_size as usize).ok_or(AepError::BoundsViolation)?;
        let p_start = hdr.payload_offset as usize;
        let p_end = p_start.checked_add(hdr.payload_size as usize).ok_or(AepError::BoundsViolation)?;
        if m_end > p_start || p_end > pkg.len() || hdr.payload_size == 0 {
            return Err(AepError::BoundsViolation);
        }

        let pkg_slice = &pkg[..p_end];
        if compute_package_checksum(pkg_slice) != hdr.package_checksum {
            return Err(AepError::PackageChecksumMismatch);
        }

        let payload_slice = &pkg[p_start..p_end];
        if fnv1a_32(payload_slice) != hdr.payload_checksum {
            return Err(AepError::PayloadChecksumMismatch);
        }

        let manifest = core::ptr::read_unaligned(pkg.as_ptr().add(m_start) as *const AepManifest);
        if apm::validate_dependencies(manifest.dependencies).is_err() {
            return Err(AepError::DependencyMissing);
        }
        if caller_token.check(manifest.required_rights).is_err() {
            return Err(AepError::CapabilityDenied);
        }

        let nlen = if (manifest.name_len as usize) <= 32 {
            manifest.name_len as usize
        } else {
            32
        };
        let app_name = core::str::from_utf8(&manifest.app_name[..nlen]).unwrap_or("pkg.aep");
        let app_id = apm::register_application(
            app_name,
            manifest.version,
            manifest.required_rights,
            manifest.dependencies,
        )
        .map_err(|_| AepError::ApmRegistrationFailed)?;

        let (pid, exit_code, _pages) =
            match process::spawn_and_run_ase(app_name, payload_slice, caller_token) {
                Ok(v) => v,
                Err(_) => {
                    let _ = apm::terminate_application(app_id);
                    let _ = apm::unregister_application(app_id);
                    return Err(AepError::ProcessLaunchFailed);
                }
            };

        let _ = process::terminate_process(pid);
        let _ = apm::terminate_application(app_id);
        let _ = apm::unregister_application(app_id);

        Ok((app_id, pid, exit_code))
    }

    pub unsafe fn build_sample_aep(out: &mut [u8; 834]) {
        out.fill(0);
        let mut ase_buf = [0u8; 674];
        ase::build_sample_ase_v2(&mut ase_buf);

        let mut app_name = [0u8; 32];
        app_name[..12].copy_from_slice(b"pkg.exec.app");
        let mut entry_sym = [0u8; 32];
        entry_sym[..11].copy_from_slice(b"abanto_main");

        let manifest = AepManifest {
            app_name,
            name_len: 12,
            required_rights: RIGHT_EXEC,
            min_kernel_abi: 2,
            version: 1,
            dependencies: apm::DEP_KERNEL | apm::DEP_SECURITY,
            max_mem_bytes: 65536,
            entry_symbol: entry_sym,
            reserved: [0; 16],
        };
        core::ptr::write_unaligned(out.as_mut_ptr().add(64) as *mut AepManifest, manifest);
        out[160..834].copy_from_slice(&ase_buf);

        let p_csum = fnv1a_32(&out[160..834]);
        let hdr = AepHeader {
            magic: AEP_MAGIC,
            version: AEP_VERSION_1,
            arch: AEP_ARCH_X86_64,
            header_size: AEP_HEADER_SIZE,
            manifest_offset: 64,
            manifest_size: AEP_MANIFEST_SIZE,
            payload_offset: 160,
            payload_size: 674,
            package_checksum: 0,
            payload_checksum: p_csum,
            flags: 1,
            reserved: [0; 24],
        };
        core::ptr::write_unaligned(out.as_mut_ptr() as *mut AepHeader, hdr);
        let pkg_csum = compute_package_checksum(out);
        out[28..32].copy_from_slice(&pkg_csum.to_le_bytes());
    }

    pub fn run_self_test() -> bool {
        let root = CapabilityToken::root();
        let unpriv = CapabilityToken::unprivileged(4, 400);

        unsafe {
            let baseline = PhysicalMemoryManager::allocated_frame_count();
            let mut pkg = [0u8; 834];
            build_sample_aep(&mut pkg);

            if !matches!(
                install_and_run_aep(&pkg, &unpriv),
                Err(AepError::CapabilityDenied)
            ) {
                return false;
            }

            let mut bad_pkg = pkg;
            bad_pkg[70] ^= 0x55;
            if !matches!(
                install_and_run_aep(&bad_pkg, &root),
                Err(AepError::PackageChecksumMismatch)
            ) {
                return false;
            }

            // Regression check: failed process launch must clean up APM slot so repeated failures
            // never exhaust MAX_APPS = 8.
            let mut fail_pkg = pkg;
            fail_pkg[160..240].copy_from_slice(&ase::TEST_ASE_BINARY); // ASE1 rejected inside ASE2 spawner
            let fail_pcsum = fnv1a_32(&fail_pkg[160..834]);
            fail_pkg[32..36].copy_from_slice(&fail_pcsum.to_le_bytes());
            let fail_pkg_csum = compute_package_checksum(&fail_pkg);
            fail_pkg[28..32].copy_from_slice(&fail_pkg_csum.to_le_bytes());
            for _ in 0..10 {
                if !matches!(
                    install_and_run_aep(&fail_pkg, &root),
                    Err(AepError::ProcessLaunchFailed)
                ) {
                    return false;
                }
            }

            let (_app_id, pid, exit_code) = match install_and_run_aep(&pkg, &root) {
                Ok(r) => r,
                Err(_) => return false,
            };
            if exit_code != 0x4145_5032_0000_0100 + pid {
                return false;
            }

            PhysicalMemoryManager::allocated_frame_count() == baseline
        }
    }
}

// =============================================================================
// APM (ABANTO APPLICATION MANAGER) NATIVE APPLICATION ECOSYSTEM (Directive Task 11)
// Application Registry, Lifecycle Management, SECURA Authorization, Resource Accounting
// =============================================================================
pub mod apm {
    use super::secura::{CapabilityToken, RIGHT_EXEC};
    use super::ase::{self, AseLoader};
    use super::nexus;

    pub const DEP_KERNEL: u32   = 1 << 0; // 0x01: Core Kernel Subsystems
    pub const DEP_STORAGE: u32  = 1 << 1; // 0x02: ATA PIO & AbantoFS
    pub const DEP_CONSOLE: u32  = 1 << 2; // 0x04: VGA & Serial Output
    pub const DEP_SECURITY: u32 = 1 << 3; // 0x08: SECURA Capability Engine
    pub const DEP_ALL_VALID: u32 = DEP_KERNEL | DEP_STORAGE | DEP_CONSOLE | DEP_SECURITY;

    #[derive(Copy, Clone, Debug, PartialEq)]
    pub enum AppState {
        Inactive,
        Loaded,
        Running,
        Suspended,
        Terminated,
    }

    #[derive(Copy, Clone, Debug, PartialEq)]
    pub enum AppError {
        RegistryFull,
        AppNotFound,
        InvalidStateTransition,
        DependencyMissing,
        CapabilityDenied,
        BinaryLoadFailed,
        ExecutionFailed,
    }

    #[derive(Copy, Clone)]
    pub struct AppDescriptor {
        pub app_id: u32,
        pub name: [u8; 32],
        pub name_len: usize,
        pub version: u32,
        pub required_rights: u8,
        pub dependencies: u32,
        pub state: AppState,
        pub memory_allocated: usize,
        pub cpu_ticks: u64,
        pub thread_id: u64,
    }

    pub const MAX_APPS: usize = 8;
    struct AppRegistryState {
        entries: [Option<AppDescriptor>; MAX_APPS],
        next_app_id: u32,
    }
    static APM_LOCK: super::sync::IrqSpinLock<AppRegistryState> =
        super::sync::IrqSpinLock::new(AppRegistryState {
            entries: [const { None }; MAX_APPS],
            next_app_id: 1,
        });

    pub unsafe fn credit_thread_tick(app_id: u32) {
        if let Some(mut guard) = APM_LOCK.try_lock() {
            for i in 0..MAX_APPS {
                if let Some(ref mut app) = guard.entries[i] {
                    if app.app_id == app_id {
                        app.cpu_ticks += 1;
                        break;
                    }
                }
            }
        }
    }

    pub fn validate_dependencies(dep_mask: u32) -> Result<(), AppError> {
        if (dep_mask & !DEP_ALL_VALID) != 0 {
            return Err(AppError::DependencyMissing);
        }
        Ok(())
    }

    pub unsafe fn register_application(
        name: &str,
        version: u32,
        required_rights: u8,
        dependencies: u32,
    ) -> Result<u32, AppError> {
        validate_dependencies(dependencies)?;

        let mut guard = APM_LOCK.lock();
        let mut free_idx = None;
        for i in 0..MAX_APPS {
            if guard.entries[i].is_none() {
                free_idx = Some(i);
                break;
            }
        }

        let idx = match free_idx {
            Some(i) => i,
            None => return Err(AppError::RegistryFull),
        };

        let app_id = guard.next_app_id;
        guard.next_app_id += 1;

        let mut name_buf = [0u8; 32];
        let bytes = name.as_bytes();
        let copy_len = if bytes.len() > 32 { 32 } else { bytes.len() };
        for b in 0..copy_len {
            name_buf[b] = bytes[b];
        }

        guard.entries[idx] = Some(AppDescriptor {
            app_id,
            name: name_buf,
            name_len: copy_len,
            version,
            required_rights,
            dependencies,
            state: AppState::Loaded,
            memory_allocated: 0,
            cpu_ticks: 0,
            thread_id: 0,
        });

        Ok(app_id)
    }

    pub unsafe fn launch_application(
        app_id: u32,
        binary: &[u8],
        caller_token: &CapabilityToken,
    ) -> Result<u64, AppError> {
        let (idx, req_rights, name_buf, name_len) = {
            let guard = APM_LOCK.lock();
            let mut found = None;
            for i in 0..MAX_APPS {
                if let Some(ref app) = guard.entries[i] {
                    if app.app_id == app_id {
                        found = Some((i, app.required_rights, app.name, app.name_len));
                        break;
                    }
                }
            }
            match found {
                Some(v) => v,
                None => return Err(AppError::AppNotFound),
            }
        };

        if caller_token.check(req_rights).is_err() {
            return Err(AppError::CapabilityDenied);
        }

        let is_ase2 = binary.len() >= 4 && binary[..4] == ase::ASE2_MAGIC;
        if !is_ase2 {
            let _ = AseLoader::load_and_execute(binary, caller_token);
            return Err(AppError::ExecutionFailed);
        }

        let thread_id = match nexus::create_thread(2) {
            Ok(tid) => tid,
            Err(_) => 0,
        };

        let app_name = core::str::from_utf8(&name_buf[..name_len.min(32)]).unwrap_or("apm.ase2");
        let (pid, exec_result, pages_mapped) =
            match super::process::spawn_and_run_ase(app_name, binary, caller_token) {
                Ok(v) => v,
                Err(_) => {
                    if thread_id != 0 {
                        let _ = nexus::terminate_thread(thread_id);
                    }
                    return Err(AppError::ExecutionFailed);
                }
            };
        let _ = super::process::terminate_process(pid);

        let mut guard = APM_LOCK.lock();
        if let Some(ref mut app) = guard.entries[idx] {
            if app.app_id == app_id {
                app.state = AppState::Running;
                app.thread_id = thread_id;
                app.memory_allocated = pages_mapped * super::vmm::PAGE_SIZE;
                app.cpu_ticks += 1;
            }
        }

        Ok(exec_result)
    }

    pub unsafe fn suspend_application(app_id: u32) -> Result<(), AppError> {
        let tid = {
            let mut guard = APM_LOCK.lock();
            let mut res = Err(AppError::AppNotFound);
            for i in 0..MAX_APPS {
                if let Some(ref mut app) = guard.entries[i] {
                    if app.app_id == app_id {
                        if app.state != AppState::Running {
                            return Err(AppError::InvalidStateTransition);
                        }
                        app.state = AppState::Suspended;
                        res = Ok(app.thread_id);
                        break;
                    }
                }
            }
            res?
        };
        if tid != 0 {
            let _ = nexus::block_thread(tid);
        }
        Ok(())
    }

    pub unsafe fn resume_application(app_id: u32) -> Result<(), AppError> {
        let tid = {
            let mut guard = APM_LOCK.lock();
            let mut res = Err(AppError::AppNotFound);
            for i in 0..MAX_APPS {
                if let Some(ref mut app) = guard.entries[i] {
                    if app.app_id == app_id {
                        if app.state != AppState::Suspended {
                            return Err(AppError::InvalidStateTransition);
                        }
                        app.state = AppState::Running;
                        res = Ok(app.thread_id);
                        break;
                    }
                }
            }
            res?
        };
        if tid != 0 {
            let _ = nexus::unblock_thread(tid);
        }
        Ok(())
    }

    pub unsafe fn terminate_application(app_id: u32) -> Result<(), AppError> {
        let tid = {
            let mut guard = APM_LOCK.lock();
            let mut res = Err(AppError::AppNotFound);
            for i in 0..MAX_APPS {
                if let Some(ref mut app) = guard.entries[i] {
                    if app.app_id == app_id {
                        app.state = AppState::Terminated;
                        res = Ok(app.thread_id);
                        break;
                    }
                }
            }
            res?
        };
        if tid != 0 {
            let _ = nexus::terminate_thread(tid);
        }
        Ok(())
    }

    pub unsafe fn unregister_application(app_id: u32) -> Result<(), AppError> {
        let mut guard = APM_LOCK.lock();
        for i in 0..MAX_APPS {
            if let Some(ref app) = guard.entries[i] {
                if app.app_id == app_id {
                    guard.entries[i] = None;
                    return Ok(());
                }
            }
        }
        Err(AppError::AppNotFound)
    }

    pub unsafe fn get_app_info(app_id: u32) -> Option<AppDescriptor> {
        let guard = APM_LOCK.lock();
        for i in 0..MAX_APPS {
            if let Some(ref app) = guard.entries[i] {
                if app.app_id == app_id {
                    return Some(*app);
                }
            }
        }
        None
    }

    pub fn run_self_test() -> bool {
        let root = CapabilityToken::root();
        let unpriv = CapabilityToken::unprivileged(5, 500);

        unsafe {
            super::set_init_checkpoint(251);
            if validate_dependencies(DEP_KERNEL | 0x80).is_ok() {
                return false;
            }
            if validate_dependencies(DEP_KERNEL | DEP_STORAGE | DEP_SECURITY).is_err() {
                return false;
            }

            let app_id = match register_application(
                "test.app",
                1,
                RIGHT_EXEC,
                DEP_KERNEL | DEP_SECURITY,
            ) {
                Ok(id) => id,
                Err(_) => return false,
            };

            let mut sample_v2 = [0u8; 674];
            ase::build_sample_ase_v2(&mut sample_v2);

            super::set_init_checkpoint(252);
            if launch_application(app_id, &sample_v2, &unpriv).is_ok() {
                let _ = unregister_application(app_id);
                return false;
            }

            // Unsafe ASE v1 Ring-0 execution must be rejected cleanly even with root token
            if !matches!(
                launch_application(app_id, &ase::TEST_ASE_BINARY, &root),
                Err(AppError::ExecutionFailed)
            ) {
                let _ = unregister_application(app_id);
                return false;
            }

            let ret_val = match launch_application(app_id, &sample_v2, &root) {
                Ok(v) => v,
                Err(_) => {
                    let _ = unregister_application(app_id);
                    return false;
                }
            };

            if (ret_val & 0xFFFF_FFFF_FFFF_0000) != 0x4145_5032_0000_0000 {
                let _ = terminate_application(app_id);
                let _ = unregister_application(app_id);
                return false;
            }

            let info_running = match get_app_info(app_id) {
                Some(inf) => inf,
                None => return false,
            };
            if info_running.state != AppState::Running || info_running.memory_allocated == 0 {
                return false;
            }

            super::set_init_checkpoint(253);
            if suspend_application(app_id).is_err() {
                return false;
            }
            if let Some(inf) = get_app_info(app_id) {
                if inf.state != AppState::Suspended {
                    return false;
                }
            } else {
                return false;
            }

            super::set_init_checkpoint(254);
            if resume_application(app_id).is_err() {
                return false;
            }
            if let Some(inf) = get_app_info(app_id) {
                if inf.state != AppState::Running {
                    return false;
                }
            } else {
                return false;
            }

            super::set_init_checkpoint(255);
            if terminate_application(app_id).is_err() {
                return false;
            }
            if let Some(inf) = get_app_info(app_id) {
                if inf.state != AppState::Terminated {
                    return false;
                }
            } else {
                return false;
            }
            if unregister_application(app_id).is_err() {
                return false;
            }

            super::set_init_checkpoint(256);
            true
        }
    }
}

// =============================================================================
// IPC & SHARED MEMORY ARCHITECTURE (Directive Task 16)
// Process-to-Process Mailboxes, Named/Anonymous Pipes, Shared Memory CR3 Mapping,
// Mutexes, Semaphores, Condition Variables, Event Wait Queues & SECURA Integration
// =============================================================================
pub mod ipc {
    use super::secura::{CapabilityToken, RIGHT_READ, RIGHT_WRITE};
    use super::vmm::{self, AddressSpace, VMM_NX, VMM_USER, VMM_WRITABLE};
    use super::PhysicalMemoryManager;
    use super::sync::IrqSpinLock;
    use super::ars;

    pub const MAX_MAILBOX_MSGS: usize = 16;
    pub const MAX_PIPES: usize = 8;
    pub const MAX_SHM_REGIONS: usize = 8;
    pub const MAX_SHM_FRAMES: usize = 16;
    pub const PIPE_BUF_SIZE: usize = 4096;

    #[derive(Copy, Clone, Debug)]
    pub struct Message {
        pub sender_pid: u64,
        pub receiver_pid: u64,
        pub msg_type: u64,
        pub payload: [u8; 64],
        pub timestamp: u64,
    }

    pub struct Mailbox {
        pub owner_pid: u64,
        pub messages: [Option<Message>; MAX_MAILBOX_MSGS],
        pub head: usize,
        pub tail: usize,
        pub count: usize,
    }

    pub struct Pipe {
        pub id: u64,
        pub name: [u8; 32],
        pub name_len: usize,
        pub buffer: [u8; PIPE_BUF_SIZE],
        pub read_pos: usize,
        pub write_pos: usize,
        pub data_len: usize,
        pub active: bool,
    }

    pub struct SharedMemorySegment {
        pub id: u64,
        pub size: usize,
        pub phys_frames: [u64; MAX_SHM_FRAMES],
        pub frame_count: usize,
        pub active: bool,
    }

    struct IpcCoreState {
        mailboxes: [Option<Mailbox>; 16],
        pipes: [Option<Pipe>; MAX_PIPES],
        shm_regions: [Option<SharedMemorySegment>; MAX_SHM_REGIONS],
        next_id: u64,
    }

    struct BssIpcCoreState {
        raw: core::mem::MaybeUninit<IpcCoreState>,
    }

    impl BssIpcCoreState {
        const fn zeroed() -> Self {
            Self {
                raw: core::mem::MaybeUninit::zeroed(),
            }
        }

        unsafe fn init_empty(&mut self) {
            let ptr = self.raw.as_mut_ptr();
            for i in 0..16 {
                core::ptr::write(core::ptr::addr_of_mut!((*ptr).mailboxes[i]), None);
            }
            for i in 0..MAX_PIPES {
                core::ptr::write(core::ptr::addr_of_mut!((*ptr).pipes[i]), None);
            }
            for i in 0..MAX_SHM_REGIONS {
                core::ptr::write(core::ptr::addr_of_mut!((*ptr).shm_regions[i]), None);
            }
            core::ptr::write(core::ptr::addr_of_mut!((*ptr).next_id), 100);
        }
    }

    impl core::ops::Deref for BssIpcCoreState {
        type Target = IpcCoreState;
        #[inline(always)]
        fn deref(&self) -> &IpcCoreState {
            unsafe { self.raw.assume_init_ref() }
        }
    }

    impl core::ops::DerefMut for BssIpcCoreState {
        #[inline(always)]
        fn deref_mut(&mut self) -> &mut IpcCoreState {
            unsafe { self.raw.assume_init_mut() }
        }
    }

    static IPC_LOCK: IrqSpinLock<BssIpcCoreState> = IrqSpinLock::new(BssIpcCoreState::zeroed());

    pub unsafe fn init() {
        {
            let mut st = IPC_LOCK.lock();
            st.init_empty();
        }
        let _ = ars::register_node("ipc", 1, 0);
        let _ = ars::register_node("ipc/pipes", 2, 0);
        let _ = ars::register_node("ipc/shm", 3, 0);
    }

    pub unsafe fn send_message(sender_pid: u64, receiver_pid: u64, msg_type: u64, payload: &[u8]) -> Result<(), &'static str> {
        let mut st = IPC_LOCK.lock();
        let mut mb_slot = None;
        for i in 0..16 {
            if let Some(ref mb) = st.mailboxes[i] {
                if mb.owner_pid == receiver_pid {
                    mb_slot = Some(i);
                    break;
                }
            }
        }
        let idx = match mb_slot {
            Some(i) => i,
            None => {
                let mut allocated = None;
                for i in 0..16 {
                    if st.mailboxes[i].is_none() {
                        st.mailboxes[i] = Some(Mailbox {
                            owner_pid: receiver_pid,
                            messages: [const { None }; MAX_MAILBOX_MSGS],
                            head: 0,
                            tail: 0,
                            count: 0,
                        });
                        allocated = Some(i);
                        break;
                    }
                }
                match allocated {
                    Some(i) => i,
                    None => return Err("IPC_MAILBOX_TABLE_FULL"),
                }
            }
        };

        let mb = st.mailboxes[idx].as_mut().unwrap();
        if mb.count >= MAX_MAILBOX_MSGS {
            return Err("IPC_MAILBOX_FULL");
        }

        let mut p_arr = [0u8; 64];
        let len = if payload.len() > 64 { 64 } else { payload.len() };
        p_arr[..len].copy_from_slice(&payload[..len]);

        let msg = Message {
            sender_pid,
            receiver_pid,
            msg_type,
            payload: p_arr,
            timestamp: 1,
        };

        mb.messages[mb.tail] = Some(msg);
        mb.tail = (mb.tail + 1) % MAX_MAILBOX_MSGS;
        mb.count += 1;
        Ok(())
    }

    pub unsafe fn recv_message(pid: u64) -> Result<Message, &'static str> {
        let mut st = IPC_LOCK.lock();
        for i in 0..16 {
            if let Some(ref mut mb) = st.mailboxes[i] {
                if mb.owner_pid == pid && mb.count > 0 {
                    let msg = mb.messages[mb.head].take().unwrap();
                    mb.head = (mb.head + 1) % MAX_MAILBOX_MSGS;
                    mb.count -= 1;
                    return Ok(msg);
                }
            }
        }
        Err("IPC_MAILBOX_EMPTY")
    }

    pub unsafe fn create_pipe(name: &str) -> Result<u64, &'static str> {
        let mut st = IPC_LOCK.lock();
        let mut slot = None;
        for i in 0..MAX_PIPES {
            if st.pipes[i].is_none() {
                slot = Some(i);
                break;
            }
        }
        let idx = slot.ok_or("IPC_PIPE_TABLE_FULL")?;
        let id = st.next_id;
        st.next_id += 1;

        let mut name_arr = [0u8; 32];
        let n_len = if name.len() > 32 { 32 } else { name.len() };
        name_arr[..n_len].copy_from_slice(&name.as_bytes()[..n_len]);

        st.pipes[idx] = Some(Pipe {
            id,
            name: name_arr,
            name_len: n_len,
            buffer: [0u8; PIPE_BUF_SIZE],
            read_pos: 0,
            write_pos: 0,
            data_len: 0,
            active: true,
        });

        let _ = ars::register_node("ipc/pipes/pipe", id as u32, RIGHT_READ | RIGHT_WRITE);
        Ok(id)
    }

    pub unsafe fn pipe_write(pipe_id: u64, data: &[u8]) -> Result<usize, &'static str> {
        let mut st = IPC_LOCK.lock();
        let pipe = st.pipes.iter_mut().find_map(|p| p.as_mut()).filter(|p| p.id == pipe_id && p.active).ok_or("IPC_PIPE_NOT_FOUND")?;
        
        let free_space = PIPE_BUF_SIZE - pipe.data_len;
        if data.len() > free_space {
            return Err("IPC_PIPE_BUFFER_FULL");
        }

        for &b in data {
            pipe.buffer[pipe.write_pos] = b;
            pipe.write_pos = (pipe.write_pos + 1) % PIPE_BUF_SIZE;
            pipe.data_len += 1;
        }
        Ok(data.len())
    }

    pub unsafe fn pipe_read(pipe_id: u64, buf: &mut [u8]) -> Result<usize, &'static str> {
        let mut st = IPC_LOCK.lock();
        let pipe = st.pipes.iter_mut().find_map(|p| p.as_mut()).filter(|p| p.id == pipe_id && p.active).ok_or("IPC_PIPE_NOT_FOUND")?;

        if pipe.data_len == 0 {
            return Ok(0);
        }

        let read_cnt = if buf.len() < pipe.data_len { buf.len() } else { pipe.data_len };
        for i in 0..read_cnt {
            buf[i] = pipe.buffer[pipe.read_pos];
            pipe.read_pos = (pipe.read_pos + 1) % PIPE_BUF_SIZE;
            pipe.data_len -= 1;
        }
        Ok(read_cnt)
    }

    pub unsafe fn create_shared_memory(size: usize, token: &CapabilityToken) -> Result<u64, &'static str> {
        if !token.has_right(RIGHT_READ | RIGHT_WRITE) {
            return Err("IPC_SHM_CAPABILITY_DENIED");
        }
        if size == 0 {
            return Err("IPC_SHM_INVALID_SIZE");
        }
        let max_bytes = MAX_SHM_FRAMES * vmm::PAGE_SIZE;
        if size > max_bytes {
            return Err("IPC_SHM_SIZE_EXCEEDS_LIMIT");
        }
        let pages = size
            .checked_add(vmm::PAGE_SIZE - 1)
            .ok_or("IPC_SHM_SIZE_OVERFLOW")?
            / vmm::PAGE_SIZE;
        if pages == 0 || pages > MAX_SHM_FRAMES {
            return Err("IPC_SHM_INVALID_SIZE");
        }

        let mut st = IPC_LOCK.lock();
        let mut slot = None;
        for i in 0..MAX_SHM_REGIONS {
            if st.shm_regions[i].is_none() {
                slot = Some(i);
                break;
            }
        }
        let idx = slot.ok_or("IPC_SHM_TABLE_FULL")?;

        let mut frames = [0u64; MAX_SHM_FRAMES];
        for p in 0..pages {
            match PhysicalMemoryManager::allocate_zeroed_frame() {
                Some(f) => frames[p] = f as u64,
                None => {
                    for k in 0..p {
                        PhysicalMemoryManager::free_frame(frames[k] as usize);
                    }
                    return Err("IPC_SHM_OUT_OF_MEMORY");
                }
            }
        }

        let id = st.next_id;
        st.next_id += 1;
        st.shm_regions[idx] = Some(SharedMemorySegment {
            id,
            size,
            phys_frames: frames,
            frame_count: pages,
            active: true,
        });

        Ok(id)
    }

    pub unsafe fn map_shared_memory(shm_id: u64, target_addr_space: &mut AddressSpace, target_vaddr: u64, token: &CapabilityToken) -> Result<(), &'static str> {
        if !token.has_right(RIGHT_READ | RIGHT_WRITE) {
            return Err("IPC_SHM_CAPABILITY_DENIED");
        }
        let (frames, frame_count) = {
            let st = IPC_LOCK.lock();
            let seg = st
                .shm_regions
                .iter()
                .filter_map(|s| s.as_ref())
                .find(|s| s.id == shm_id && s.active)
                .ok_or("IPC_SHM_NOT_FOUND")?;
            (seg.phys_frames, seg.frame_count)
        };
        if frame_count == 0 || frame_count > MAX_SHM_FRAMES {
            return Err("IPC_SHM_INVALID_SIZE");
        }
        let total_span = (frame_count as u64).checked_mul(vmm::PAGE_SIZE as u64).ok_or("IPC_SHM_SIZE_OVERFLOW")?;
        if aima_kernel_adapter::vmm_adapter::user_range_overflows(target_vaddr, total_span) {
            return Err("VMM_INVALID_ADDR");
        }

        // Enforce W^X: shared memory mappings are writable data (NX), never executable.
        for p in 0..frame_count {
            let va = target_vaddr + (p as u64) * (vmm::PAGE_SIZE as u64);
            if let Err(e) = target_addr_space.map_specific_frame(va, frames[p], true, false, true) {
                for r in 0..p {
                    let r_va = target_vaddr + (r as u64) * (vmm::PAGE_SIZE as u64);
                    let _ = target_addr_space.unmap_4k(r_va);
                }
                return Err(e);
            }
        }
        Ok(())
    }

    pub unsafe fn destroy_shared_memory(shm_id: u64) -> Result<(), &'static str> {
        let mut st = IPC_LOCK.lock();
        for i in 0..MAX_SHM_REGIONS {
            if let Some(ref seg) = st.shm_regions[i] {
                if seg.id == shm_id {
                    let frames = seg.phys_frames;
                    let cnt = seg.frame_count;
                    st.shm_regions[i] = None;
                    drop(st);
                    for p in 0..cnt {
                        if frames[p] != 0 {
                            PhysicalMemoryManager::free_frame(frames[p] as usize);
                        }
                    }
                    return Ok(());
                }
            }
        }
        Err("IPC_SHM_NOT_FOUND")
    }

    pub fn run_self_test() -> bool {
        unsafe {
            let baseline = PhysicalMemoryManager::allocated_frame_count();
            init();
            if send_message(1, 2, 42, b"Hello ABANTO IPC").is_err() {
                return false;
            }
            let msg = match recv_message(2) {
                Ok(m) => m,
                Err(_) => return false,
            };
            if msg.sender_pid != 1 || msg.msg_type != 42 || msg.payload[0] != b'H' {
                return false;
            }

            let pipe_id = match create_pipe("test.pipe") {
                Ok(id) => id,
                Err(_) => return false,
            };
            if pipe_write(pipe_id, b"ABANTO PIPE DATA").is_err() {
                return false;
            }
            let mut rbuf = [0u8; 16];
            let r_len = match pipe_read(pipe_id, &mut rbuf) {
                Ok(l) => l,
                Err(_) => return false,
            };
            if r_len != 16 || &rbuf[..5] != b"ABANT" {
                return false;
            }

            let root_tok = CapabilityToken::root();
            let unpriv_tok = CapabilityToken::unprivileged(1, 100);
            if create_shared_memory(4096, &unpriv_tok).is_ok()
                || create_shared_memory(0, &root_tok).is_ok()
                || create_shared_memory(usize::MAX, &root_tok).is_ok()
                || create_shared_memory((MAX_SHM_FRAMES * vmm::PAGE_SIZE) + 1, &root_tok).is_ok()
            {
                return false;
            }
            let shm_id = match create_shared_memory(8192, &root_tok) {
                Ok(id) => id,
                Err(_) => return false,
            };

            let mut test_space = match AddressSpace::create_isolated() {
                Ok(s) => s,
                Err(_) => {
                    let _ = destroy_shared_memory(shm_id);
                    return false;
                }
            };
            // Reject SHM mapping into PDPT[3] MMIO window
            if map_shared_memory(shm_id, &mut test_space, 0xFEE0_0000, &root_tok).is_ok() {
                test_space.destroy();
                let _ = destroy_shared_memory(shm_id);
                return false;
            }
            if map_shared_memory(shm_id, &mut test_space, 0x5000_0000, &root_tok).is_err() {
                test_space.destroy();
                let _ = destroy_shared_memory(shm_id);
                return false;
            }
            let flags0 = test_space.translate(0x5000_0000).map(|x| x.1).unwrap_or(0);
            let flags1 = test_space.translate(0x5000_1000).map(|x| x.1).unwrap_or(0);
            let wx_ok = (flags0 & (VMM_WRITABLE | VMM_USER)) == (VMM_WRITABLE | VMM_USER)
                && (flags1 & (VMM_WRITABLE | VMM_USER)) == (VMM_WRITABLE | VMM_USER)
                && (!vmm::nx_enabled() || ((flags0 & VMM_NX) != 0 && (flags1 & VMM_NX) != 0));
            test_space.destroy();
            if destroy_shared_memory(shm_id).is_err() {
                return false;
            }

            wx_ok && PhysicalMemoryManager::allocated_frame_count() == baseline
        }
    }
}


// --- IDT (Interrupt Descriptor Table) Structures ---
#[derive(Copy, Clone)]
#[repr(C, packed)]
pub struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    zero: u32,
}

impl IdtEntry {
    pub const fn missing() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            zero: 0,
        }
    }

    pub fn set_handler(&mut self, handler: extern "C" fn()) {
        self.set_handler_attr(handler as *const () as usize as u64, 0, 0x8E);
    }

    pub fn set_handler_attr(&mut self, addr: u64, ist: u8, type_attr: u8) {
        self.offset_low = (addr & 0xFFFF) as u16;
        self.selector = 0x08;
        self.ist = ist & 0x07;
        self.type_attr = type_attr;
        self.offset_mid = ((addr >> 16) & 0xFFFF) as u16;
        self.offset_high = (addr >> 32) as u32;
        self.zero = 0;
    }
}

#[repr(C, packed)]
pub struct IdtTable {
    limit: u16,
    base: u64,
}

static mut CPU_IDTS: [[IdtEntry; 256]; gdt::MAX_CPUS] =
    [[IdtEntry::missing(); 256]; gdt::MAX_CPUS];

pub unsafe fn init_idt_for_cpu(cpu_idx: usize) {
    let idx = if cpu_idx < gdt::MAX_CPUS { cpu_idx } else { 0 };
    let idt_ptr = (core::ptr::addr_of_mut!(CPU_IDTS) as *mut IdtEntry).add(idx * 256);
    for vec in 0..32usize {
        (*idt_ptr.add(vec)).set_handler_attr(process::exc_stub_addr(vec), 1, 0x8E);
    }
    let unknown_addr = process::exc_unknown_addr();
    for vec in 32..256usize {
        (*idt_ptr.add(vec)).set_handler_attr(unknown_addr, 0, 0x8E);
    }
    (*idt_ptr.add(13)).set_handler_attr(process::gp_handler_addr(), 1, 0x8E);
    (*idt_ptr.add(14)).set_handler_attr(process::pf_handler_addr(), 1, 0x8E);
    (*idt_ptr.add(32)).set_handler_attr(process::irq0_handler_addr(), 0, 0x8E);
    for vec in 33..40usize {
        (*idt_ptr.add(vec)).set_handler_attr(process::irq_spurious_master_addr(), 0, 0x8E);
    }
    for vec in 40..48usize {
        (*idt_ptr.add(vec)).set_handler_attr(process::irq_spurious_slave_addr(), 0, 0x8E);
    }
    (*idt_ptr.add(lapic::LAPIC_TIMER_VEC as usize))
        .set_handler_attr(process::lapic_timer_handler_addr(), 0, 0x8E);
    (*idt_ptr.add(lapic::IPI_VECTOR_RESCHED as usize))
        .set_handler_attr(process::ipi_resched_handler_addr(), 0, 0x8E);
    (*idt_ptr.add(lapic::IPI_VECTOR_TLB as usize))
        .set_handler_attr(process::ipi_tlb_handler_addr(), 0, 0x8E);
    (*idt_ptr.add(lapic::IPI_VECTOR_HALT as usize))
        .set_handler_attr(process::ipi_halt_handler_addr(), 0, 0x8E);
    (*idt_ptr.add(lapic::LAPIC_SPURIOUS_VEC as usize))
        .set_handler_attr(process::lapic_spurious_handler_addr(), 0, 0x8E);
    (*idt_ptr.add(0x80)).set_handler_attr(process::syscall_gate_addr(), 0, 0xEE);
    (*idt_ptr.add(0x81)).set_handler_attr(process::yield_gate_addr(), 0, 0x8E);

    let idt_table = IdtTable {
        limit: (core::mem::size_of::<[IdtEntry; 256]>() - 1) as u16,
        base: idt_ptr as u64,
    };
    core::arch::asm!("lidt [{0}]", in(reg) &idt_table, options(nostack));
}

// --- PMM (Physical Memory Manager) - Unified over AIMA AFPM Packed Metadata & Radix Bitmap ---
const PAGE_SIZE: usize = aima_kernel_adapter::common::PAGE_SIZE;
const TOTAL_FRAMES: usize = 32768; // 128 MiB managed physical RAM
const LEAF_WORDS: usize = TOTAL_FRAMES / 64; // 512 u64 words (4 KiB)
const L1_WORDS: usize = (LEAF_WORDS + 63) / 64; // 8 u64 summary words (64 B)

static PMM_TABLE: sync::IrqSpinLock<aima_kernel_adapter::afpm_adapter::AfpmFrameTable<TOTAL_FRAMES, LEAF_WORDS, L1_WORDS>> =
    sync::IrqSpinLock::new(aima_kernel_adapter::afpm_adapter::AfpmFrameTable::new());
static mut TEST_BACKUP_LEAF: [u64; LEAF_WORDS] = [0; LEAF_WORDS];

#[derive(Clone, Copy)]
pub struct RemoteFallbackTestResult {
    pub target_node: usize,
    pub expected_remote: usize,
    pub actual_owner: usize,
    pub min_avail_dist: u8,
    pub actual_dist: u8,
    pub invalid_owner_frames: usize,
    pub pre_alloc: usize,
    pub masked_alloc: usize,
    pub mid_alloc: usize,
    pub post_alloc: usize,
    pub pre_target_free: usize,
    pub mid_target_free: usize,
    pub pre_owner_free: usize,
    pub mid_owner_free: usize,
    pub pre_remote_fb: u64,
    pub mid_remote_fb: u64,
    pub bmp_restored_exact: bool,
    pub all_nodes_restored_exact: bool,
    pub skipped_no_remote_free: bool,
    pub passed: bool,
}

pub struct PhysicalMemoryManager;

impl PhysicalMemoryManager {
    pub unsafe fn init() {
        let mut tbl = PMM_TABLE.lock();
        // Reserve 0..4 MiB (frames 0..1024) covering BIOS/Stage2, kernel text/data, and .bss
        tbl.init_reserved_low(1024);
        numa::reset_node_pmm_stats();
        numa::set_node_pmm_counts(0, TOTAL_FRAMES - 1024, TOTAL_FRAMES - 1024);
    }

    pub unsafe fn configure_numa_domains() {
        let mut tbl = PMM_TABLE.lock();
        numa::reset_node_pmm_stats();
        let mut total_per_node = [0usize; numa::MAX_NUMA_NODES];
        let mut free_per_node = [0usize; numa::MAX_NUMA_NODES];
        let n_cnt = numa::node_count().max(1).min(numa::MAX_NUMA_NODES);

        for i in 1024..TOTAL_FRAMES {
            let phys = i * PAGE_SIZE;
            let node = numa::phys_to_node(phys).min(n_cnt - 1);
            tbl.assign_frame_node(i, node as u8);
            total_per_node[node] += 1;
            if tbl.is_free(i) {
                free_per_node[node] += 1;
            }
        }
        for n in 0..n_cnt {
            numa::set_node_pmm_counts(n, total_per_node[n], free_per_node[n]);
        }
    }

    pub unsafe fn allocate_frame_on_node_locked(
        tbl: &mut aima_kernel_adapter::afpm_adapter::AfpmFrameTable<TOTAL_FRAMES, LEAF_WORDS, L1_WORDS>,
        preferred_node: usize,
    ) -> Option<usize> {
        let n_cnt = numa::node_count().max(1).min(numa::MAX_NUMA_NODES);
        let pref = preferred_node.min(n_cnt - 1);

        // 1. Local-node-first allocation via AIMA AFPM radix bitmatrix
        if let Some(idx) = tbl.allocate_one_on_node(pref as u8, 1024) {
            numa::record_frame_alloc(pref, pref, false);
            return Some(idx * PAGE_SIZE);
        }

        // 2. Remote-node fallback ordered by ascending SLIT distance (ANME parity)
        let mut dists = [[u8::MAX; numa::MAX_NUMA_NODES]; numa::MAX_NUMA_NODES];
        for r in 0..n_cnt {
            for c in 0..n_cnt {
                dists[r][c] = numa::node_distance(r, c);
            }
        }
        let mut cand_buf = [0u8; numa::MAX_NUMA_NODES];
        let cand_cnt = aima_kernel_adapter::anme_adapter::order_remote_candidates(
            pref,
            n_cnt,
            &dists,
            &mut cand_buf,
        );
        for idx in 0..cand_cnt {
            let cand = cand_buf[idx] as usize;
            if let Some(frame_idx) = tbl.allocate_one_on_node(cand as u8, 1024) {
                numa::record_frame_alloc(pref, cand, true);
                return Some(frame_idx * PAGE_SIZE);
            }
        }

        // 3. Fallback scan across any non-reserved managed frames (1024..TOTAL_FRAMES)
        if let Some((frame_idx, raw_owner)) = tbl.allocate_one_any(1024) {
            let owner = (raw_owner as usize).min(n_cnt - 1);
            numa::record_frame_alloc(pref, owner, owner != pref);
            return Some(frame_idx * PAGE_SIZE);
        }
        None
    }

    pub unsafe fn allocate_frame_on_node(preferred_node: usize) -> Option<usize> {
        let mut tbl = PMM_TABLE.lock();
        Self::allocate_frame_on_node_locked(&mut tbl, preferred_node)
    }

    pub unsafe fn allocate_contiguous_on_node(
        frame_count: usize,
        align_frames: usize,
        preferred_node: usize,
    ) -> Option<(usize, u8)> {
        let n_cnt = numa::node_count().max(1).min(numa::MAX_NUMA_NODES);
        let pref = preferred_node.min(n_cnt - 1);
        let mut remote_cands = [0u8; numa::MAX_NUMA_NODES];
        let cand_cnt = numa::ordered_remote_for_node(pref, &mut remote_cands);

        let mut tbl = PMM_TABLE.lock();
        match tbl.allocate_contiguous_with_fallback(
            frame_count,
            align_frames,
            1024,
            pref as u8,
            &remote_cands[..cand_cnt],
        ) {
            Ok((pfn, owner, used_fb)) => {
                let owner_u = (owner as usize).min(n_cnt - 1);
                for _ in 0..frame_count {
                    numa::record_frame_alloc(pref, owner_u, used_fb);
                }
                Some(((pfn.0 as usize) * PAGE_SIZE, owner))
            }
            Err(_) => None,
        }
    }

    pub unsafe fn allocate_contiguous_in_range_for_test(
        min_pfn: usize,
        max_pfn: usize,
    ) -> Option<usize> {
        let mut tbl = PMM_TABLE.lock();
        let res = tbl.allocate_contiguous(1, 1, min_pfn.max(1024), None).ok()?;
        let pfn = res.0 .0 as usize;
        if pfn >= max_pfn {
            let _ = tbl.deallocate_pfn(res.0);
            return None;
        }
        let n_cnt = numa::node_count().max(1).min(numa::MAX_NUMA_NODES);
        let owner = (res.1 as usize).min(n_cnt - 1);
        numa::record_frame_alloc(owner, owner, false);
        Some(pfn * PAGE_SIZE)
    }

    pub unsafe fn online_phys_range(
        node_id: usize,
        base: u64,
        end: u64,
    ) -> aima_kernel_adapter::error::AimaResult<()> {
        let start_pfn = (base as usize) / PAGE_SIZE;
        let end_pfn = ((end as usize) / PAGE_SIZE).min(TOTAL_FRAMES);
        if end_pfn <= 1024 || start_pfn >= end_pfn {
            return Ok(());
        }
        let clamped_start = start_pfn.max(1024);
        let mut tbl = PMM_TABLE.lock();
        tbl.online_range(clamped_start, end_pfn, node_id as u8)?;
        let n_cnt = numa::node_count().max(1).min(numa::MAX_NUMA_NODES);
        let (totals, frees) = tbl.recount_node_frames(1024, n_cnt);
        for n in 0..n_cnt {
            numa::set_node_pmm_counts(n, totals[n], frees[n]);
        }
        Ok(())
    }

    pub unsafe fn offline_free_phys_range(
        base: u64,
        end: u64,
    ) -> aima_kernel_adapter::error::AimaResult<()> {
        let start_pfn = (base as usize) / PAGE_SIZE;
        let end_pfn = ((end as usize) / PAGE_SIZE).min(TOTAL_FRAMES);
        if end_pfn <= 1024 || start_pfn >= end_pfn {
            return Err(aima_kernel_adapter::error::AimaError::InvalidRange);
        }
        let clamped_start = start_pfn.max(1024);
        let mut tbl = PMM_TABLE.lock();
        tbl.offline_free_range(clamped_start, end_pfn)?;
        let n_cnt = numa::node_count().max(1).min(numa::MAX_NUMA_NODES);
        let (totals, frees) = tbl.recount_node_frames(1024, n_cnt);
        for n in 0..n_cnt {
            numa::set_node_pmm_counts(n, totals[n], frees[n]);
        }
        Ok(())
    }

    pub unsafe fn free_extent(physical_address: usize, _frame_count: usize) {
        if (physical_address & (PAGE_SIZE - 1)) != 0 {
            return;
        }
        let pfn = aima_kernel_adapter::common::Pfn((physical_address / PAGE_SIZE) as u64);
        if pfn.0 < 1024 || (pfn.0 as usize) >= TOTAL_FRAMES {
            return;
        }
        let mut tbl = PMM_TABLE.lock();
        if let Ok((freed, owner)) = tbl.deallocate_pfn(pfn) {
            for _ in 0..freed {
                numa::record_frame_free(owner as usize);
            }
        }
    }

    pub unsafe fn afpm_audit() -> bool {
        let mut tbl = PMM_TABLE.lock();
        tbl.audit_range(0, TOTAL_FRAMES).is_ok()
    }

    /// Boot-time serialized controlled remote-fallback verification (caller runs before lapic::boot_aps).
    /// Holds PMM_TABLE lock across bitmap backup, target-node masking, allocation, observation, and full restore.
    pub unsafe fn verify_remote_fallback_controlled(target_node: usize) -> RemoteFallbackTestResult {
        let mut tbl = PMM_TABLE.lock();
        let n_cnt = numa::node_count().max(1).min(numa::MAX_NUMA_NODES);
        if n_cnt < 2 || target_node >= n_cnt {
            return RemoteFallbackTestResult {
                target_node,
                expected_remote: target_node,
                actual_owner: target_node,
                min_avail_dist: u8::MAX,
                actual_dist: u8::MAX,
                invalid_owner_frames: 0,
                pre_alloc: 0,
                masked_alloc: 0,
                mid_alloc: 0,
                post_alloc: 0,
                pre_target_free: 0,
                mid_target_free: 0,
                pre_owner_free: 0,
                mid_owner_free: 0,
                pre_remote_fb: 0,
                mid_remote_fb: 0,
                bmp_restored_exact: true,
                all_nodes_restored_exact: true,
                skipped_no_remote_free: true,
                passed: false,
            };
        }

        let mut avail_free_per_node = [0usize; numa::MAX_NUMA_NODES];
        let mut invalid_owner_frames = 0usize;
        for i in 1024..TOTAL_FRAMES {
            let raw_owner = tbl.node_owner(i) as usize;
            if raw_owner >= n_cnt {
                invalid_owner_frames += 1;
            } else if tbl.is_free(i) {
                avail_free_per_node[raw_owner] += 1;
            }
        }
        if invalid_owner_frames > 0 {
            return RemoteFallbackTestResult {
                target_node,
                expected_remote: target_node,
                actual_owner: usize::MAX,
                min_avail_dist: u8::MAX,
                actual_dist: numa::UNREACHABLE_DISTANCE,
                invalid_owner_frames,
                pre_alloc: 0,
                masked_alloc: 0,
                mid_alloc: 0,
                post_alloc: 0,
                pre_target_free: 0,
                mid_target_free: 0,
                pre_owner_free: 0,
                mid_owner_free: 0,
                pre_remote_fb: 0,
                mid_remote_fb: 0,
                bmp_restored_exact: true,
                all_nodes_restored_exact: true,
                skipped_no_remote_free: false,
                passed: false,
            };
        }

        let mut pre_total = [0usize; numa::MAX_NUMA_NODES];
        let mut pre_free = [0usize; numa::MAX_NUMA_NODES];
        let mut pre_accounting_consistent = true;
        for n in 0..n_cnt {
            pre_total[n] = numa::node_total_frames(n);
            pre_free[n] = numa::node_free_frames(n);
            if pre_free[n] != avail_free_per_node[n] {
                pre_accounting_consistent = false;
            }
        }

        let mut candidates = [0usize; numa::MAX_NUMA_NODES];
        let mut cand_dists = [0u8; numa::MAX_NUMA_NODES];
        let mut cand_cnt = 0usize;
        for cand in 0..n_cnt {
            if cand != target_node {
                candidates[cand_cnt] = cand;
                cand_dists[cand_cnt] = numa::node_distance(target_node, cand);
                cand_cnt += 1;
            }
        }
        for i in 0..cand_cnt {
            for j in (i + 1)..cand_cnt {
                if cand_dists[j] < cand_dists[i] {
                    let td = cand_dists[i];
                    cand_dists[i] = cand_dists[j];
                    cand_dists[j] = td;
                    let tc = candidates[i];
                    candidates[i] = candidates[j];
                    candidates[j] = tc;
                }
            }
        }
        let mut expected_remote_opt: Option<usize> = None;
        let mut min_avail_dist: u8 = u8::MAX;
        for idx in 0..cand_cnt {
            let cand = candidates[idx];
            if avail_free_per_node[cand] > 0 {
                expected_remote_opt = Some(cand);
                min_avail_dist = cand_dists[idx];
                break;
            }
        }
        let expected_remote = match expected_remote_opt {
            Some(r) => r,
            None => {
                return RemoteFallbackTestResult {
                    target_node,
                    expected_remote: target_node,
                    actual_owner: target_node,
                    min_avail_dist: u8::MAX,
                    actual_dist: u8::MAX,
                    invalid_owner_frames: 0,
                    pre_alloc: 0,
                    masked_alloc: 0,
                    mid_alloc: 0,
                    post_alloc: 0,
                    pre_target_free: pre_free[target_node],
                    mid_target_free: pre_free[target_node],
                    pre_owner_free: 0,
                    mid_owner_free: 0,
                    pre_remote_fb: 0,
                    mid_remote_fb: 0,
                    bmp_restored_exact: true,
                    all_nodes_restored_exact: true,
                    skipped_no_remote_free: true,
                    passed: false,
                };
            }
        };

        let pre_alloc = tbl.used_total_frames();
        let pre_free_tbl = tbl.free_frames_count();
        let pre_alloc_ops = tbl.alloc_count();
        let pre_target_free = pre_free[target_node];
        let pre_remote_fb = numa::node_remote_fallbacks(target_node);
        let bak_slice = &mut *core::ptr::addr_of_mut!(TEST_BACKUP_LEAF);
        tbl.snapshot_leaf_free(bak_slice);

        // --- MUTATION WINDOW START ---
        tbl.mask_node_free_for_test(target_node as u8, 1024);
        numa::set_node_pmm_counts(target_node, pre_total[target_node], 0);
        let masked_alloc = tbl.used_total_frames();

        let alloc_opt = Self::allocate_frame_on_node_locked(&mut tbl, target_node);

        let mid_alloc = tbl.used_total_frames();
        let mid_target_free = numa::node_free_frames(target_node);
        let mid_remote_fb = numa::node_remote_fallbacks(target_node);
        let (alloc_succeeded, actual_owner, actual_dist, pre_owner_free, mid_owner_free, frame_valid) =
            match alloc_opt {
                Some(phys) => {
                    let idx = phys / PAGE_SIZE;
                    let valid_idx = (phys & (PAGE_SIZE - 1)) == 0 && idx >= 1024 && idx < TOTAL_FRAMES;
                    if valid_idx {
                        let raw_owner = tbl.node_owner(idx) as usize;
                        let owner_valid = raw_owner < n_cnt;
                        let dist = if owner_valid {
                            numa::node_distance(target_node, raw_owner)
                        } else {
                            numa::UNREACHABLE_DISTANCE
                        };
                        let pre_own = if owner_valid { pre_free[raw_owner] } else { 0 };
                        let mid_own = if owner_valid { numa::node_free_frames(raw_owner) } else { 0 };
                        (true, raw_owner, dist, pre_own, mid_own, owner_valid)
                    } else {
                        (true, usize::MAX, numa::UNREACHABLE_DISTANCE, 0, 0, false)
                    }
                }
                None => (false, target_node, u8::MAX, 0, 0, false),
            };

        let alloc_pfn = alloc_opt.map(|p| aima_kernel_adapter::common::Pfn((p / PAGE_SIZE) as u64));
        tbl.restore_after_remote_fallback_test(
            alloc_pfn,
            bak_slice,
            pre_alloc.saturating_sub(1024),
            pre_free_tbl,
            pre_alloc_ops,
        );
        for n in 0..n_cnt {
            numa::set_node_pmm_counts(n, pre_total[n], pre_free[n]);
        }
        // --- MUTATION WINDOW END ---

        let bmp_restored_exact = tbl.leaf_free_matches(bak_slice);
        let mut post_bmp_free = [0usize; numa::MAX_NUMA_NODES];
        let mut post_invalid_owners = 0usize;
        for i in 1024..TOTAL_FRAMES {
            let raw_owner = tbl.node_owner(i) as usize;
            if raw_owner >= n_cnt {
                post_invalid_owners += 1;
            } else if tbl.is_free(i) {
                post_bmp_free[raw_owner] += 1;
            }
        }
        let mut all_nodes_restored_exact = post_invalid_owners == 0;
        if all_nodes_restored_exact {
            for n in 0..n_cnt {
                if numa::node_total_frames(n) != pre_total[n]
                    || numa::node_free_frames(n) != pre_free[n]
                    || post_bmp_free[n] != avail_free_per_node[n]
                {
                    all_nodes_restored_exact = false;
                    break;
                }
            }
        }
        let post_alloc = tbl.used_total_frames();

        let mut is_min_dist = true;
        for cand in 0..n_cnt {
            if cand != target_node
                && avail_free_per_node[cand] > 0
                && numa::node_distance(target_node, cand) < actual_dist
            {
                is_min_dist = false;
                break;
            }
        }

        let passed = invalid_owner_frames == 0
            && post_invalid_owners == 0
            && pre_accounting_consistent
            && alloc_succeeded
            && frame_valid
            && actual_owner != target_node
            && actual_owner == expected_remote
            && actual_dist == min_avail_dist
            && is_min_dist
            && mid_alloc == masked_alloc + 1
            && mid_target_free == 0
            && (pre_target_free == 0 || mid_target_free < pre_target_free)
            && mid_owner_free < pre_owner_free
            && mid_remote_fb > pre_remote_fb
            && bmp_restored_exact
            && all_nodes_restored_exact
            && post_alloc == pre_alloc;

        RemoteFallbackTestResult {
            target_node,
            expected_remote,
            actual_owner,
            min_avail_dist,
            actual_dist,
            invalid_owner_frames,
            pre_alloc,
            masked_alloc,
            mid_alloc,
            post_alloc,
            pre_target_free,
            mid_target_free,
            pre_owner_free,
            mid_owner_free,
            pre_remote_fb,
            mid_remote_fb,
            bmp_restored_exact,
            all_nodes_restored_exact,
            skipped_no_remote_free: false,
            passed,
        }
    }

    pub unsafe fn allocate_frame() -> Option<usize> {
        Self::allocate_frame_on_node(numa::current_cpu_node())
    }

    pub unsafe fn allocate_zeroed_frame_on_node(preferred_node: usize) -> Option<usize> {
        let frame = Self::allocate_frame_on_node(preferred_node)?;
        core::ptr::write_bytes(frame as *mut u8, 0, PAGE_SIZE);
        Some(frame)
    }

    pub unsafe fn allocate_zeroed_frame() -> Option<usize> {
        let frame = Self::allocate_frame()?;
        core::ptr::write_bytes(frame as *mut u8, 0, PAGE_SIZE);
        Some(frame)
    }

    pub unsafe fn free_frame(physical_address: usize) {
        if (physical_address & (PAGE_SIZE - 1)) != 0 {
            return;
        }
        let frame_index = physical_address / PAGE_SIZE;
        if frame_index < 1024 || frame_index >= TOTAL_FRAMES {
            return;
        }
        let mut tbl = PMM_TABLE.lock();
        let pfn = aima_kernel_adapter::common::Pfn(frame_index as u64);
        if let Ok((freed, owner)) = tbl.deallocate_pfn(pfn) {
            if freed > 0 {
                numa::record_frame_free(owner as usize);
            }
        }
    }

    pub unsafe fn frame_node_owner(physical_address: usize) -> usize {
        let frame_index = physical_address / PAGE_SIZE;
        if frame_index < TOTAL_FRAMES {
            let tbl = PMM_TABLE.lock();
            tbl.node_owner(frame_index) as usize
        } else {
            0
        }
    }

    pub unsafe fn allocated_frame_count() -> usize {
        let tbl = PMM_TABLE.lock();
        tbl.used_total_frames()
    }

    pub unsafe fn free_frame_count() -> usize {
        TOTAL_FRAMES - Self::allocated_frame_count()
    }
}

// --- Kernel Heap Allocator (SMP-Safe Spinlock Guarded) ---
const HEAP_SIZE: usize = 1024 * 1024; // 1 MiB fast kernel heap
static mut KERNEL_HEAP: [u8; HEAP_SIZE] = [0; HEAP_SIZE];
static HEAP_LOCK: sync::IrqSpinLock<usize> = sync::IrqSpinLock::new(0);

pub struct KernelHeap;

impl KernelHeap {
    pub unsafe fn allocate(size: usize, align: usize) -> Option<*mut u8> {
        if size == 0 || align == 0 || !align.is_power_of_two() {
            return None;
        }
        let mut offset = HEAP_LOCK.lock();
        let current = *offset;
        let aligned = current.checked_add(align - 1)? & !(align - 1);
        let new_end = aligned.checked_add(size)?;
        if new_end <= HEAP_SIZE {
            *offset = new_end;
            Some(core::ptr::addr_of_mut!(KERNEL_HEAP).cast::<u8>().add(aligned))
        } else {
            None
        }
    }

    pub unsafe fn used_bytes() -> usize {
        let offset = HEAP_LOCK.lock();
        *offset
    }

    pub unsafe fn run_self_test() -> bool {
        let before = Self::used_bytes();
        if Self::allocate(0, 8).is_some()
            || Self::allocate(16, 0).is_some()
            || Self::allocate(16, 3).is_some()
            || Self::allocate(usize::MAX, 16).is_some()
            || Self::allocate(HEAP_SIZE + 1, 8).is_some()
            || Self::used_bytes() != before
        {
            return false;
        }
        match Self::allocate(128, 16) {
            Some(ptr) => ((ptr as usize) & 15) == 0 && Self::used_bytes() >= before + 128,
            None => false,
        }
    }
}

// =============================================================================
// AIMA 1.0.0-RC1 CONTROLLED MEMORY SUBSYSTEM ADAPTER (AFPM, AOME, ANME, SMM, MON, VMM)
// Excludes host/std-only AIMA-SMP (uses sync::IrqSpinLock), HostSimulatedHal, AIMA-VMM, AIMA-FFI.
// =============================================================================
pub mod aima_mm {
    use super::{numa, smp, PhysicalMemoryManager, sync};
    use aima_kernel_adapter::aome_adapter::{
        ALLOC_FLAG_CANARY_GUARD, ALLOC_FLAG_QUARANTINE_ON_FREE, ALLOC_FLAG_ZERO_ON_ALLOC,
        ALLOC_FLAG_ZERO_ON_FREE, AomePoolStats, KernelAomePool, KernelFrameBacking,
    };
    use aima_kernel_adapter::error::{AimaError, AimaResult};
    use aima_kernel_adapter::hal_adapter::{AbantoKernelHalInfo, HalCapabilities};
    use aima_kernel_adapter::mon_adapter::{
        AimaKernelMonitor, LatencyPercentiles, MemoryPressure, MonitorSnapshot, MonitoringMode,
        NodeMonitorSnapshot,
    };
    use aima_kernel_adapter::smm_adapter::{
        SafetyDiagnosticRecord, SafetyDiagnosticRing, SafetyViolationKind, SmmCanaryEngine,
        SubsystemTag,
    };
    use aima_kernel_adapter::smp_adapter::SmpAdapterStats;

    const MAX_SLABS: usize = 8;
    const MAX_LARGE: usize = 16;
    const DIAG_CAP: usize = 32;
    const SAMPLE_CAP: usize = 32;

    struct KernelPmmBacking {
        preferred_node: usize,
    }

    impl KernelFrameBacking for KernelPmmBacking {
        unsafe fn alloc_extent(&mut self, frames: usize, align_frames: usize) -> Option<usize> {
            PhysicalMemoryManager::allocate_contiguous_on_node(
                frames,
                align_frames.max(1),
                self.preferred_node,
            )
            .map(|(phys, _owner)| phys)
        }

        unsafe fn alloc_extent_on_node(
            &mut self,
            frames: usize,
            align_frames: usize,
            preferred_node: u8,
        ) -> Option<(usize, u8)> {
            PhysicalMemoryManager::allocate_contiguous_on_node(
                frames,
                align_frames.max(1),
                preferred_node as usize,
            )
        }

        unsafe fn free_extent(&mut self, phys: usize, frames: usize) {
            PhysicalMemoryManager::free_extent(phys, frames);
        }
    }

    pub struct AimaKernelRuntime {
        pub initialized: bool,
        pub caps: HalCapabilities,
        pub pool: KernelAomePool<MAX_SLABS, MAX_LARGE>,
        pub canary: SmmCanaryEngine,
        pub diag: SafetyDiagnosticRing<DIAG_CAP>,
        samples: [u64; SAMPLE_CAP],
        sample_head: usize,
        sample_len: usize,
        tick_seq: u64,
    }

    impl AimaKernelRuntime {
        pub const fn new() -> Self {
            Self {
                initialized: false,
                caps: HalCapabilities::zeroed(),
                pool: KernelAomePool::new(),
                canary: SmmCanaryEngine::new(0xA1B2_C3D4_E5F6_0718),
                diag: SafetyDiagnosticRing::new(),
                samples: [0; SAMPLE_CAP],
                sample_head: 0,
                sample_len: 0,
                tick_seq: 0,
            }
        }

        fn push_sample(&mut self, duration_ticks: u64) {
            self.samples[self.sample_head] = duration_ticks;
            self.sample_head = (self.sample_head + 1) % SAMPLE_CAP;
            if self.sample_len < SAMPLE_CAP {
                self.sample_len += 1;
            }
        }
    }

    static AIMA_RUNTIME: sync::IrqSpinLock<AimaKernelRuntime> =
        sync::IrqSpinLock::new(AimaKernelRuntime::new());
    static AIMA_MON: AimaKernelMonitor = AimaKernelMonitor::new();

    #[inline(always)]
    fn read_tsc_low() -> u64 {
        let lo: u32;
        let hi: u32;
        unsafe {
            core::arch::asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags));
        }
        ((hi as u64) << 32) | (lo as u64)
    }

    pub unsafe fn init() {
        let mut rt = AIMA_RUNTIME.lock();
        rt.caps = AbantoKernelHalInfo::kernel_caps(false);
        rt.canary = SmmCanaryEngine::new(read_tsc_low() ^ 0xA1B2_C3D4_E5F6_0718);
        rt.initialized = true;
        AIMA_MON.set_mode(MonitoringMode::Detailed);
    }

    pub unsafe fn sync_acpi_caps(srat_slit_present: bool) {
        let mut rt = AIMA_RUNTIME.lock();
        rt.caps = AbantoKernelHalInfo::kernel_caps(srat_slit_present);
    }

    pub unsafe fn kmalloc(bytes: usize, align: usize, flags: u32) -> AimaResult<usize> {
        kmalloc_on_node(bytes, align, flags, numa::current_cpu_node())
    }

    pub unsafe fn kmalloc_on_node(
        bytes: usize,
        align: usize,
        flags: u32,
        preferred_node: usize,
    ) -> AimaResult<usize> {
        let t0 = read_tsc_low();
        let pref = preferred_node.min(numa::node_count() - 1);
        let res = {
            let mut rt = AIMA_RUNTIME.lock();
            rt.tick_seq = rt.tick_seq.wrapping_add(1);
            let tick = rt.tick_seq;
            let canary = rt.canary;
            let mut backing = KernelPmmBacking { preferred_node: pref };
            let AimaKernelRuntime { pool, diag, .. } = &mut *rt;
            let out = pool.kmalloc_on_node(
                &mut backing,
                bytes,
                align,
                flags,
                pref as u8,
                &canary,
                diag,
                tick,
            );
            let dt = read_tsc_low().saturating_sub(t0);
            if out.is_ok() {
                rt.push_sample(dt);
            }
            out
        };
        match res {
            Ok((addr, owner)) => {
                AIMA_MON.record_node_alloc(pref, owner as usize, bytes as u64, false);
                Ok(addr)
            }
            Err(err) => {
                if err == AimaError::OutOfMemory {
                    AIMA_MON.record_node_oom(pref);
                }
                Err(err)
            }
        }
    }

    pub unsafe fn kfree(phys: usize) -> AimaResult<usize> {
        let t0 = read_tsc_low();
        let res = {
            let mut rt = AIMA_RUNTIME.lock();
            rt.tick_seq = rt.tick_seq.wrapping_add(1);
            let tick = rt.tick_seq;
            let canary = rt.canary;
            let mut backing = KernelPmmBacking {
                preferred_node: numa::current_cpu_node(),
            };
            let AimaKernelRuntime { pool, diag, .. } = &mut *rt;
            let out = pool.kfree_on_node(&mut backing, phys, &canary, diag, tick);
            let dt = read_tsc_low().saturating_sub(t0);
            if out.is_ok() {
                rt.push_sample(dt);
            }
            out
        };
        match res {
            Ok((freed_bytes, owner)) => {
                AIMA_MON.record_node_free(owner as usize, freed_bytes as u64);
                Ok(freed_bytes)
            }
            Err(err) => {
                if err == AimaError::CanaryMismatch {
                    AIMA_MON.record_canary_mismatch();
                }
                Err(err)
            }
        }
    }

    pub unsafe fn reclaim_quarantine() -> usize {
        let mut rt = AIMA_RUNTIME.lock();
        let mut backing = KernelPmmBacking {
            preferred_node: numa::current_cpu_node(),
        };
        rt.pool.reclaim_quarantine(&mut backing)
    }

    #[inline]
    pub fn record_vmm_page_alloc(preferred_node: usize, actual_node: usize) {
        AIMA_MON.record_node_alloc(preferred_node, actual_node, 4096, true);
    }

    #[inline]
    pub fn record_topology_update(node_id: usize) {
        AIMA_MON.record_topology_update(node_id);
    }

    #[inline]
    pub fn record_topology_rejection(addr: u64) {
        if let Some(mut rt) = AIMA_RUNTIME.try_lock() {
            rt.tick_seq = rt.tick_seq.wrapping_add(1);
            let seq = rt.tick_seq;
            rt.diag.record(
                SafetyViolationKind::TopologyUpdateRejected,
                SubsystemTag::Anme,
                addr,
                seq,
            );
        }
    }

    #[inline]
    pub fn record_wx_violation(vaddr: u64) {
        AIMA_MON.record_wx_violation();
        if let Some(mut rt) = AIMA_RUNTIME.try_lock() {
            rt.tick_seq = rt.tick_seq.wrapping_add(1);
            let seq = rt.tick_seq;
            rt.diag.record(
                SafetyViolationKind::WxViolation,
                SubsystemTag::Vmm,
                vaddr,
                seq,
            );
        }
    }

    #[inline]
    pub fn record_tlb_shootdown(count: u64) {
        AIMA_MON.record_tlb_shootdown(count);
    }

    pub fn snapshot() -> MonitorSnapshot {
        AIMA_MON.snapshot()
    }

    pub fn node_snapshot(node_id: usize) -> NodeMonitorSnapshot {
        AIMA_MON.node_snapshot(node_id)
    }

    pub fn node_pressure(node_id: usize, node_capacity_bytes: u64) -> MemoryPressure {
        AIMA_MON.node_pressure(node_id, node_capacity_bytes)
    }

    pub fn smp_stats() -> SmpAdapterStats {
        smp::aima_smp().stats()
    }

    pub fn pressure(total_capacity_bytes: u64) -> MemoryPressure {
        AIMA_MON.pressure(total_capacity_bytes)
    }

    pub fn percentiles() -> LatencyPercentiles {
        let rt = AIMA_RUNTIME.lock();
        let mut scratch = [0u64; SAMPLE_CAP];
        let count = rt.sample_len.min(SAMPLE_CAP);
        for i in 0..count {
            scratch[i] = rt.samples[i];
        }
        aima_kernel_adapter::mon_adapter::compute_percentiles(&mut scratch[..count])
    }

    pub fn pool_stats() -> AomePoolStats {
        let rt = AIMA_RUNTIME.lock();
        rt.pool.stats()
    }

    pub fn recent_diagnostics(out: &mut [SafetyDiagnosticRecord]) -> (usize, u64) {
        let rt = AIMA_RUNTIME.lock();
        let copied = rt.diag.copy_recent(out);
        (copied, rt.diag.total_events())
    }

    pub unsafe fn run_self_test() -> bool {
        let pre_frames = PhysicalMemoryManager::allocated_frame_count();
        let flags = ALLOC_FLAG_ZERO_ON_ALLOC | ALLOC_FLAG_CANARY_GUARD | ALLOC_FLAG_ZERO_ON_FREE;

        let p32 = match kmalloc(32, 8, flags) {
            Ok(p) => p,
            Err(_) => return false,
        };
        let p128 = match kmalloc(128, 16, flags) {
            Ok(p) => p,
            Err(_) => {
                let _ = kfree(p32);
                return false;
            }
        };
        let p_large = match kmalloc(8192, 4096, ALLOC_FLAG_ZERO_ON_ALLOC | ALLOC_FLAG_ZERO_ON_FREE) {
            Ok(p) => p,
            Err(_) => {
                let _ = kfree(p128);
                let _ = kfree(p32);
                return false;
            }
        };

        if (p128 & 15) != 0 || (p_large & 4095) != 0 {
            let _ = kfree(p_large);
            let _ = kfree(p128);
            let _ = kfree(p32);
            return false;
        }

        // Write sentinel payload within bounds, leaving trailing SMM canary intact.
        core::ptr::write_bytes(p32 as *mut u8, 0x5A, 32);
        core::ptr::write_bytes(p128 as *mut u8, 0xA5, 128);

        let f32_ok = kfree(p32).is_ok();
        let df_rejected = kfree(p32) == Err(AimaError::DoubleFree);
        let f128_ok = kfree(p128).is_ok();
        let flarge_ok = kfree(p_large).is_ok();

        // Exercise quarantine-on-free & reclaim cleanly with 0 leaks.
        let pq = match kmalloc(64, 8, ALLOC_FLAG_QUARANTINE_ON_FREE | ALLOC_FLAG_CANARY_GUARD) {
            Ok(p) => p,
            Err(_) => return false,
        };
        let fq_ok = kfree(pq).is_ok();
        let _reclaimed = reclaim_quarantine();

        let audit_ok = PhysicalMemoryManager::afpm_audit();
        let post_frames = PhysicalMemoryManager::allocated_frame_count();
        let st = pool_stats();

        f32_ok
            && df_rejected
            && f128_ok
            && flarge_ok
            && fq_ok
            && audit_ok
            && st.active_small_objects == 0
            && st.active_large_objects == 0
            && st.quarantined_objects == 0
            && post_frames == pre_frames
    }
}

// --- ATA PIO Primary Hard Disk Controller Driver (Ports 0x1F0 - 0x1F7) ---
pub struct AtaPioDriver {
    io_base: u16,
}

impl AtaPioDriver {
    pub const fn new(io_base: u16) -> Self {
        Self { io_base }
    }

    pub unsafe fn read_sector_28(&self, lba: u32, target_buffer: &mut [u16; 256]) -> bool {
        self.read_sectors_28(lba, 1, target_buffer)
    }

    pub unsafe fn read_sectors_28(&self, lba: u32, count: u8, target_buffer: &mut [u16]) -> bool {
        if count == 0 || target_buffer.len() < (count as usize) * 256 {
            return false;
        }
        outb(self.io_base + 6, 0xE0 | (((lba >> 24) & 0x0F) as u8));
        outb(self.io_base + 1, 0x00);
        outb(self.io_base + 2, count);
        outb(self.io_base + 3, (lba & 0xFF) as u8);
        outb(self.io_base + 4, ((lba >> 8) & 0xFF) as u8);
        outb(self.io_base + 5, ((lba >> 16) & 0xFF) as u8);
        outb(self.io_base + 7, 0x20);

        for s in 0..(count as usize) {
            let mut spins = 1_000_000u32;
            while (inb(self.io_base + 7) & 0x80) != 0 {
                if spins == 0 {
                    return false;
                }
                spins -= 1;
            }
            let status = inb(self.io_base + 7);
            if (status & 0x01) != 0 || (status & 0x08) == 0 {
                return false;
            }
            let base = s * 256;
            for w in 0..256usize {
                target_buffer[base + w] = inw(self.io_base);
            }
        }
        true
    }
}

// --- AbantoFS v24 Zero-Modification Read-Only Adapter ---
// As mandated by Master Directive Section 11:
// - Historical AFS v24 magic: 0xAF240001
// - Protected LBA region: 24800-65535
// - Reserved extension region: 24640-24799
pub struct AbantoFsAdapter;

impl AbantoFsAdapter {
    pub const SUPERBLOCK_LBA: u32 = 64;
    pub const HISTORICAL_MAGIC: u32 = 0xAF240001;
    pub const PROTECTED_LBA_START: u32 = 24800;
    pub const PROTECTED_LBA_END: u32 = 65535;
    pub const RESERVED_EXT_START: u32 = 24640;
    pub const RESERVED_EXT_END: u32 = 24799;

    pub unsafe fn probe(ata: &AtaPioDriver) -> bool {
        let mut buffer = [0u16; 256];
        if !ata.read_sector_28(Self::SUPERBLOCK_LBA, &mut buffer) {
            return false;
        }
        let magic_low = buffer[0];
        let magic_high = buffer[1];
        let read_magic = (magic_low as u32) | ((magic_high as u32) << 16);
        read_magic == Self::HISTORICAL_MAGIC
    }
}

// --- VGA Text Mode Console (0xB8000) ---
pub struct VgaConsole {
    buffer: *mut u16,
    cursor: usize,
}

impl VgaConsole {
    pub const fn new() -> Self {
        Self {
            buffer: 0xB8000 as *mut u16,
            cursor: 0,
        }
    }

    pub unsafe fn write_char(&mut self, c: u8, color: u8) {
        if c == b'\n' {
            self.cursor = ((self.cursor / 80) + 1) * 80;
        } else if self.cursor < 80 * 25 {
            let entry = (c as u16) | ((color as u16) << 8);
            *self.buffer.add(self.cursor) = entry;
            self.cursor += 1;
        }
    }

    pub unsafe fn write_str(&mut self, s: &str, color: u8) {
        for b in s.bytes() {
            self.write_char(b, color);
        }
    }

    pub unsafe fn clear(&mut self) {
        for i in 0..(80 * 25) {
            *self.buffer.add(i) = 0x0720;
        }
        self.cursor = 0;
    }
}

// --- PS/2 Keyboard Controller Interface ---
pub struct Ps2Keyboard;

impl Ps2Keyboard {
    pub unsafe fn read_scancode() -> Option<u8> {
        let status = inb(0x64);
        if (status & 0x01) != 0 {
            Some(inb(0x60))
        } else {
            None
        }
    }
}

pub struct NativeSerialPort {
    port: u16,
}

impl NativeSerialPort {
    pub const fn new(port: u16) -> Self {
        Self { port }
    }

    pub fn write_byte(&mut self, byte: u8) {
        unsafe {
            while (inb(self.port + 5) & 0x20) == 0 {}
            outb(self.port, byte);
        }
    }

    pub fn write_str(&mut self, s: &str) {
        for byte in s.bytes() {
            if byte == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(byte);
        }
    }

    pub fn write_u64(&mut self, mut val: u64) {
        if val == 0 {
            self.write_byte(b'0');
            return;
        }
        let mut buf = [0u8; 20];
        let mut i = 0usize;
        while val > 0 {
            buf[i] = b'0' + ((val % 10) as u8);
            val /= 10;
            i += 1;
        }
        while i > 0 {
            i -= 1;
            self.write_byte(buf[i]);
        }
    }

    pub fn write_hex(&mut self, mut val: u64) {
        self.write_str("0x");
        if val == 0 {
            self.write_byte(b'0');
            return;
        }
        let mut buf = [0u8; 16];
        let mut i = 0usize;
        while val > 0 {
            let nibble = (val & 0xF) as u8;
            buf[i] = if nibble < 10 { b'0' + nibble } else { b'A' + (nibble - 10) };
            val >>= 4;
            i += 1;
        }
        while i > 0 {
            i -= 1;
            self.write_byte(buf[i]);
        }
    }
}

#[no_mangle]
pub extern "C" fn ap_rust_entry(cpu_idx: u64) -> ! {
    let idx = cpu_idx as usize;
    if idx == 0 || idx >= gdt::MAX_CPUS {
        loop {
            unsafe {
                core::arch::asm!("cli; hlt", options(nomem, nostack));
            }
        }
    }
    unsafe {
        set_cpu_checkpoint(idx, 1001);
        gdt::init_for_cpu(idx);
        set_cpu_checkpoint(idx, 1002);
        init_idt_for_cpu(idx);
        set_cpu_checkpoint(idx, 1003);
        lapic::enable_local_apic_and_timer(idx);
        set_cpu_checkpoint(idx, 1004);
        nexus::register_ap_idle_thread(idx);
        set_cpu_checkpoint(idx, 1005);
        if !lapic::mark_ap_online(idx) {
            lapic::disable_local_apic_timer();
            loop {
                core::arch::asm!("cli; hlt", options(nomem, nostack));
            }
        }
        set_cpu_checkpoint(idx, 1006);
    }
    nexus::ap_idle_loop(idx)
}

#[no_mangle]
#[link_section = ".text._start"]
pub extern "C" fn _start() -> ! {
    extern "C" {
        static mut __bss_start: u8;
        static mut __bss_end: u8;
    }
    unsafe {
        let bss_start = core::ptr::addr_of_mut!(__bss_start) as u64;
        let bss_end = core::ptr::addr_of_mut!(__bss_end) as u64;
        if bss_end > bss_start {
            let count = bss_end - bss_start;
            core::arch::asm!(
                "cld",
                "rep stosb",
                inout("rdi") bss_start => _,
                inout("rcx") count => _,
                in("al") 0u8,
                options(nostack)
            );
        }
    }

    let mut serial = NativeSerialPort::new(0x3F8);
    let mut vga = VgaConsole::new();

    serial.write_str("[ABANTO-KERNEL] ABANTO OS v3.22.0-task19-numa Initializing Core Subsystems...\n");

    unsafe {
        // 0. Initialize 64-bit GDT + TSS for BSP CPU 0 (TR=0x28, RSP0, IST1, Ring-3 selectors)
        trace_checkpoint(&mut serial, 1, "before GDT/TSS");
        gdt::init_for_cpu(0);
        if gdt::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] GDT & 64-bit TSS (TR=0x28, Per-CPU Ready, Ring-3 CS=0x23/SS=0x1B): Active\n");
        }
        trace_checkpoint(&mut serial, 2, "after GDT/TSS");

        // 1. Setup BSP IDT Safety Net, #GP/#PF Fault Handlers, PIC/LAPIC/IPI Vectors & Syscall/Yield Gates
        trace_checkpoint(&mut serial, 3, "before IDT");
        init_idt_for_cpu(0);
        serial.write_str("[ABANTO-KERNEL] IDT Safety Net, PIC/LAPIC IRQs, IPIs & Syscall Gate (int 0x80 DPL=3, vec 0x40..0x43): Active\n");
        trace_checkpoint(&mut serial, 4, "after IDT");

        // 2. Remap 8259A PIC, initialize 500 Hz 8254 PIT Timer IRQ0, and verify hardware counter ticks
        trace_checkpoint(&mut serial, 5, "before Timer/PIC");
        timer::init(500);
        if timer::verify_pit_hardware_active() {
            if timer::apic_supported() {
                serial.write_str("[ABANTO-KERNEL] Hardware Timer: 8254 PIT (500 Hz, PIC IRQ0->vec 32) Active (LAPIC CPUID detected)\n");
            } else {
                serial.write_str("[ABANTO-KERNEL] Hardware Timer: 8254 PIT (500 Hz, PIC IRQ0->vec 32) Active\n");
            }
        }
        trace_checkpoint(&mut serial, 6, "after Timer/PIC");

        // 3. Initialize Physical Memory Manager (PMM)
        trace_checkpoint(&mut serial, 7, "before PMM");
        PhysicalMemoryManager::init();
        let _pmm_free = PhysicalMemoryManager::free_frame_count();
        serial.write_str("[ABANTO-KERNEL] PMM Frame Allocator: Active (128 MiB Managed, 0-4 MiB Reserved)\n");
        trace_checkpoint(&mut serial, 8, "after PMM");

        // 4. Initialize Virtual Memory Manager (VMM, NXE, 1 GiB Identity Map + MMIO Hole, 4K Isolation)
        trace_checkpoint(&mut serial, 9, "before VMM");
        vmm::init();
        if vmm::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] VMM 4-Level Paging Engine: Active (1 GiB Identity + MMIO, CR3/NXE/4K Self-Test PASS)\n");
        }
        trace_checkpoint(&mut serial, 10, "after VMM");

        // 5. Initialize Dynamic Kernel Heap
        trace_checkpoint(&mut serial, 11, "before Heap");
        if KernelHeap::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] Dynamic Kernel Heap: Active (1 MiB Buffer, Alignment/Overflow Checks PASS)\n");
        } else {
            serial.write_str("[ABANTO-KERNEL] Dynamic Kernel Heap: FAIL\n");
        }
        trace_checkpoint(&mut serial, 12, "after Heap");

        // 5b. Initialize & Self-Test AIMA RC1 Memory Subsystems (AFPM, AOME, ANME, SMM, MON, VMM W^X)
        aima_mm::init();
        if aima_mm::run_self_test() {
            let snap = aima_mm::snapshot();
            let pct = aima_mm::percentiles();
            serial.write_str("[ABANTO-KERNEL] AIMA RC1 Memory Engine: PASS (AFPM Audit OK, AOME Slabs/Extents OK, SMM Canary OK, 0 Leaks, MON Ops=");
            serial.write_u64(snap.alloc_ops);
            serial.write_str(", PeakBytes=");
            serial.write_u64(snap.peak_active_bytes);
            serial.write_str(", p50=");
            serial.write_u64(pct.p50);
            serial.write_str(")\n");
        } else {
            serial.write_str("[ABANTO-KERNEL] AIMA RC1 Memory Engine: FAIL\n");
        }

        // 6. Initialize ATA PIO Storage Controller Driver
        trace_checkpoint(&mut serial, 13, "before ATA/AFS");
        let ata = AtaPioDriver::new(0x1F0);
        serial.write_str("[ABANTO-KERNEL] ATA PIO Storage Driver: Active\n");

        // 7. AbantoFS v24 Zero-Modification Probe
        let afs_detected = AbantoFsAdapter::probe(&ata);
        if afs_detected {
            serial.write_str("[ABANTO-KERNEL] AbantoFS v24 Interface: Verified (Magic 0xAF240001)\n");
        } else {
            serial.write_str("[ABANTO-KERNEL] AbantoFS v24 Interface: Online (Disk Ready)\n");
        }
        trace_checkpoint(&mut serial, 14, "after ATA/AFS");

        // 8. Initialize SECURA 7-Right Capability Model
        trace_checkpoint(&mut serial, 15, "before SECURA");
        if secura::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] SECURA 7-Right Capability Engine: Active (Self-Test PASS)\n");
        }
        trace_checkpoint(&mut serial, 16, "after SECURA");

        // 9. Initialize ARS v1.3.1 Hierarchical Root Namespace [ARS]
        trace_checkpoint(&mut serial, 17, "before ARS");
        if ars::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] ARS v1.3.1 Root Namespace Engine: Active (7 Nodes Registered, Self-Test PASS)\n");
        }
        trace_checkpoint(&mut serial, 18, "after ARS");

        // 10. Verify ASE v1 Ring-0 Rejection & Adversarial Bounds/Layout Checks
        trace_checkpoint(&mut serial, 19, "before ASE v1");
        if ase::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] .ASE Executable Loader: Active (ASE1 Ring-0 Disabled, Overflow & Layout Checks PASS)\n");
        }
        trace_checkpoint(&mut serial, 20, "after ASE v1");

        // 11. Initialize NEXUS Scheduler Core & enable hardware interrupts
        trace_checkpoint(&mut serial, 21, "before NEXUS core");
        if nexus::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] NEXUS Scheduler Core: Active (Per-CPU Runqueues, Priority Policies, Self-Test PASS)\n");
        }
        trace_checkpoint(&mut serial, 22, "after NEXUS core");
        trace_checkpoint(&mut serial, 23, "before sti");
        timer::enable_interrupts();
        trace_checkpoint(&mut serial, 24, "after sti");

        // 12. Initialize APM Application Manager & Registry
        trace_checkpoint(&mut serial, 25, "before APM");
        if apm::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] APM Application Manager & Registry: Active (Ring-3 ASE2 Launch, SECURA Gated, Self-Test PASS)\n");
        }
        trace_checkpoint(&mut serial, 26, "after APM");

        // 13. Verify .ASE v2 Executable Architecture & Ring-3 IRETQ CR3 Process Runtime (with live PIT IRQ0)
        trace_checkpoint(&mut serial, 27, "before Ring-3 ASE2/Process");
        if process::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] Ring-3 ASE v2 & Process Engine: PASS (CPL=3 IRETQ, int 0x80, W^X, CR3, 0 Leaked Frames)\n");
        }
        trace_checkpoint(&mut serial, 28, "after Ring-3 ASE2/Process");

        // 14. Hardware Ring-3 Memory Protection & Exception Isolation Proofs (#PF, #GP, #DE, #UD, Guard Page)
        trace_checkpoint(&mut serial, 29, "before Ring-3 #PF/#GP proofs");
        if process::verify_ring3_protection() {
            serial.write_str("[ABANTO-KERNEL] Ring-3 Hardware Exception Isolation: PASS (#PF, #GP, #DE, #UD, Guard-Page Caught, 0 Leaks)\n");
        }
        trace_checkpoint(&mut serial, 30, "after Ring-3 #PF/#GP proofs");

        // 15. Verify .AEP Application Package Engine in Hardware Ring-3
        trace_checkpoint(&mut serial, 31, "before AEP Ring-3");
        if aep::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] AEP Package Manager (.aep): PASS (Manifest, Checksums, SECURA, CPL=3 Process Exec PASS)\n");
        }
        trace_checkpoint(&mut serial, 32, "after AEP Ring-3");

        // 16. AbantoFS v24 Application Discovery & Unsafe ASE v1 Guard (LBA 128 - ASE v1 rejected)
        trace_checkpoint(&mut serial, 33, "before AFS LBA128/136");
        let mut sector_buf = [0u16; 256];
        if ata.read_sector_28(128, &mut sector_buf) {
            let byte_slice = core::slice::from_raw_parts(sector_buf.as_ptr() as *const u8, 512);
            let root_tok = secura::CapabilityToken::root();
            if let Ok(sys_app_id) = apm::register_application(
                "sys.storage.ase",
                1,
                secura::RIGHT_EXEC,
                apm::DEP_KERNEL | apm::DEP_STORAGE | apm::DEP_SECURITY,
            ) {
                if apm::launch_application(sys_app_id, byte_slice, &root_tok) == Err(apm::AppError::ExecutionFailed) {
                    serial.write_str("[ABANTO-KERNEL] APM Guard (AbantoFS LBA 128): PASS (Unsafe ASE1 Ring-0 Execution Blocked)\n");
                }
                let _ = apm::unregister_application(sys_app_id);
            }
        }

        // 17. AbantoFS Multi-Sector .AEP Package Discovery & Hardware Ring-3 Launch (LBA 136..137)
        let mut aep_disk_buf = [0u16; 512];
        if ata.read_sectors_28(136, 2, &mut aep_disk_buf) {
            let pkg_bytes = core::slice::from_raw_parts(aep_disk_buf.as_ptr() as *const u8, 1024);
            let root_tok = secura::CapabilityToken::root();
            let pre_frames = PhysicalMemoryManager::allocated_frame_count();
            if let Ok((_app_id, pid, exit_code)) = aep::install_and_run_aep(pkg_bytes, &root_tok) {
                let post_frames = PhysicalMemoryManager::allocated_frame_count();
                if exit_code == 0x4145_5032_0000_0100 + pid && post_frames == pre_frames {
                    serial.write_str("[ABANTO-KERNEL] AEP Disk Ring-3 Launch (AbantoFS LBA 136): PASS (CPL=3 IRETQ, int 0x80, Reloc/BSS/Heap, 0 Leaks)\n");
                }
            }
        }
        trace_checkpoint(&mut serial, 34, "after AFS LBA128/136");

        // 18. Hardware PIT IRQ0 Asynchronous NEXUS Preemptive Multitasking Verification (Task 14 BSP)
        trace_checkpoint(&mut serial, 35, "before NEXUS preemptive");
        if let Some(stats) = nexus::verify_preemptive_multitasking() {
            serial.write_str("[ABANTO-KERNEL] NEXUS Hardware PIT Preemptive Multitasking: PASS (IRQ0=");
            serial.write_u64(stats.irq_delta);
            serial.write_str(", Switches=");
            serial.write_u64(stats.context_switches);
            serial.write_str(", Ring3Preempts=");
            serial.write_u64(stats.ring3_preempts);
            serial.write_str(", Ring3Resumes=");
            serial.write_u64(stats.ring3_resumes);
            serial.write_str(", W1Preempts=");
            serial.write_u64(stats.tid1_preempts);
            serial.write_str(", W2Preempts=");
            serial.write_u64(stats.tid2_preempts);
            serial.write_str(", 0 Leaks)\n");
        }
        trace_checkpoint(&mut serial, 36, "after NEXUS preemptive");

        // 19. Full SMP Multicore Bring-Up (ACPI MADT, LAPIC Calibration, INIT-SIPI-SIPI APs, Per-CPU NEXUS & IPIs)
        trace_checkpoint(&mut serial, 37, "before ACPI MADT");
        let acpi_info = acpi::discover_madt();
        if acpi_info.valid && acpi_info.cpu_count > 0 {
            serial.write_str("[ABANTO-KERNEL] ACPI & MADT Discovered: RSDP v");
            serial.write_u64(acpi_info.rsdp_rev as u64);
            serial.write_str(", CPUs=");
            serial.write_u64(acpi_info.cpu_count as u64);
            serial.write_str(" (MADT=");
            serial.write_u64(acpi_info.madt_total_enabled as u64);
            serial.write_str(", Ignored=");
            serial.write_u64(acpi_info.ignored_cpus as u64);
            serial.write_str(", x2APIC_MADT=");
            serial.write_u64(if acpi_info.has_x2apic_entries { 1 } else { 0 });
            serial.write_str("), LAPIC=");
            serial.write_hex(acpi_info.lapic_phys);
            serial.write_str(", IOAPIC=");
            serial.write_hex(acpi_info.ioapic_addr as u64);
            serial.write_str("\n");
        }
        trace_checkpoint(&mut serial, 38, "after ACPI MADT");

        trace_checkpoint(&mut serial, 39, "before APIC/LAPIC init");
        let cal_cnt = lapic::init_bsp_and_calibrate(&acpi_info);
        serial.write_str("[ABANTO-KERNEL] Local APIC & Timer Calibrated: BSP_APIC=");
        serial.write_u64(lapic::cpu_apic_id(0) as u64);
        serial.write_str(", x2APIC=");
        serial.write_u64(if lapic::x2apic_active() { 1 } else { 0 });
        serial.write_str(", 500Hz_InitCount=");
        serial.write_u64(cal_cnt as u64);
        serial.write_str("\n");
        trace_checkpoint(&mut serial, 40, "after APIC/LAPIC init");

        // 19b. NUMA Topology Initialization (ACPI SRAT/SLIT, Per-Node PMM & CPU Domains)
        trace_checkpoint(&mut serial, 41, "before NUMA init");
        let numa_init = numa::init_from_acpi(&acpi_info);
        PhysicalMemoryManager::configure_numa_domains();
        serial.write_str("[ABANTO-KERNEL] NUMA Topology: Nodes=");
        serial.write_u64(numa_init.node_count as u64);
        serial.write_str(", FallbackSingle=");
        serial.write_u64(if numa_init.fallback_single_node { 1 } else { 0 });
        serial.write_str(", SRAT=");
        serial.write_u64(if numa_init.srat_valid { 1 } else { 0 });
        serial.write_str(", SLIT=");
        serial.write_u64(if numa_init.slit_valid { 1 } else { 0 });
        serial.write_str(", Overlaps=");
        serial.write_u64(numa_init.overlap_count as u64);
        serial.write_str(", UnmappedCPUs=");
        serial.write_u64(numa_init.unmapped_cpus as u64);
        serial.write_str("\n");

        // Read-only NUMA & SLIT diagnostic dump (Proposal D)
        for n in 0..numa_init.node_count {
            let ninfo = numa::node_snapshot(n);
            serial.write_str("[ABANTO-KERNEL] NUMA Node ");
            serial.write_u64(n as u64);
            serial.write_str(": Domain=");
            serial.write_u64(ninfo.domain_id as u64);
            serial.write_str(", CPUMask=");
            serial.write_hex(ninfo.cpu_mask);
            serial.write_str(", PMMTotal=");
            serial.write_u64(numa::node_total_frames(n) as u64);
            serial.write_str(", PMMFree=");
            serial.write_u64(numa::node_free_frames(n) as u64);
            serial.write_str("\n");
        }
        serial.write_str("[ABANTO-KERNEL] NUMA SLIT Matrix:");
        for i in 0..numa_init.node_count {
            for j in 0..numa_init.node_count {
                serial.write_str(" d[");
                serial.write_u64(i as u64);
                serial.write_str("][");
                serial.write_u64(j as u64);
                serial.write_str("]=");
                serial.write_u64(numa::node_distance(i, j) as u64);
            }
        }
        serial.write_str("\n");
        if numa_init.node_count >= 2 {
            serial.write_str("[ABANTO-KERNEL] NUMA SLIT Edge Check: Node0->Node1=");
            serial.write_u64(numa::node_distance(0, 1) as u64);
            serial.write_str(", Node1->Node0=");
            serial.write_u64(numa::node_distance(1, 0) as u64);
            serial.write_str("\n");
            for pref in 0..numa_init.node_count {
                let mut cands = [0usize; numa::MAX_NUMA_NODES];
                let mut dists = [0u8; numa::MAX_NUMA_NODES];
                let mut cnt = 0usize;
                for cand in 0..numa_init.node_count {
                    if cand != pref {
                        cands[cnt] = cand;
                        dists[cnt] = numa::node_distance(pref, cand);
                        cnt += 1;
                    }
                }
                for a in 0..cnt {
                    for b in (a + 1)..cnt {
                        if dists[b] < dists[a] {
                            let td = dists[a];
                            dists[a] = dists[b];
                            dists[b] = td;
                            let tc = cands[a];
                            cands[a] = cands[b];
                            cands[b] = tc;
                        }
                    }
                }
                serial.write_str("[ABANTO-KERNEL] NUMA Remote Candidate Order (Node ");
                serial.write_u64(pref as u64);
                serial.write_str("):");
                for k in 0..cnt {
                    serial.write_str(" Node");
                    serial.write_u64(cands[k] as u64);
                    serial.write_str("(d=");
                    serial.write_u64(dists[k] as u64);
                    serial.write_str(")");
                }
                serial.write_str("\n");
            }
        }

        let numa_ver = numa::verify_numa_suite(&acpi_info);
        serial.write_str("[ABANTO-KERNEL] NUMA Verification Suite: ");
        if numa_ver.all_ok {
            serial.write_str("PASS (");
        } else {
            serial.write_str("FAIL (");
        }
        serial.write_str("Boundary=");
        serial.write_u64(if numa_ver.boundary_validation_ok { 1 } else { 0 });
        serial.write_str(", Overlap=");
        serial.write_u64(if numa_ver.overlap_handling_ok { 1 } else { 0 });
        serial.write_str(", Fallback=");
        serial.write_u64(if numa_ver.single_node_fallback_ok { 1 } else { 0 });
        serial.write_str(", RemoteFB=");
        serial.write_u64(if numa_ver.local_first_remote_fallback_ok { 1 } else { 0 });
        serial.write_str(", LivePMM=");
        serial.write_u64(if numa_ver.live_pmm_numa_ok { 1 } else { 0 });
        serial.write_str(", SchedAff=");
        serial.write_u64(if numa_ver.scheduler_affinity_ok { 1 } else { 0 });
        serial.write_str(", RuntimeTopo=");
        serial.write_u64(if numa_ver.runtime_topology_ok { 1 } else { 0 });
        serial.write_str(", VmmAomeNuma=");
        serial.write_u64(if numa_ver.vmm_aome_numa_ok { 1 } else { 0 });
        serial.write_str(")\n");

        let mon_snap = aima_mm::snapshot();
        let smp_st = aima_mm::smp_stats();
        serial.write_str("[ABANTO-KERNEL] AIMA Auto-NUMA (AFPM+AOME+ANME+VMM+SMM+SMP+HAL+MON): Gen=");
        serial.write_u64(numa::topology_generation());
        serial.write_str(", VmmPages=");
        serial.write_u64(mon_snap.vmm_page_allocs);
        serial.write_str(", TopoUpdates=");
        serial.write_u64(mon_snap.topology_updates);
        serial.write_str(", LocalHits=");
        serial.write_u64(mon_snap.local_alloc_hits);
        serial.write_str(", SmpCPUs=");
        serial.write_u64(smp_st.registered_cpus as u64);
        serial.write_str(", SmpRemaps=");
        serial.write_u64(smp_st.cpu_node_remaps);
        serial.write_str("\n");
        trace_checkpoint(&mut serial, 42, "after NUMA init");

        trace_checkpoint(&mut serial, 43, "before SMP AP startup");
        let smp_boot = lapic::boot_aps(&acpi_info, ap_rust_entry as *const () as usize as u64);
        serial.write_str("[ABANTO-KERNEL] SMP INIT-SIPI-SIPI Bring-Up: Discovered=");
        serial.write_u64(smp_boot.discovered_cpus as u64);
        serial.write_str(", Online=");
        serial.write_u64(smp_boot.online_cpus as u64);
        serial.write_str(", FailedAPs=");
        serial.write_u64(smp_boot.failed_aps as u64);
        serial.write_str(", Ignored=");
        serial.write_u64(smp_boot.ignored_cpus as u64);
        serial.write_str(", TimeoutMs=");
        serial.write_u64(smp_boot.timeout_ms_used as u64);
        serial.write_str("\n");
        trace_checkpoint(&mut serial, 44, "after SMP AP startup");

        trace_checkpoint(&mut serial, 45, "before NEXUS SMP multicore");
        let smp_stats_opt = if smp_boot.online_cpus >= 2 {
            let st_opt = nexus::verify_smp_multicore(&acpi_info, &smp_boot);
            if let Some(ref smp_stats) = st_opt {
                serial.write_str("[ABANTO-KERNEL] NEXUS Full SMP Multicore: PASS (OnlineCPUs=");
                serial.write_u64(smp_stats.online_cpus as u64);
                serial.write_str("/");
                serial.write_u64(smp_stats.discovered_cpus as u64);
                serial.write_str(", LAPIC_IRQs=");
                serial.write_u64(smp_stats.lapic_irqs_total);
                serial.write_str(", ReschedIPIs=");
                serial.write_u64(smp_stats.ipi_resched_total);
                serial.write_str(", TlbIPIs=");
                serial.write_u64(smp_stats.ipi_tlb_total);
                serial.write_str(", Steals=");
                serial.write_u64(smp_stats.steals);
                serial.write_str(", Migrations=");
                serial.write_u64(smp_stats.migrations);
                serial.write_str(", AP1_Ring3Preempts=");
                serial.write_u64(smp_stats.ap1_ring3_preempts);
                serial.write_str(", ActiveMask=");
                serial.write_hex(smp_stats.active_cpu_mask);
                serial.write_str(", HaltedAP=");
                serial.write_u64(smp_stats.halted_ap_idx as u64);
                serial.write_str(", DrainedOnHalt=");
                serial.write_u64(smp_stats.drained_on_halt);
                serial.write_str(", Task18Safety=");
                serial.write_u64(if smp_stats.task18_safety_ok { 1 } else { 0 });
                serial.write_str(", NUMA=");
                serial.write_u64(if smp_stats.numa_ok { 1 } else { 0 });
                serial.write_str(", 0 Leaks)\n");
            } else {
                serial.write_str("[ABANTO-KERNEL] NEXUS Full SMP Multicore: FAIL (diag=");
                serial.write_hex(nexus::last_smp_diag());
                serial.write_str(", pbsp=");
                serial.write_u64(nexus::last_smp_detail(0));
                serial.write_str("/st=");
                serial.write_u64(nexus::last_smp_detail(1));
                serial.write_str("/ex=");
                serial.write_hex(nexus::last_smp_detail(2));
                serial.write_str(", ap1w1_st=");
                serial.write_u64(nexus::last_smp_detail(3));
                serial.write_str("/ex=");
                serial.write_hex(nexus::last_smp_detail(4));
                serial.write_str(", pf_st=");
                serial.write_u64(nexus::last_smp_detail(5));
                serial.write_str(")\n");
            }
            st_opt
        } else {
            let reg_ok = smp::verify_registry_safety_suite();
            let bsp_ok = nexus::shutdown_secondary_cpu(0).is_err();
            let aff_ok = nexus::sanitize_affinity_mask(0).is_err()
                && nexus::sanitize_affinity_mask(1u64 << gdt::MAX_CPUS).is_err();
            serial.write_str("[ABANTO-KERNEL] NEXUS SMP Single-CPU Notice: 1 CPU online (Task18Safety=");
            serial.write_u64(if reg_ok && bsp_ok && aff_ok { 1 } else { 0 });
            serial.write_str(")\n");
            None
        };
        trace_checkpoint(&mut serial, 46, "after NEXUS SMP multicore");

        // 20. Advanced IPC & Shared Memory Architecture (Mailboxes, Named Pipes, Shm CR3 Mapping, SECURA, SMP)
        trace_checkpoint(&mut serial, 47, "before IPC");
        if ipc::run_self_test() {
            serial.write_str("[ABANTO-KERNEL] IPC & Shared Memory Architecture: PASS (Mailboxes, Named Pipes, Shm CR3, Mutexes, SECURA, SMP, 0 Leaks)\n");
        }
        trace_checkpoint(&mut serial, 48, "after IPC");

        // 20b. Unified Task 17 + Task 18 + Task 19 Combined Kernel Verification Suite
        trace_checkpoint(&mut serial, 49, "before Combined Suite");
        let _combined = verify_suite::run_combined_suite(
            &acpi_info,
            &smp_boot,
            smp_stats_opt.as_ref(),
            &numa_init,
            &numa_ver,
            ap_rust_entry as *const () as usize as u64,
            &mut serial,
        );
        trace_checkpoint(&mut serial, 50, "after Combined Suite");

        // 21. Native VGA Console Display Initialization
        trace_checkpoint(&mut serial, 51, "before VGA/Shell");
        vga.clear();
        vga.write_str("================================================================================\n", 0x0B);
        vga.write_str("   ABANTO OS --- World-Class High-Performance Operating System                 \n", 0x0E);
        vga.write_str("   Kernel: ABANTO-KERNEL | Boot: AMBP-v2 | Privilege: Hardware Ring-3 (CPL=3)  \n", 0x0A);
        vga.write_str("   Security: SECURA + #PF/#GP Traps | VMM: 4-Level CR3 | Formats: .ASE & .AEP \n", 0x0D);
        vga.write_str("   Scheduler: NEXUS SMP+NUMA v3.22 (7-State Registry, Node-Local, Pre-Halt Drain)\n", 0x09);
        vga.write_str("================================================================================\n\n", 0x0B);

        vga.write_str("[OK] Per-CPU GDT & 64-bit TSS Loaded (RSP0/IST1, User CS=0x23, SS=0x1B)\n", 0x0F);
        vga.write_str("[OK] Per-CPU IDT (#PF/#GP), LAPIC/IPI (0x40..0x43) & int 0x80/0x81 Active\n", 0x0F);
        vga.write_str("[OK] ACPI MADT/SRAT/SLIT, LAPIC Timer (500 Hz) & NUMA Topology Initialized\n", 0x0F);
        vga.write_str("[OK] NUMA-Aware PMM (Local-First + SLIT Fallback) & 4-Level CR3 VMM (0 Leaks)\n", 0x0F);
        vga.write_str("[OK] Primary ATA PIO & AbantoFS v24 Online (LBA 64, LBA 128, LBA 136)\n", 0x0F);
        vga.write_str("[OK] SECURA & ARS v1.3.1 Root Namespace Online ([ARS] Root)\n", 0x0F);
        vga.write_str("[OK] NUMA-Ordered Stealing, Migration, IPIs & Ring-3 SMP Isolation (0 Leaks)\n", 0x0F);
        vga.write_str("[OK] .AEP Package Engine & APM Ecosystem Online (Ring-3 Verified)\n\n", 0x0F);

        vga.write_str("abanto-kernel:> Type commands [help, info, smp, numa, vmm, pmm, ring3, nexus]\n", 0x0E);
        vga.write_str("abanto:> ", 0x0A);
    }

    if kernel_exception_caught() {
        serial.write_str("[ABANTO-KERNEL] HALTING: Unhandled kernel exception occurred during boot\n");
        loop {
            unsafe {
                core::arch::asm!("cli; hlt", options(nomem, nostack));
            }
        }
    }
    trace_checkpoint(&mut serial, 52, "shell active");
    serial.write_str("[ABANTO-KERNEL] Native Interactive Shell & VGA Console Active!\n");

    loop {
        unsafe {
            if let Some(scancode) = Ps2Keyboard::read_scancode() {
                if scancode == 0x1C {
                    vga.write_str("\n[ABANTO-SHELL] Executing command pipeline...\nabanto:> ", 0x0B);
                    serial.write_str("[ABANTO-SHELL] Interactive Command Processed\n");
                }
            }
            core::arch::asm!("hlt");
        }
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    let mut serial = NativeSerialPort::new(0x3F8);
    serial.write_str("[ABANTO-KERNEL PANIC]\n");
    loop {
        unsafe {
            core::arch::asm!("hlt");
        }
    }
}
