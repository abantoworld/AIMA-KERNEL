# ABANTO-KERNEL Specification
Official proprietary kernel for ABANTO OS (`v3.22.0-task19-numa`). Rust no_std SMP+NUMA multicore architecture (`MAX_CPUS = 8`, `MAX_NUMA_NODES = 8`) linked at 0x200000 with 4-level CR3 VMM isolation, 7-state `smp` registry, NUMA-aware PMM, and per-CPU NEXUS runqueues.
