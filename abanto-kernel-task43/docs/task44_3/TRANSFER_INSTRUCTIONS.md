# TRANSFER_INSTRUCTIONS.md — Task 44.3/44.4 Corrected External Host Instructions

## 1. Overview
Corrected step-by-step instructions for transferring and verifying the `abanto-kernel-task43` workspace on an external Debian/Linux build host.

---

## 2. Corrected Step-by-Step Instructions

### Step 1 — Transfer the Package
Transfer `abanto-kernel-task43/` and `public/assets/aistudio/v3.22.0-stable-release-freeze_ef11a4f8.py` to the external build host.

### Step 2 — Run Post-Transfer Validation Script
From the parent directory containing `abanto-kernel-task43/`:
```bash
python3 abanto-kernel-task43/scripts/verify_transfer.py
```

### Step 3 — Navigate to Workspace & Reassemble Bootloaders
```bash
cd abanto-kernel-task43
nasm -f bin boot/stage1.asm -o boot/stage1.bin
nasm -f bin boot/stage2.asm -o boot/stage2.bin
```

### Step 4 — Run Formatting, Lints & Unit Tests
```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --package aima-kernel-adapter
cargo test --manifest-path AIMA-1.0.0-RC1/Cargo.toml
```

### Step 5 — Build Bare-Metal Kernel & Generate Disk Image
```bash
cargo build --package abanto-kernel --target x86_64-unknown-none --release
cargo run --package xtask -- build
cargo run --package xtask -- audit
```

### Step 6 — Run QEMU Runtime Tests
```bash
qemu-system-x86_64 \
  -machine q35 -cpu qemu64,+nx \
  -m 512M -smp 4 \
  -drive format=raw,file=build/abanto.img \
  -serial stdio -display none -no-reboot
```
