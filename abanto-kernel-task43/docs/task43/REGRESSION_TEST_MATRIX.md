# TASK 43 — Regression Test Matrix

## Classification Legend

- **`STATICALLY REVIEWED`**: Code, logic, delimiter balance, and bounds/error-path tests reviewed in source; not yet compiled because `rustc`/`cargo`/`nasm` are unavailable here.
- **`COMPILED`**: Compiled by `rustc` / `cargo` / `nasm` (0 items here due to absent toolchain).
- **`UNIT TESTED`**: Executed via `cargo test` (0 items here due to absent toolchain).
- **`RUNTIME TESTED` / `QEMU TESTED`**: Executed in live kernel / QEMU (0 items here due to absent `qemu-system-x86_64`).
- **`VERIFIED` (Integrity / Static)**: Executed directly in this container (`sha256sum`, `grep`, Python syntax/balance script).

---

## Test & Verification Matrix

| Area / Test Name | Location | What It Verifies | Current Status |
|---|---|---|---|
| `test_vmm_mmio_guard_and_layout_bounds` | `aima-kernel-adapter/src/lib.rs` | Rejects `0xC000_0000`, `0xFEE0_0000`, `0xFEC0_0000`, `0xFFFF_F000`, high-half, overflows, layout collisions | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`) |
| `test_aome_quarantine_persistence_and_input_validation` | `aima-kernel-adapter/src/lib.rs` | Quarantine flag persists on plain `kfree()`; rejects zero size, zero/non-pow2 align, overflows | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`) |
| `vmm::run_self_test` (MMIO + W^X) | `kernel/src/main.rs` | Rejects user mappings in `PDPT[3]` / supervisor tables; verifies 4 KiB W^X + NX in `KERNEL_IMAGE_PT` | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`/`qemu`) |
| `ase::run_self_test` (ASE1 + ASE2 adversarial) | `kernel/src/main.rs` | `load_and_execute` returns `Ring0ExecutionDisabled`; rejects truncated/overflow/out-of-bounds headers, layout collisions, bad ASE2 tables/relocs | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`/`qemu`) |
| LBA 128 ASE1 negative check | `kernel/src/main.rs` (`_start`) | Verifies `sys.storage.ase` ASE v1 payload is rejected (`ExecutionFailed`) instead of executed in Ring 0 | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`/`qemu`) |
| `process::verify_ring3_protection` (`#PF`, `#GP`, `#DE`, `#UD`, Guard) | `kernel/src/main.rs` | User `#PF`, `#GP`, `#DE` (`div 0`), `#UD` (`ud2`), and stack guard `#PF` (`0x400F_E000`) cleanly terminate user task with 0 frame leaks | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`/`qemu`) |
| `process::run_self_test` (Layout collision) | `kernel/src/main.rs` | Enforces 4 KiB guard pages around user heap, syscall stubs, and stack | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`/`qemu`) |
| `KernelHeap::run_self_test` | `kernel/src/main.rs` | Rejects zero size, invalid alignments, `usize::MAX` size/align overflow, verifies OOM boundary | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`/`qemu`) |
| `nexus::verify_smp_multicore` (Per-CPU trap + TLB shootdown) | `kernel/src/main.rs` | Checks `ring3_trap_active_for_cpu(cpu)` and `vmm::tlb_shootdown_completed_count()` increment across SMP cores | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`/`qemu`) |
| `ipc::run_self_test` (SHM W^X + size + MMIO guard) | `kernel/src/main.rs` | Rejects >`MAX_SHM_FRAMES`, verifies non-exec SHM mapping, rejects MMIO SHM addresses | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`/`qemu`) |
| `aep::run_self_test` (10x launch failure leak check) | `kernel/src/main.rs` | Ensures failed Ring-3 launches unregister APM slots cleanly with zero leaks | `STATICALLY REVIEWED` (`NOT RUN` — no `cargo`/`qemu`) |
| Rust delimiter & syntax balance check | `kernel/`, `aima-kernel-adapter/`, `xtask/` | Balanced braces/parens/brackets/strings/raw-strings across all modified `.rs` files | `VERIFIED` (Python checker returned `OK` on all 5 files) |
| AIMA RC1 65-file SHA-256 verification | `abanto-kernel-task43/AIMA-1.0.0-RC1/` | Exact byte-for-byte preservation of all 65 frozen AIMA RC1 files | `VERIFIED` (`65 OK / 0 FAIL`) |
| Original Freeze Generator SHA-256 verification | `v3.22.0-stable-release-freeze_ef11a4f8.py` | Original script unmodified | `VERIFIED` (`ef11a4f84a2c480fdb6d2b9bc42d426be3fea33079c8ecc1781b64e821b40583`) |
| Driver Docs False-PASS Sweep | `abanto-kernel-task43/docs/*.md` | Zero remaining `PASS` claims for PCI/PCIe, MSI/MSI-X, VirtIO | `VERIFIED` (`grep` returned `NONE`) |
