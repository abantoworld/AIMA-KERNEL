# EXTERNAL_HOST_REQUIREMENTS.md — Task 44.2 External Build Host Verification Package

## 1. Overview
This document specifies the exact toolchain and environment requirements for executing complete build, NASM reassembly, security regression, and QEMU runtime verification of the `abanto-kernel-task43` development workspace on an external Linux build host.

Because the current sandbox environment lacks `rustc`, `cargo`, `rustup`, `nasm`, and `qemu-system-x86_64`, all compile-time and runtime checks are classified as **`NOT TESTED`**, and the project status remains **`VERIFICATION NOT COMPLETE`**.

---

## 2. Mandatory Host Toolchain Requirements

| Tool | Minimum Version | Purpose |
|---|---|---|
| **Rust Compiler (`rustc`)** | Stable (edition 2021) | Compiling `abanto-kernel` (`no_std`) and `xtask` workspace crates |
| **Cargo Package Manager (`cargo`)** | Matching `rustc` | Managing workspace dependencies, tests, Clippy, and formatting |
| **Rust Target (`x86_64-unknown-none`)** | Matching rustc | Bare-metal x86_64 freestanding kernel compilation (`rustup target add x86_64-unknown-none`) |
| **Netwide Assembler (`nasm`)** | 2.15+ (or 2.16) | Assembling `boot/stage1.asm` (MBR) and `boot/stage2.asm` (AMBP-v2 Long Mode) into 512-byte `.bin` binaries |
| **QEMU x86_64 Emulator (`qemu-system-x86_64`)** | 7.0+ (with KVM or TCG) | Executing BIOS boot, single-core, multi-core SMP (`-smp 4`), and fault isolation tests |
| **GNU Binutils (`objcopy`, `ld`, `as`)** | 2.38+ | Extracting flat kernel binary and linking with `kernel/linker.ld` |
| **GCC (C11 Compiler)** | 12.0+ | Compiling and syntax-checking AIMA C11 ABI interoperability test suite (`c_abi_interop_test.c`) |
| **GNU Make & Python 3** | Make 4.3+, Python 3.10+ | Executing `aima-external-build/Makefile` and preservation/hash verification scripts |

---

## 3. Host System Recommendations
- **Operating System:** Debian 12 (Bookworm), Ubuntu 22.04/24.04 LTS, or Fedora Linux.
- **Virtualization:** `/dev/kvm` hardware acceleration enabled (recommended for fast QEMU SMP execution).
- **Disk Space:** At least 2 GB free space for Rust target cache (`target/`) and build outputs (`build/`).
