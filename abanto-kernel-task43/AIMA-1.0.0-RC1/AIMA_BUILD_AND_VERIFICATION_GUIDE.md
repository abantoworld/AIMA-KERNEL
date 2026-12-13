# AIMA Build and Verification Guide

**Project:** ABANTO Independent Memory Architecture (AIMA)  
**Version:** 1.0.0-rc1  

---

## 1. Prerequisites
- Rust stable toolchain (Cargo / rustc)
- Make, CMake, GCC/Clang (for C ABI interop tests)

## 2. Build Instructions
```bash
cd abanto-independent-memory
cargo build --workspace --release
make all
```

## 3. Test Instructions
```bash
cargo test --workspace
make test
```

## 4. SHA-256 Integrity Verification
```bash
sha256sum -c MANIFEST.sha256
```
