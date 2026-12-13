# HOST_SETUP_GUIDE.md — Task 44.2 External Build Host Verification Package

## 1. Automated Host Bootstrap Script
Run the following script on a clean Debian/Linux host to install Rust (`rustup`), the required bare-metal target (`x86_64-unknown-none`), NASM, QEMU, GCC, and GNU Binutils:

```bash
#!/usr/bin/env bash
set -euo pipefail

echo "[ABANTO-OS] Updating package lists..."
sudo apt-get update
sudo apt-get install -y build-essential nasm qemu-system-x86_64 curl git python3 binutils

echo "[ABANTO-OS] Installing Rust via rustup..."
if ! command -v rustup &>/dev/null; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    source "$HOME/.cargo/env"
fi

echo "[ABANTO-OS] Installing stable toolchain and x86_64-unknown-none target..."
rustup default stable
rustup target add x86_64-unknown-none
rustup component add rustfmt clippy

echo "[ABANTO-OS] Host build environment setup complete."
rustc --version
cargo --version
nasm -v
qemu-system-x86_64 --version
```

---

## 2. Workspace Transfer Instructions
Transfer the entire `abanto-kernel-task43/` development workspace directory to the build host (via `rsync`, `scp`, or git clone/export). Ensure the source permissions are preserved and that no protected files under `public/assets/aistudio/` or `AIMA-1.0.0-RC1/` are modified.
