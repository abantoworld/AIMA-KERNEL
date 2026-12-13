# ABANTO OS — Advanced APIC Architecture (Task 17 & Integrated Tasks 18–19)

## 1. Architectural Scope & Subsystems
ABANTO OS provides a unified, fail-safe Local APIC and I/O APIC subsystem designed for scalable x86_64 SMP systems:
1. **CPUID Detection & Mode Selection (`lapic::select_apic_mode_for_hw`):**
   - Evaluates CPUID `0x01` EDX[9] (APIC on-chip) and ECX[21] (x2APIC).
   - Maps modes to `ApicMode`: `Disabled = 0`, `LegacyXapic = 1`, `X2Apic = 2`.
   - In uniprocessor or non-APIC hardware, gracefully falls back without panicking.
2. **Legacy xAPIC Subsystem (`lapic`):**
   - Physical MMIO mapping at `0xFEE0_0000` (mapped uncached in VMM Huge Page hole).
   - Spurious Interrupt Vector Register (`SVR = 0x1FF`): enables APIC software bit and sets vector `0xFF`.
   - Task Priority Register (`TPR = 0`): unmasks all interrupt priority classes.
   - Timer Calibration: 8254 PIT Channel 2 hardware delay loop calibrates periodic LAPIC timer to 500 Hz (`LAPIC_TIMER_VEC = 0x40`, divider 16 / `0x03`).
   - Error Status Register: `clear_and_read_esr()` clears backlogged errors before reading live APIC status.
3. **x2APIC Subsystem (MSR-Based):**
   - Activated via `IA32_APIC_BASE_MSR` (`0x1B`) bits 10 and 11 (`0xC00`).
   - MSR access range `0x800..0x83F` (`MSR = 0x800 + (reg >> 4)`).
   - ICR writes write a single 64-bit value to MSR `0x830` (destination in high 32 bits, command in low 32 bits).
   - Hardware `#GP` Protection: `read_reg` returns 0 for `REG_DFR` and `REG_ICR_HI`; `write_reg` silently ignores writes to `REG_DFR`, `REG_LDR` (read-only in x2APIC), and `REG_ICR_HI`.
4. **32-Bit APIC ID & Overflow Guard:**
   - Supports 32-bit APIC IDs up to `0xFFFF_FFFF` in `smp::CpuDescriptor`.
   - In legacy xAPIC mode, `send_raw_ipi` validates target APIC ID `<= 255` to prevent ICR destination truncation overflow.
5. **ACPI MADT Parser (`acpi::parse_madt_slice` & `acpi::parse_madt_into`):**
   - Discovers and validates ACPI `APIC` (MADT) table via 8-bit checksum and length bounds.
   - Parses Type 0 (Processor Local APIC, 8-bit ID widened to `u32`), Type 1 (I/O APIC MMIO `0xFEC0_0000`), Type 5 (64-bit LAPIC address override), and Type 9 (Processor Local x2APIC, 32-bit ID).
6. **I/O APIC Redirection Validation (`lapic::ioapic_verify_redirections`):**
   - Inspects I/O APIC ID, version, and maximum redirection entry count.
   - Verifies hardware remapping of IRQ0..15 to IDT vectors 32..47.
