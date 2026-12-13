# ABANTO OS — FINAL MASTER INSTRUCTION & ARCHITECTURAL DIRECTIVE

## 1. Authoritative Generator Invariant (Task 19 Branch)
All permanent changes to ABANTO OS Task 19 (`v3.22.0-task19-numa`) MUST originate from `abanto-os-task19.py`. Never patch generated files under `abanto-os-task19/` directly, and never modify the frozen Task 17 files or Task 18 `abanto-os-task18.py`.

## 2. Kernel Naming & Core Architecture
- Operating System: `ABANTO OS`
- Kernel: `ABANTO-KERNEL` (`v3.22.0-task19-numa`)
- Boot Protocol: `AMBP-v2` (MBR Stage 1 + 64-bit Long Mode Stage 2, 336-sector / 168 KiB kernel window `LBA 256..591`)
- SMP Multicore & NUMA Topology: `ACPI RSDP/RSDT/XSDT + MADT (Type 0 & Type 9) + SRAT (Type 0/1/2) + SLIT`, `smp` 7-state `CpuLifecycleState`, `numa` per-node CPU/memory registry (`MAX_NUMA_NODES = 8`, single-node fallback), `xAPIC/x2APIC` unified interface, `INIT-SIPI-SIPI` (`0x8000`) with ICR polling & recovery, Per-CPU `GDT`/`TSS`/`IDT`/Stacks (`MAX_CPUS = 8`), Per-CPU `LAPIC` 500 Hz Timer (`0x40`), `IPI` (`0x41..0x43`)
- Memory: `PMM` (NUMA-aware 128 MiB Bitmap, local-first + SLIT-ordered remote fallback, `IrqSpinLock`) + `VMM` (4-Level Paging, 1 GiB Identity + MMIO hole, Per-Process `CR3`, `W^X`, `IA32_EFER.NXE`)
- Storage: `AbantoFS (AFS) v24` (Magic `0xAF240001`, Protected LBA `24800-65535`)
- Namespace: `ARS v1.3.1` (Canonical root `[ARS]`)
- Executable Architecture: `.ASE` (v1 `ASE1` & v2 `ASE2`) + `.AEP` (`AEP1`)
- Security: `SECURA 7-Right Capability Model`
- Scheduler & Runtime: `NEXUS SMP+NUMA Scheduler` (Per-CPU Runqueues, `u64` + NUMA-node affinity, SLIT-ordered Work Stealing & Migration, Scheduler Detachment, Pre-Halt Drain) + `Process Engine` + `IPC`
- Application Ecosystem: `APM (ABANTO Application Manager)`

## 3. Truthful Verification Classification Rule
Every subsystem report must classify results explicitly into:
- **PASS**: Actually executed and verified in the current workspace.
- **FAIL**: Executed and failed.
- **NOT RUN**: Not executed due to missing toolchain (`cargo`, `rustc`, `nasm`, `qemu-system-x86_64`).
