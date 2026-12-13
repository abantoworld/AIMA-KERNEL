# TASK 44.1 — Bootloader NASM Rebuild & Artifact Verification Report

**Rebuild Status:** **`NOT TESTED`** (`nasm` missing, Exit Code `127`)  
**Stale Prebuilt Binaries Policy:** Preexisting `boot/stage1.bin` and `boot/stage2.bin` remain pre-Task-43 binaries and were **NOT** used as verification evidence.

---

## 1. NASM Rebuild Attempts (Verbatim)

| Step | Command | Working Directory | Exit Code | Verbatim Output | Status |
|---|---|---|---|---|---|
| 1 | `nasm -v` | `abanto-kernel-task43` | `127` | `bash: line 1: nasm: command not found` | **NOT TESTED** |
| 2 | `nasm -f bin boot/stage1.asm -o boot/stage1.bin` | `abanto-kernel-task43` | `127` | `bash: line 1: nasm: command not found` | **NOT TESTED** |
| 3 | `nasm -f bin boot/stage2.asm -o boot/stage2.bin` | `abanto-kernel-task43` | `127` | `bash: line 1: nasm: command not found` | **NOT TESTED** |

Because `nasm` exited `127` before execution, neither `boot/stage1.bin` nor `boot/stage2.bin` was overwritten or rebuilt.

---

## 2. Current Source vs. Stale Prebuilt Binary SHA-256 Inventory

| File | Size (Bytes) | Recorded SHA-256 | Consistency State |
|---|---|---|---|
| `boot/stage1.asm` | `4054` | `a9adc0a83908be414440cd00f4b1a8358e100f75248e39c46459b29f7ccdd11e` | Current Task 43 source (A20 enable + `check_a20` verify) |
| `boot/stage1.bin` | `512` | `984993dec664ef8c84becb52fd6df960a2705d7bf20e3bb2e111d4caa851567e` | **STALE PRE-TASK-43 BINARY** (still holds old strings `[ABANTO-AMBP-v2] MBR Core Active`; timestamp `10:04:16` vs `.asm` `10:20:10`) |
| `boot/stage2.asm` | `4708` | `d5ab01091e5ee9e0138c0044e0535ece7cd7503c18d30139366c1c9e4463ffe4` | Current Task 43 source (`0xABAF5EED` checksum + entry bounds `[0x200020, 0x22A000)` + halt on failure) |
| `boot/stage2.bin` | `512` | `8e48b32bf4c130e2c289e73218a671c3444b9cf943fee48487b4a7bde36d8d70` | **STALE PRE-TASK-43 BINARY** (still holds old strings `[AMBP-v2] Stage 2: Long Mode Init...`; timestamp `10:04:16` vs `.asm` `10:20:21`) |

---

## 3. Binary Verification Checklist Status

| Verification Check | Status | Reason |
|---|---|---|
| Fresh Stage 1 & Stage 2 NASM assembly | **NOT TESTED** | `nasm` unavailable (`EXIT: 127`) |
| Post-rebuild 512-byte size & `0xAA55` MBR signature check | **NOT TESTED** | Fresh binaries not produced (`xtask::verify_stage1` / `verify_stage2` could not run) |
| Source-to-binary consistency & `build/abanto.img` packing | **NOT TESTED** | Neither `nasm` nor `cargo run --package xtask -- build` executed |
| Prebuilt `.bin` exclusion compliance | **PASS** | Stale pre-Task-43 `.bin` artifacts explicitly excluded from verification |
