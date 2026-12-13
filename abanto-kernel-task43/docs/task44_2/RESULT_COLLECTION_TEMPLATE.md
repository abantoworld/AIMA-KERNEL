# RESULT_COLLECTION_TEMPLATE.md — Task 44.2 External Build Host Verification Package

## 1. Test Result Collection Template

Copy this template and fill in actual external host results:

| Test Item | Command Executed | Toolchain Version | Exit Code | Result (`PASS`/`FAIL`/`SKIP`/`NOT TESTED`) | Log Reference / Notes |
|---|---|---|---|---|---|
| **Host Toolchain Check** | `rustc --version && nasm -v` | — | [ ] | [ ] | |
| **Bootloader Reassembly** | `nasm -f bin ...` | — | [ ] | [ ] | |
| **Code Formatting Check** | `cargo fmt --all -- --check` | — | [ ] | [ ] | |
| **Clippy Lints** | `cargo clippy ...` | — | [ ] | [ ] | |
| **AIMA Adapter Unit Tests** | `cargo test --package aima-kernel-adapter` | — | [ ] | [ ] | |
| **AIMA RC1 Crate Tests** | `cargo test --manifest-path AIMA-1.0.0-RC1/Cargo.toml` | — | [ ] | [ ] | |
| **Bare-Metal Kernel Build** | `cargo build --target x86_64-unknown-none --release` | — | [ ] | [ ] | |
| **Xtask Disk Image Gen** | `cargo run --package xtask -- build` | — | [ ] | [ ] | |
| **QEMU Single-CPU Boot** | `qemu-system-x86_64 ... -smp 1` | — | [ ] | [ ] | |
| **QEMU Multi-Core SMP Boot** | `qemu-system-x86_64 ... -smp 4` | — | [ ] | [ ] | |
| **Task 43 Security Items (1–13)** | QEMU kernel self-tests | — | [ ] | [ ] | |
| **Frozen AIMA Hash Audit (65 files)** | `python3 check_hashes.py` | — | [ ] | [ ] | |
| **Stable Freeze Script Hash** | `sha256sum` | — | [ ] | [ ] | |
