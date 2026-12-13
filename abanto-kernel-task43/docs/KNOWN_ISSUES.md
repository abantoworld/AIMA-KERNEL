# Known Issues & Scope Limits: ABANTO OS (v3.22.0-task19-numa)

1. **`MAX_CPUS = 8` & `MAX_NUMA_NODES = 8` Static Bounds:**
   - *Status:* Additional CPUs beyond `MAX_CPUS = 8` or proximity domains beyond `MAX_NUMA_NODES = 8` are safely ignored and counted (`ignored_cpus`, `ignored_domains`) without memory corruption.
2. **PMM 128 MiB Managed Physical Address Cap:**
   - *Status:* PMM bitmap tracks frames `0..32768` (`0..128 MiB`). SRAT ranges above `128 MiB` are recorded in `NumaNodeInfo::total_bytes`, while frames allocated by PMM stay bounded inside `0..128 MiB`.
3. **168 KiB Flat Kernel Window (`LBA 256..591`, 172,032 Bytes):**
   - *Status:* Enforced by Stage 1/Stage 2 AMBP-v2 (`3 * 112` sectors) and `xtask` (`assert!(kern.len() <= 336 * 512)`). Large zeroable static tables are placed in `.bss` (`SHT_NOBITS`, zeroed at `_start()`) rather than `.data` (`SHT_PROGBITS`), keeping `.bss` safely within the `0..4 MiB` PMM-reserved floor while preserving the 168 KiB disk layout.
4. **External Toolchain Required for Build & QEMU SMP/NUMA Verification:**
   - *Status:* `cargo`, `rustc`, `nasm`, and `qemu-system-x86_64` are absent in this container; compilation and live QEMU `-smp` / `-numa` runs remain **NOT RUN**.
