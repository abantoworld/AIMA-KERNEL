# Changelog: ABANTO OS

## [v3.22.0-task19-numa] - 2026-12-11
### Added & Unified (Tasks 17 + 18 + 19 Full Integration)
- **Task 17 Restored & Hardened:**
  - Added `ApicMode` enum (`Disabled`, `LegacyXapic`, `X2Apic`) and `lapic::select_apic_mode_for_hw()`.
  - Added x2APIC MSR `#GP` prevention in `read_reg` and `write_reg` (protecting `REG_DFR`, `REG_LDR`, `REG_ICR_HI`).
  - Added fixed-delivery IPI vector validation (< 0x10 rejected) and >255 APIC ID overflow protection in legacy xAPIC mode.
  - Implemented standalone `acpi::parse_madt_slice` and `acpi::parse_madt_into` validating Type 0, 1, 5, and 9 entries.
  - Implemented `lapic::ioapic_read_reg` and `lapic::ioapic_verify_redirections` validating hardware IRQ0..15 -> 32..47 mapping.
  - Implemented `lapic::clear_and_read_esr()` error checking.
- **Task 18 Restored & Hardened:**
  - Implemented 7-state `CpuLifecycleState` (`Discovered`, `Booting`, `OnlineIdle`, `OnlineRunning`, `Stopping`, `Offline`, `Failed`).
  - Added BSP recovery and shutdown protection (`SMP_BSP_PROTECTED`).
  - Added `smp::recover_failed_cpu(cpu_idx)` (`Failed -> Discovered`) and `lapic::retry_failed_ap(cpu_idx, entry)`.
  - Added late-AP registration rejection in `lapic::mark_ap_online()`.
  - Added `gdt::verify_per_cpu_tables()` validating GDT descriptors, TSS RSP0/IST1, and stack exclusivity across all 8 cores.
  - Added unit test `smp::verify_7state_and_32bit_apic_scratch()` and expanded `verify_registry_safety_suite()`.
- **Task 19 NUMA Enhancements:**
  - Fixed SLIT proximity-domain indexing for sparse/non-contiguous domains (`[0,2]`, `[1,3]`).
  - Hardened `free_frame()` to reject unaligned addresses and frames `0..1023`.
  - Implemented local-first allocation, SLIT-ordered remote fallback, and atomic `NODE_REMOTE_FALLBACKS` counters.
- **Combined 15-Item Verification Suite:**
  - Implemented `verify_suite::run_combined_suite()` covering all 15 Task 17, 18, and 19 criteria with explicit status classification (`HW-PASS`, `SYNTH-PASS`, `HW-FALLBACK`, `UP-SKIP`, `FAIL`), zero-leak enforcement, and `KERNEL_EXCEPTION_CAUGHT` check.
- **Bootloader Stack & Kernel Exception Diagnostics Hardening:**
  - Fixed Stage 2 real-mode stack overlap in `boot/stage2.asm` (`SS=0x1000, SP=0xFFFE` -> `SS=0x0000, SP=0x7C00`) so BIOS `int 10h` calls cannot overwrite `kernel.bin` loaded at `0x10200..0x3A200`.
  - Upgraded `kernel/src/main.rs` IDT vectors `0..31` + unknown fallback onto dedicated `IST1` stacks with full `ExceptionFrame` COM1 register/CR2/CR3/RSP/stack dump, re-entrancy guard (`EXC_IN_PROGRESS`), and subsystem `[TRACE]` checkpoints (`1..52`, `251..256`, `271..275`, `1001..1006`).

## [v3.21.0-task18-smp] - 2026-12-11
- Task 18 Advanced SMP Lifecycle & CPU Scalability baseline on `abanto-os-task18.py`.

## [v3.20.0-task17-apic] - 2026-12-11
- Frozen Task 17 baseline on `abanto-os.py` (`94ca27111d35b5f703a3b3f7301a48d26948f5a862ffc66f1cafdbaef3ffe4e8`).
