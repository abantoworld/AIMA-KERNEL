# ABANTO Independent Memory Architecture (AIMA) — Build & Verification Report

> **Document ID:** AIMA-REPORT-001  
> **Scope:** Standalone Master Engine Verification (`abanto-independent-memory/`)  

---

## 1. Build System & Toolchain Verification

- **Cargo Workspace:** Clean standalone workspace (`Cargo.toml` `[dependencies]` empty; zero external crates).
- **Compiler Policy:** `-D warnings` enforced globally via `.cargo/config.toml`; `#![forbid(unsafe_op_in_unsafe_fn)]` enforced in `src/lib.rs`.
- **xtask Lifecycle Commands:** `cargo xtask build`, `cargo xtask test`, `cargo xtask bench`, `cargo xtask verify` all exit `0` with strict return-code propagation.

---

## 2. Automated Test Suite Results

- **Unit Tests (`src/lib.rs`):** `13 passed; 0 failed` (`0.01s`)
  - Exhaustive 64-bit portable software bitops (`ctz64`, `clz64`, `cto64`, `clo64`, `popcnt64`).
  - AFPM discovery sweep, overflow clamping, 9-level precedence, split/coalesce/shrink/relocate, double-free, refcounts, corruption audit.
  - RadixBitmatrix cross-word boundary and 100K sparse descent.
  - AOME 31 size classes (`< 25%` waste above `32 B`), per-CPU magazine hits, O(1) generational quarantine, canary validation.
  - ANME NUMA `LocalFirst`, distance-sorted failover, capability-gated CXL/PMEM.
  - VMM x86_64 PML4/PML5, W^X, guard pages, COW split, TLB shootdown ordering.
  - SMM salted canaries, checked refcounts, bounded `SafetyDiagnosticLog`.
  - SMP fair `IrqTicketLock`, lock-free `TaggedAtomicStack` multithread test.
  - MON `Disabled`, `LowOverhead`, `Detailed` CAS peak tracking, pressure transitions, percentiles.
- **Integration, Fault-Injection, SMP & Scale Tests (`tests/integration_tests.rs`):** `11 passed; 0 failed` (`1.47s`)
  - Includes `1,000,000` alloc/free lifecycle operations (`500,000` AFPM + `500,000` AOME) returning `100%` of frames (`4096/4096`) after slab reclaim with zero corruption.

---

## 3. Host Simulation Benchmarks (`cargo xtask bench`, `--release`)

> **Measurement Boundary:** Numbers below were measured in user-space Linux host simulation (`HostSimulatedHal` + `SparsePhysRam`). Bare-metal CPU cycle targets (`11` / `25` cycles) remain **unverified** until bare-metal/QEMU hardware runs.

| Engine / Suite | Scale | Total Time (ms) | ns / op | Throughput | Additional Measured Metric |
| :--- | :---: | :---: | :---: | :---: | :--- |
| **AFPM** (Alloc+Free) | 10,000,000 | 742.39 | 74.24 | 13.47 Mops/s | `p50=59ns`, `p99=96ns`, Metadata `0.2015%` |
| **AOME** (Magazine Hot) | 10,000,000 | 393.24 | 39.32 | 25.43 Mops/s | `p50=32ns`, `p99=34ns`, Hits `4,999,968` / Misses `32` |
| **ANME** (NUMA 4-Node) | 1,000,000 | 142.78 | 142.78 | 7.00 Mops/s | `LocalFirst` 4-node SLIT routing |
| **VMM** (Map+COW+Unmap) | 10,000 cycles | 14.08 | 1408.1 ns/cycle | — | `50,000` HAL TLB shootdowns |
