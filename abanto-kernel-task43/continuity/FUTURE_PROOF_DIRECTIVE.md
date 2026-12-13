# ABANTO OS — FUTURE-PROOF ARCHITECTURE DIRECTIVE COMPLIANCE

1. **Original Architecture:** Independent bootloaders, kernel, VMM, SMP + NUMA multicore runtime, scheduler, executable architecture, security model, and application manager.
2. **Resource Efficiency:** Ultra-low RAM (static TCB/PCB/app descriptor tables, zero-leak VMM frame tracking, 8-CPU / 8-node static arrays) and minimal cross-node memory/CPU overhead.
3. **Preemptive SMP + NUMA Multitasking:** NEXUS Scheduler operational across up to 8 SMP cores and 8 NUMA domains with per-CPU LAPIC timer preemption (`0x40`), `u64` + NUMA-node affinity enforcement, SLIT-ordered cross-core work stealing, safe scheduler detachment, NUMA-local pre-halt thread migration, and process-isolated `CR3`.
4. **Modular Subsystems:** Clean Rust module boundaries (`sync`, `acpi`, `smp`, `lapic`, `numa`, `vmm`, `secura`, `ars`, `nexus`, `ase`, `process`, `apm`, `aep`, `ipc`).
5. **Versioned Interfaces:** AMBP-v2 (`0x00020000`), ASE v1 (`ASE1`) & ASE v2 (`ASE2`), AEP v1 (`AEP1`).
6. **Backward Compatibility:** Preserved via AbantoFS v24 adapters (`0xAF240001`), LBA 128 ASE v1 execution, clean `-smp 1` LAPIC fallback, and automatic single-node NUMA fallback when ACPI `SRAT`/`SLIT` tables are absent or malformed.
7. **Single Generator (Task 19 Branch):** Maintained via `abanto-os-task19.py` (forked from authoritative Task 18 `abanto-os-task18.py`).
