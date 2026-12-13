# ABANTO OS — Unified Dashboard Navigation & Page Inventory (Tasks 17 + 18 + 19)

| Route / Tab ID | Task Scope | Page Title | Key Sections & Linked Reports |
|---|---|---|---|
| `#apic` (`apic`) | **Task 17 (Restored)** | Task 17 APIC Studio | Legacy xAPIC (`0xFEE0_0000`), x2APIC MSR (`0x1B`, `0x800..0x83F`, `#GP` guard), MADT Type 0/1/5/9 & I/O APIC IRQ 0..15 -> 32..47, `APIC_ARCHITECTURE.md`, `APIC_VERIFICATION.md` |
| `#smp` (`smp`) | **Task 18 (Restored & Preserved)** | Task 18 SMP Studio | 7-State `CpuLifecycleState`, `INIT-SIPI-SIPI` (`0x8000`) & `recover_failed_cpu`/`retry_failed_ap`, Per-CPU GDT/TSS/IST1/Boot Stacks (`TR=0x28`), IPI (`0x41..0x43`) & TLB shootdown, NEXUS `u64` affinity & pre-halt drain, `SMP_ARCHITECTURE.md`, `SMP_VERIFICATION.md`, `SMP_VERIFICATION_REPORT.md` |
| `#numa` (`numa`) | **Task 19 (Integrated)** | Task 19 NUMA Studio | ACPI `SRAT` (Type 0/1/2) & `SLIT` matrix, sparse domain indexing (`[0,2]`), single-node fallback, NUMA-aware PMM (`FRAME_NODE_OWNER`, local-first + SLIT remote fallback), NEXUS NUMA steal/drain, 336-sector (`172,032B`) Bootloader + Stage 2 Stack Fix (`SS=0, SP=0x7C00`) + `IST1` Exception Register Dump & `[TRACE]`, `NUMA_ARCHITECTURE.md`, `NUMA_VERIFICATION.md` |
| `#architecture` (`architecture`) | **Unified 17+18+19** | Architecture & 15-Check Matrix | All Core OS subsystems + Combined 15-Item Verification Matrix (`#1..#15`) + honest Container vs Host status (`NOT RUN` for Rust/QEMU) |
| `#terminal` (`terminal`) | **Core + 17/18/19** | Serial UART (0x3F8) | COM1 boot & `[TRACE]` logs + interactive `help`, `info`, `apic`, `smp`, `numa`, `trace`, `vmm`, `pmm`, `nexus`, `secura`, `audit` |
| `#docs` (`docs`) | **All Continuity & Docs** | Continuity & Docs | Complete searchable/filterable viewer for all 23 `continuity/` & 33 `docs/` files |
| `#apps` (`apps`) | **Runtime & Generators** | .ASE/.AEP & Generators | Ring-3 `.AEP`/`.ASE` v2 loader + Authoritative Generator lineage (`abanto-os.py` `94ca2711...`, `abanto-os-task18.py` `e129d735...`, `abanto-os-task19.py`) |
