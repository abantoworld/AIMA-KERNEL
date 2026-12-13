# AI Handover Brief: ABANTO OS (Tasks 17+18+19 Unified)

### Onboarding Summary
- Operating system: **ABANTO OS** (`v3.22.0-task19-numa`)
- Kernel: **ABANTO-KERNEL** (`MAX_CPUS = 8`, `MAX_NUMA_NODES = 8`)
- Authoritative Generator (Task 19 Branch): **`abanto-os-task19.py`** -> generates `abanto-os-task19/`
- Frozen Task 17 Baseline: **`abanto-os.py`** (`v3.20.0-task17-apic`, SHA-256 `94ca27111d35b5f703a3b3f7301a48d26948f5a862ffc66f1cafdbaef3ffe4e8`) — READ-ONLY!
- Task 18 Baseline: **`abanto-os-task18.py`** (`v3.21.0-task18-smp`, SHA-256 `e129d73513d976d6213b167684dd118e1d5fbeb9032805404573e7ff3cf18a43`) — READ-ONLY!

### Preserved Baselines & Multi-Task Continuity:
- **Task 17 (`v3.20.0-task17-apic`):** Legacy xAPIC (`0xFEE0_0000`), x2APIC MSR (`0x1B` bits 10/11, `0x800..0x83F`, `#GP` guards), CPUID `ApicMode`, 32-bit APIC IDs, ACPI MADT Type 0/1/5/9, I/O APIC redirection readback, ESR validation.
- **Task 18 (`v3.21.0-task18-smp`):** 7-state `CpuLifecycleState`, dynamic `CPU_REGISTRY`, `recover_failed_cpu` / `retry_failed_ap`, late-AP rejection, Per-CPU `GDT`/`TSS`/`IDT`/Stacks, IPI (`0x41..0x43`) & TLB shootdown, NEXUS `u64` affinity & pre-halt drain.
- **Task 19 (`v3.22.0-task19-numa`):** ACPI `SRAT` (Type 0/1/2) & `SLIT` parsing, sparse proximity domains, NUMA-aware PMM, NEXUS distance-ordered stealing/drain, Stage 2 stack fix (`SS=0, SP=0x7C00`), `IST1` full exception register dump, `[TRACE]` checkpoints.

### Crucial Constraints:
1. NEVER edit generated files directly; edit `abanto-os-task19.py` and run `python3 abanto-os-task19.py` (and `--sync-web` to sync the Studio dashboard registry).
2. Verify `kernel.bin <= 172,032` bytes (`336 * 512`, enforced in `xtask`) matching AMBP-v2 3×112-sector Stage 1 / Stage 2 window (`LBA 256..591`).
3. Run `cargo xtask build && cargo xtask audit` followed by QEMU `-smp 1/2/4/8` and multi-node `-numa` tests in an environment with `cargo`, `rustc`, `nasm`, `objcopy`, and `qemu-system-x86_64`.
4. Never fabricate PASS results for unexecuted builds or QEMU runs.
