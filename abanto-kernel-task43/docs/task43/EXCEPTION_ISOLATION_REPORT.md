# TASK 43 — Kernel & User Exception Isolation Report

- **Priority:** P0 (Critical)
- **Status:** `STATICALLY REVIEWED`
- **Target File:** `abanto-kernel-task43/kernel/src/main.rs` (`process`, IDT `global_asm!` vectors `0..31`)

---

## 1. Root Cause Analysis

1. Previously, IDT vectors `0..12`, `15..31` forwarded unconditionally to `rust_unhandled_exception_report()`, which dumped state and halted the CPU (`cli; hlt`) regardless of whether the fault occurred in user mode (`CPL=3`) or kernel mode (`CPL=0`).
2. Only `#PF` (vector 14) and `#GP` (vector 13) checked Ring-3 exit via the global trap state; a user program executing `#DE` (division by zero) or `#UD` (undefined instruction) halted the entire kernel.
3. Furthermore, `exc_common_stub` lacked proper kernel segment reloads (`ds/es = 0x10`), conditional `swapgs`, and Ring-3 return recovery.

## 2. Remediations Implemented

### A. Unified Per-CPU Exception Dispatch (`rust_exception_dispatch`, lines ~9005+)
- Added assembly stub alignment and dispatch across all vectors `0..31` (`exc_common_stub`, `isr_gp_stub`, `isr_pf_stub` passing unified `ExceptionFrame`: `rax..r15`, `vector`, `error_code`, `rip`, `cs`, `rflags`, `rsp`, `ss`).
- `rust_exception_dispatch(frame_ptr)`:
  - Reads `is_user = (frame.cs & 3) == 3` and `trap.active` for the current CPU (`rust_ring3_trap_state_ptr()`).
  - Separates fatal architectural vectors (`vector == 2` NMI, `vector == 8` `#DF`, `vector == 18` `#MC`) which remain **always fatal** (`KERNEL EXCEPTION`), even if triggered while a Ring-3 process exists.
  - For recoverable architectural user faults (`0..=31` except `2, 8, 18`) when `is_user && trap.active`:
    - Records `trap.faulted = true`, `trap.fault_vec = vec`, `trap.fault_err = err`, `trap.fault_rip = rip`, `trap.fault_cr2 = cr2`.
    - Sets `trap.active = false` and rewrites the `IRETQ` frame (`rip = ring3_return_trampoline`, `cs = KERNEL_CS (0x08)`, `ss = KERNEL_DS (0x10)`, `rsp = trap.saved_rsp`, `rflags = KERNEL_FLAGS`), safely returning control to `enter_ring3_iretq`'s caller to terminate the user process and reclaim its frames/CR3 without halting the kernel!
  - For any kernel-mode exception (`!is_user` or `!trap.active`) or `#DF`/`#MC`/`NMI`:
    - Invokes `rust_unhandled_exception_report`, preserves full diagnostic dump on COM1 (`0x3F8`), sets `KERNEL_EXCEPTION_CAUGHT`, and executes fatal `cli; hlt`.

## 3. Targeted Fault Tests Added (`process::verify_ring3_protection`, lines ~10410+)

- **`#PF` (`0xDEAD_BEEF`)**: Verifies `TrapVec == 14`, `FaultCR2 == 0xDEAD_BEEF`, zero leaked frames.
- **`#GP` (`hlt` in CPL=3)**: Verifies `TrapVec == 13`, zero leaked frames.
- **`#DE` (`TEST_RING3_DE_PROBE`, `div ecx` with `0`)**: Verifies `TrapVec == 0`, kernel survives and reclaims frames cleanly.
- **`#UD` (`TEST_RING3_UD_PROBE`, `ud2`)**: Verifies `TrapVec == 6`, kernel survives and reclaims frames cleanly.
- **Stack Guard-Page `#PF` (`TEST_RING3_GUARD_PROBE`)**: Verifies unmapped guard page `0x400F_E000` triggers `TrapVec == 14` with `FaultCR2 == 0x400F_E000`.
- **Kernel-mode fault classification unit assertion**: Verifies `rust_exception_dispatch` distinguishes `!is_user` (`CS=0x08`) vs `is_user` (`CS=0x23`) and treats `NMI`/`#DF`/`#MC` as fatal.
