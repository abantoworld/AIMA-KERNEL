# EXPECTED_RESOURCE_REQUIREMENTS.md — Task 44.6 Debian 12 Build Host Readiness

## 1. Resource Allocation & Hardware Footprint

| Resource | Minimum Requirement | Recommended | Purpose |
|---|---|---|---|
| **CPU Cores** | 1 vCPU | 2+ vCPUs | Cargo release compilation (`xtask`, `abanto-kernel`) and QEMU SMP (`-smp 4`) |
| **RAM** | 2.0 GiB | 4.0 GiB+ | Rust compilation heap (`rustc` LLVM backend) and QEMU guest memory (`512M`) |
| **Disk Storage** | 1.0 GB | 10.0 GB+ | Cargo target cache (`target/`), build outputs (`build/abanto.img`), and toolchain toolsets |
| **Virtualization** | TCG (Software) | KVM (`/dev/kvm`) | QEMU execution (TCG software emulation works on non-KVM containers; KVM is faster on bare-metal Debian 12) |
