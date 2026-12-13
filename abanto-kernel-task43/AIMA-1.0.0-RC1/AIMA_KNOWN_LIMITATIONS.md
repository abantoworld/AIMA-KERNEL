# AIMA Known Limitations

**Project:** ABANTO Independent Memory Architecture (AIMA)  
**Version:** 1.0.0-rc1  

---

## 1. Environment & Execution Scope
- **Host Simulation:** Primary testing and verification environment utilizes user-space simulation (`HostSimulatedHal`, `SparsePhysRam`).
- **Bare-Metal Hardware:** Direct bare-metal x86_64/ARM64 server execution, physical ACPI/SRAT/HMAT probing on actual multi-socket hardware, and bare-metal TLB shootdowns are **NOT TESTED** in this containerized release candidate build.

## 2. Advanced Interconnect & Storage Protocols
- **CXL Memory Interconnect:** Type-3 memory expander protocols and dynamic hotplug fabric management are simulated via capability flags and memory descriptors, but unverified on physical CXL hardware.
- **Persistent Memory (PMEM / NVDIMM):** Volatile simulation semantics are active; non-volatile byte-addressable flush/drain durability guarantees across power failures are unverified on physical PMEM DIMMs.

## 3. Concurrency Limits
- **Scale Verification:** SMP concurrency is thoroughly tested up to 16 concurrent host threads. Scaling to massive multi-socket servers with 128+ logical cores is architecturally supported via sharded magazines but unverified under extreme bare-metal core counts.
