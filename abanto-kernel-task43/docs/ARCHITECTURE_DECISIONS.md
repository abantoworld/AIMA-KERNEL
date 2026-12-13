# Architecture Decisions: ABANTO OS

### ADR-001 through ADR-016
- Retained all prior ADRs from the Core OS, Ring-3 (`CPL=3`), 500 Hz PIT/LAPIC preemption, SMP multicore (`v3.18.0`), and IPC/Shared Memory (`v3.19.0`) baselines.

### ADR-017: Unified xAPIC / x2APIC Abstraction, MADT Type 9 & I/O APIC Verification (Task 17)
- **Decision:** Provide unified `lapic` register accessors supporting both Legacy xAPIC MMIO (`0xFEE0_0000`) and MSR-based x2APIC (`IA32_APIC_BASE` `0x1B` bits 10/11, MSR `0x800..0x83F`) selected via CPUID `select_apic_mode_for_hw()`, guarding `REG_DFR`/`REG_LDR`/`REG_ICR_HI` against x2APIC `#GP` faults and validating I/O APIC (`0xFEC0_0000`) IRQ0..15 redirections alongside ACPI MADT Type 0/1/5/9 entries.
- **Rationale:** Enables deterministic operation on both Legacy xAPIC QEMU TCG machines and x2APIC hosts without runtime traps or feature loss.

### ADR-018: Seven-State SMP Lifecycle, 32-bit APIC ID Registry, `u64` Affinity & Pre-Halt Drain (Task 18)
- **Decision:** Separate SMP CPU topology/state (`pub mod smp`) from scheduler runqueue mechanics (`pub mod nexus`) using a lock-free `CpuDescriptor` array supporting 7 lifecycle states (`Discovered`, `Booting`, `OnlineIdle`, `OnlineRunning`, `Stopping`, `Offline`, `Failed`), `u32` APIC IDs (`>255` and x2APIC MADT Type 9), `u64` affinity masks, and ordered `Online -> Stopping -> Detach -> Drain Threads -> IPI_VECTOR_HALT -> Offline` shutdown with strict BSP (`cpu_idx == 0`) protection.
- **Rationale:** Prevents scheduler deadlocks, use-after-halt orphaned threads, APIC ID truncation (`u8`), and late-AP races while staying zero-heap and `no_std`.

### ADR-019: ACPI SRAT/SLIT Sanitization, Local-First NUMA PMM & Distance-Ordered Scheduling (Task 19)
- **Decision:** Introduce `pub mod numa` between `acpi`/`smp` and `PhysicalMemoryManager`/`nexus`, storing sanitized proximity domains, trimmed memory ranges, and SLIT distances in static arrays with lock-free atomic read accessors. Wire `PhysicalMemoryManager` to allocate local-node frames first and fall back to remote nodes sorted ascending by SLIT distance, and wire `nexus` work-stealing and pre-halt drain to prefer same-node and lowest-distance peers while strictly honoring `u64` CPU affinity masks.
- **Rationale:** Guarantees zero-deadlock lock-free NUMA queries inside `RUNQUEUES` IRQ spinlocks, keeps `kernel.bin` flat binary size safely under the 168 KiB (336-sector) AMBP-v2 limit (`.bss` arrays add 0 bytes to `kernel.bin`), and provides deterministic single-node fallback on UMA or malformed-ACPI hardware.
