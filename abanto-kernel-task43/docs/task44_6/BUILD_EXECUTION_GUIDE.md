# BUILD_EXECUTION_GUIDE.md — Task 44.6 Debian 12 Build Host Readiness

## 1. Verified Build Execution Pipeline

Once tools are installed per `TOOLCHAIN_INSTALLATION_GUIDE.md`, execute this exact pipeline from the workspace root (`abanto-kernel-task43/`):

### Phase 1 — Transfer & Integrity Validation
```bash
python3 scripts/verify_transfer.py
```
*(Confirms all 209 manifest files present and all 65 frozen AIMA RC1 files match baseline hashes)*

### Phase 2 — Bootloader Reassembly
```bash
nasm -f bin boot/stage1.asm -o boot/stage1.bin
nasm -f bin boot/stage2.asm -o boot/stage2.bin
ls -la boot/*.bin
```
*(Must produce exactly 512-byte binaries; stage1.bin must end with `0x55AA`)*

### Phase 3 — Code Formatting, Lints & Unit Tests
```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --package aima-kernel-adapter
cargo test --manifest-path AIMA-1.0.0-RC1/Cargo.toml
```

### Phase 4 — Bare-Metal Kernel Build & Disk Image Generation
```bash
cargo build --package abanto-kernel --target x86_64-unknown-none --release
cargo run --package xtask -- build
cargo run --package xtask -- audit
```

### Phase 5 — QEMU Runtime Execution
```bash
qemu-system-x86_64 \
  -machine q35 -cpu qemu64,+nx \
  -m 512M -smp 4 \
  -drive format=raw,file=build/abanto.img \
  -serial stdio -display none -no-reboot
```
