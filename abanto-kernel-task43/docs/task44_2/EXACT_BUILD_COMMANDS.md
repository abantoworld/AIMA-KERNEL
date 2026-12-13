# EXACT_BUILD_COMMANDS.md — Task 44.2 External Build Host Verification Package

## 1. Exact Workspace Build & Test Pipeline

Execute all commands from the root of the workspace (`abanto-kernel-task43/`). Do not use stale prebuilt binaries.

### Step A — Toolchain Verification
```bash
rustc --version
cargo --version
nasm -v
qemu-system-x86_64 --version
```

### Step B — Reassemble Bootloaders with NASM
```bash
nasm -f bin boot/stage1.asm -o boot/stage1.bin
nasm -f bin boot/stage2.asm -o boot/stage2.bin
ls -la boot/*.bin
# Verify 512 bytes each
python3 -c '
import os
assert os.path.getsize("boot/stage1.bin") == 512
assert os.path.getsize("boot/stage2.bin") == 512
d1 = open("boot/stage1.bin", "rb").read()
assert d1[510] == 0x55 and d1[511] == 0xAA
print("[SUCCESS] Stage 1 and Stage 2 reassembled and verified.")
'
```

### Step C — Host Formatting, Linting & Unit Tests
```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --package aima-kernel-adapter
cargo test --manifest-path AIMA-1.0.0-RC1/Cargo.toml
```

### Step D — Bare-Metal Kernel Build & Disk Image Generation via `xtask`
```bash
cargo check --target x86_64-unknown-none --no-default-features
cargo build --package abanto-kernel --target x86_64-unknown-none --no-default-features --release
cargo run --package xtask -- build
cargo run --package xtask -- audit
```
*(Alternatively, `cargo xtask build` if alias is active in `.cargo/config.toml`)*
