# ABANTO-KERNEL — Stable Release Build Instructions

- **Prerequisites:** Python 3.11+, Rust (with `x86_64-unknown-none` target), NASM, GNU `objcopy`, QEMU.

---

## Build & Verification Workflow

### 1. Generate Standalone Workspace
```bash
python3 AIMA-KERNEL.py --output AIMA-KERNEL-STABLE
cd AIMA-KERNEL-STABLE
```

### 2. Compile Kernel & Assemble Disk Image
```bash
cargo xtask build
```

### 3. Run QEMU BIOS Boot Test
```bash
qemu-system-x86_64 -machine pc -m 512M -vga std -drive file=build/abanto.img,format=raw,if=ide,index=0 -boot order=c -smp 4 -serial stdio
```
