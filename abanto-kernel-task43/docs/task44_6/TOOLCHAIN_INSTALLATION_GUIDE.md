# TOOLCHAIN_INSTALLATION_GUIDE.md — Task 44.6 Debian 12 Build Host Readiness

## 1. Official Debian 12 Toolchain Setup Instructions

Run the following commands on a Debian 12 (Bookworm) host to install all prerequisites without modifying APT repositories or introducing external packages:

### Step 1 — Update APT & Install System Packages (NASM, QEMU, Binutils, Make)
```bash
sudo apt-get update
sudo apt-get install -y \
    build-essential \
    nasm \
    qemu-system-x86_64 \
    curl \
    python3 \
    binutils \
    git
```

### Step 2 — Install Rust Stable & Bare-Metal Target (`x86_64-unknown-none`)
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

rustup default stable
rustup target add x86_64-unknown-none
rustup component add rustfmt clippy
```

### Step 3 — Verify Installation
```bash
rustc --version
cargo --version
rustup target list --installed
nasm -v
qemu-system-x86_64 --version
gcc --version
objcopy --version
```
