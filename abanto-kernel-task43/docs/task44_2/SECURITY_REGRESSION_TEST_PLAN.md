# SECURITY_REGRESSION_TEST_PLAN.md — Task 44.2 External Build Host Verification Package

## 1. Overview
Test plan for verifying all 13 Task 43 security remediations once compiled and executed on an external build host with QEMU.

---

## 2. Test Plan Matrix (Items 1–13)

| # | Security Item | Verification Method & Test Target | Expected Outcome |
|---|---|---|---|
| 1 | User MMIO isolation (`PDPT[3]` rejection) | QEMU boot `vmm::run_self_test` & `ipc::run_self_test` | Rejects mapping `0xFEE0_0000` or `[0xC000_0000, 0x1_0000_0000)` into user space (`VMM_INVALID_ADDR`) |
| 2 | ASE v1 unsafe execution rejection | QEMU boot `ase::run_self_test`, `apm::run_self_test`, LBA 128 | Returns `Err(AseError::Ring0ExecutionDisabled)` / `AppError::ExecutionFailed` |
| 3 | Checked arithmetic & memory bounds (ASE) | QEMU boot `ase::run_self_test` | Rejects truncated headers, offset overflows, and invalid code/data bounds |
| 4 | Ring-3 exception isolation (`#DE`, `#UD`, `#GP`, `#PF`) | QEMU boot `process::verify_ring3_protection` | Terminates faulting user process safely without halting kernel |
| 5 | Kernel `W^X` & `NX` page permissions | `xtask build` & QEMU boot `vmm::verify_kernel_wx_protection` | Asserts no kernel page is simultaneously writable and executable |
| 6 | Per-CPU Ring-3 trap state | QEMU SMP boot (`verify_smp_multicore`) | Correct per-CPU `RING3_TRAP_STATES` without global trap state races |
| 7 | Kernel heap alignment & overflow protection | QEMU boot `KernelHeap::run_self_test` | Rejects zero/non-power-of-two alignment and allocation overflows |
| 8 | SMP remote TLB invalidation | QEMU SMP boot (`AddressSpace::destroy`) | Broadcasts `IPI_VECTOR_TLB` and waits for ACKs before freeing frames |
| 9 | User virtual layout & stack/heap guard pages | QEMU boot `vmm::run_self_test` & `TEST_RING3_GUARD_PROBE` | Enforces disjoint regions and triggers `#PF` on stack guard page |
| 10 | ASE v2 relocation boundary validation | QEMU boot `ase::run_self_test` | Rejects out-of-bounds relocation targets and offsets |
| 11 | AOME arithmetic & slab quarantine | QEMU boot `aima_mm::run_self_test` | Rejects invalid size/alignment, checks canaries, preserves quarantine flags |
| 12 | Shared-memory size enforcement & AEP cleanup | QEMU boot `ipc::run_self_test` & `aep` tests | Enforces max SHM size, enforces W^X mapping, cleans up APM slots on failure |
| 13 | Bootloader A20 & AMBP manifest checksum validation | QEMU BIOS boot with reassembled `stage1.bin` & `stage2.bin` | Successfully verifies A20, `'ABNT'` magic, v2.0 version, and `0xABAF5EED` checksum |
