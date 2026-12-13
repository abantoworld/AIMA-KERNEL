# COMMAND_AUDIT.md — Task 44.4 Final Handoff Command Audit

## 1. Overview
This audit verifies all command paths, Cargo package names, manifest paths, NASM sources, QEMU configurations, and verification script locations for the `abanto-kernel-task43` external host verification package.

---

## 2. Audited Workspace Paths & Commands

| Component | Audited Path / Command | Workspace Validation |
|---|---|---|
| **Transfer Validation Script** | `abanto-kernel-task43/scripts/verify_transfer.py` | Standalone Python validation script placed in workspace `scripts/` directory. |
| **Stable Freeze Script** | `public/assets/aistudio/v3.22.0-stable-release-freeze_ef11a4f8.py` | Separate root asset file; checked independently by `verify_transfer.py`. |
| **NASM Bootloaders** | `boot/stage1.asm` -> `boot/stage1.bin`<br>`boot/stage2.asm` -> `boot/stage2.bin` | Actual source paths inside `abanto-kernel-task43/boot/`. Stale `.bin` binaries excluded from manifest. |
| **Cargo Workspace Checks** | `cargo fmt --all -- --check`<br>`cargo clippy --all-targets --all-features -- -D warnings` | Workspace root supports workspace-level formatting and lints. |
| **AIMA Adapter Unit Tests** | `cargo test --package aima-kernel-adapter` | Valid workspace member (`aima-kernel-adapter`). |
| **AIMA RC1 Crate Tests** | `cargo test --manifest-path AIMA-1.0.0-RC1/Cargo.toml` | Valid standalone Cargo manifest inside frozen AIMA archive. |
| **Bare-Metal Kernel Build** | `cargo build --package abanto-kernel --target x86_64-unknown-none --release` | Valid package name in `kernel/Cargo.toml` targeting `x86_64-unknown-none`. |
| **Xtask Disk Image Pipeline** | `cargo run --package xtask -- build`<br>`cargo run --package xtask -- audit` | Valid workspace xtask package (`xtask/`) producing `build/abanto.img`. |
| **QEMU Execution** | `qemu-system-x86_64 -machine q35 -cpu qemu64,+nx -m 512M -smp 4 -drive format=raw,file=build/abanto.img -serial stdio -display none -no-reboot` | Uses q35 machine, x86_64 CPU with NX feature (`+nx`), 512M RAM, 4 vCPUs (`-smp 4`), raw disk image `build/abanto.img`, and serial console redirection. |
