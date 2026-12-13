# ABANTO-KERNEL — TASK 27: Embedded File Manifest

- **Generator:** `v3.22.0-stable-release-freeze.py`
- **Release Snapshot:** `v3.22.0-stable-release-freeze`
- **Total Embedded Files:** 208+ files
- **Frozen AIMA 1.0.0-RC1 Files:** Exactly 65 files (100% SHA-256 match)

---

## 1. Subsystem Inventory Summary

The embedded payload encompasses the entire project tree:

| Component Category | Path Prefix / Files | Description |
| :--- | :--- | :--- |
| **Kernel Core & Entry** | `kernel/` | `Cargo.toml`, `linker.ld`, `src/main.rs` (Long Mode kernel entry, GDT/IDT, AMBP-v2 manifest) |
| **AMBP-v2 Bootloader** | `boot/` | `stage1.asm`, `stage2.asm`, `stage1.bin`, `stage2.bin` (512B MBR + Long Mode switch) |
| **AIMA Adapter** | `aima-kernel-adapter/` | `Cargo.toml`, `src/lib.rs`, `src/error.rs`, `hal_adapter.rs`, `afpm_adapter.rs`, `anme_adapter.rs`, `smm_adapter.rs`, `aome_adapter.rs`, `mon_adapter.rs`, `vmm_adapter.rs`, `smp_adapter.rs` |
| **AIMA 1.0.0-RC1 (Frozen)**| `AIMA-1.0.0-RC1/` | 65 frozen source, C ABI headers, and verification docs (zero modification) |
| **AIMA External Build** | `aima-external-build/` | Out-of-tree C-ABI and test harness with build logs |
| **Build Orchestrator** | `xtask/` | `Cargo.toml`, `src/main.rs` (`cargo xtask build`, image layout assembler) |
| **Continuity & Reports** | `continuity/` | Project state, directives, APIC/NUMA/SMP reports, file manifests |
| **Dashboard** | `dashboard/` | HTML dashboard and pages JSON |
| **Documentation** | `docs/` | Complete architectural specs, format specs, and Task 20–27 validation reports |
| **Workspace Root** | `Cargo.toml`, `Cargo.lock`, `.cargo/config.toml` | Cargo workspace manifests and xtask alias configuration |
