# TASK 44 — Bootloader Assembly & Binary Consistency Results

**Assembly Execution Status:** **`NOT TESTED`** (`nasm` missing, Exit Code `127`)  
**Prebuilt Binary Consistency Check:** **STALE PRE-TASK-43 BINARIES DETECTED** in `boot/stage1.bin` and `boot/stage2.bin`

---

## 1. Executed NASM Commands (Verbatim)

| # | Command | Working Directory | Exit Code | Verbatim Output | Status |
|---|---|---|---|---|---|
| 1 | `nasm -v` | `abanto-kernel-task43` | `127` | `bash: line 1: nasm: command not found` | **NOT TESTED** |
| 2 | `nasm -f bin boot/stage1.asm -o /tmp/stage1_test.bin` | `abanto-kernel-task43` | `127` | `bash: line 1: nasm: command not found` | **NOT TESTED** |
| 3 | `nasm -f bin boot/stage2.asm -o /tmp/stage2_test.bin` | `abanto-kernel-task43` | `127` | `bash: line 1: nasm: command not found` | **NOT TESTED** |

---

## 2. Stale Prebuilt Bootloader Binaries Finding

Inspection of `abanto-kernel-task43/boot/` (`ls -la --full-time abanto-kernel-task43/boot/` and printable string extraction) shows that the committed `.bin` binaries were **NOT** regenerated after Task 43 modified `stage1.asm` and `stage2.asm`:

| File | Timestamp (UTC) | Size | SHA-256 | Embedded Banner Strings |
|---|---|---|---|---|
| `boot/stage1.asm` | `2026-12-13 10:20:10` | `4054 B` | `a9adc0a83908be414440cd00f4b1a8358e100f75248e39c46459b29f7ccdd11e` | `[AMBP-v2] MBR Active`, `[AMBP-v2] A20+DAP OK->S2`, `[AMBP-FATAL] Boot/A20 Err` |
| `boot/stage1.bin` | `2026-12-13 10:04:16` | `512 B` | `984993dec664ef8c84becb52fd6df960a2705d7bf20e3bb2e111d4caa851567e` | `[ABANTO-AMBP-v2] MBR Core Active`, `[ABANTO-AMBP-v2] DAP Burst Read OK. Handoff to Stage 2...`, `[ABANTO-AMBP-FATAL] Boot Media Error` |
| `boot/stage2.asm` | `2026-12-13 10:20:21` | `4708 B` | `d5ab01091e5ee9e0138c0044e0535ece7cd7503c18d30139366c1c9e4463ffe4` | `[AMBP-v2] S2: LM64...`, `[AMBP-FATAL]`, `[AMBP-v2] LM64->Kernel` |
| `boot/stage2.bin` | `2026-12-13 10:04:16` | `512 B` | `8e48b32bf4c130e2c289e73218a671c3444b9cf943fee48487b4a7bde36d8d70` | `ABNT`, `[AMBP-v2] Stage 2: Long Mode Init...`, `[AMBP-FATAL] Boot / CPU Error`, `[AMBP-v2] 64-bit Long Mode: ACTIVE. Handing off to ABANTO-KERNEL...` |

**Impact:** Any test that boots the pre-existing `boot/stage1.bin` or `boot/stage2.bin` without first running `nasm` (via `cargo run --package xtask -- build`) would run **pre-Task-43 bootloader binaries** without the Task 43 A20 check or AMBP-v2 checksum/bounds fixes. Running `xtask build` on a host with `nasm` automatically re-assembles `stage1.asm` and `stage2.asm` into fresh 512-byte `.bin` images (`xtask/src/main.rs:73-112`).

---

## 3. Static Audit of Task 43 Bootloader Sources (`boot/stage1.asm`, `boot/stage2.asm`)

- **`boot/stage1.asm` (170 lines):**
  - Calls `enable_a20` (lines 38, 102–119) before Stage 2 / kernel DAP loads.
  - `check_a20` (lines 122–140) performs non-destructive write-restore aliasing check between `0x000500` and `0x100500`.
  - Uses `int 0x15` (`ax=0x2401`) followed by Fast A20 Port `0x92` (`or al, 0x02; and al, 0xFE`) while masking bit 0 so fast CPU reset is never asserted, then re-verifies with `check_a20` and halts via `boot_err` if A20 remains disabled.
  - Preserves 512-byte padding and `0xAA55` MBR signature (`times 510 - ($ - $$) db 0`, `dw 0xAA55`).
- **`boot/stage2.asm` (181 lines):**
  - Verifies loaded AMBP-v2 header at `0x10200` (`ds=0x1000`, offset `0x200`):
    - Magic `'ABNT'` (`0x544E4241`, line 21)
    - Protocol version `0x00020000` (line 23)
    - Checksum `0xABAF5EED` at offset `0x218` (line 25)
    - High 32 bits of 64-bit `entry_point` == `0` (line 27)
    - Low 32 bits of `entry_point` within `[0x200020, 0x22A000)` (lines 29–33)
  - Verifies Long Mode capability (`CPUID 0x80000001 EDX bit 29`) before paging setup (lines 36–43).
  - Relocates 168 KiB (`(336 * 512) / 8` qwords) to `0x200000` in 64-bit Long Mode, re-validates `[0x200008]` in `[0x200020, 0x22A000)`, and halts in `.bad_entry` instead of falling back to hardcoded `0x200020` (lines 166–176).

**Overall Bootloader Verification:** **`NOT TESTED`** (assembly + runtime BIOS boot unexecuted; source changes statically inspected and prebuilt `.bin` staleness flagged).
