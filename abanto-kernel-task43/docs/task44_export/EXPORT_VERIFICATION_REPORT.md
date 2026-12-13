# EXPORT_VERIFICATION_REPORT.md — Task 43/44 Handoff Package

## 1. Archive Overview
- **Archive Name:** `abanto-kernel-task43-handoff.tar.gz`
- **File Size (Bytes):** `990817`
- **Archive SHA-256:** `6a20170f898e1b62466e77ef9613e51b4064547f65fe21eb3f8dc999b1a36813`
- **Total Files Included:** `261`
- **Exclusions:** Stale generated bootloader binaries (`stage1.bin`, `stage2.bin`) and build caches (`target/`, `.git/`) were excluded to ensure fresh host reassembly.

## 2. Preservation Status
- **Stable Freeze Script:** Included (`public/assets/aistudio/v3.22.0-stable-release-freeze_ef11a4f8.py`) and cryptographically verified (`ef11a4f8...`).
- **Frozen AIMA RC1 Files:** All `65 / 65` files included and verified against `GENERATION_MANIFEST.json`.
- **Task 43 Remediated Sources:** Included (`kernel/src/main.rs`, `kernel/linker.ld`, `aima-kernel-adapter/`, `boot/*.asm`, `xtask/`).

## 3. Extraction & Verification Instructions on Local Debian 12 PC
```bash
tar -xzf abanto-kernel-task43-handoff.tar.gz
cd abanto-kernel-task43
python3 scripts/verify_transfer.py
nasm -f bin boot/stage1.asm -o boot/stage1.bin
nasm -f bin boot/stage2.asm -o boot/stage2.bin
cargo test --package aima-kernel-adapter
cargo build --package abanto-kernel --target x86_64-unknown-none --release
cargo run --package xtask -- build
qemu-system-x86_64 -machine q35 -cpu qemu64,+nx -m 512M -smp 4 -drive format=raw,file=build/abanto.img -serial stdio -display none -no-reboot
```

Final Status: **VERIFICATION NOT COMPLETE** (Transfer & export operation only).
