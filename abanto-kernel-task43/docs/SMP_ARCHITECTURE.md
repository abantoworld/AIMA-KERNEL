# ABANTO OS — Advanced SMP Architecture (Task 18 & Integrated Tasks 17–19)

## 1. Architectural Scope & Multicore Engine
ABANTO OS implements an industrial-grade symmetric multiprocessing (SMP) runtime supporting up to `MAX_CPUS = 8` cores:
1. **7-State CPU Lifecycle State Machine (`smp::CpuLifecycleState`):**
   - States: `Discovered`, `Booting`, `OnlineIdle`, `OnlineRunning`, `Stopping`, `Offline`, `Failed`.
   - Transitions strictly enforced via atomic CAS (`compare_exchange`).
   - Disallowed transitions (e.g., `Discovered -> OnlineRunning`, `OnlineRunning -> Discovered`, `Failed -> Offline`) return `Err("SMP_INVALID_STATE_TRANSITION")`.
2. **BSP Immunity & Protection:**
   - Bootstrap Processor (CPU 0) is permanently protected. Transitioning CPU 0 to `Stopping`, `Offline`, or `Failed` returns `Err("SMP_BSP_PROTECTED")`.
   - `recover_failed_cpu(0)` returns `Err("SMP_BSP_PROTECTED")`.
3. **CPU Failure Recovery & Retry (`smp::recover_failed_cpu` & `lapic::retry_failed_ap`):**
   - Failed APs transition to `Failed` upon timeout.
   - `recover_failed_cpu(cpu_idx)` transitions `Failed -> Discovered`.
   - `retry_failed_ap(cpu_idx, ap_entry_addr)` resets mailbox, re-arms the 0x8000 real-mode trampoline, sends INIT-SIPI-SIPI with ICR polling, and registers the AP upon handshake.
4. **Late-AP Rejection & Bounds Enforcement:**
   - `lapic::mark_ap_online(cpu_idx)` enforces that only APs in `Booting` state can transition to `OnlineIdle`. Duplicate or stale calls are rejected.
   - Registration and lifecycle calls for `cpu_idx >= MAX_CPUS` return `Err("SMP_CPU_INDEX_OUT_OF_BOUNDS")`.
5. **Per-CPU GDT, 64-bit TSS & Stack Isolation (`gdt`):**
   - Dedicated `CPU_GDTS[MAX_CPUS]` containing Kernel Code (0x08), Kernel Data (0x10), User Data (0x1B), User Code (0x23), and 16-byte TSS descriptor (0x28).
   - Dedicated `CPU_TSSS[MAX_CPUS]` with per-core `rsp[0]` kernel stack top and `ist[1]` IST stack top.
   - Zero stack aliasing across all 8 CPU slots: `cpu_boot_stack_top(c)` and `cpu_ist1_stack_top(c)` are strictly disjoint.
6. **IPI Subsystem & EOI Handling (`lapic`):**
   - Reschedule IPI (`0x41`), TLB Shootdown IPI (`0x42`), Halt IPI (`0x43`).
   - Fixed-delivery IPI vector validation rejects vectors `< 0x10` (`LAPIC_INVALID_IPI_VECTOR`).
   - Interrupt handlers issue `lapic_eoi()` to clear interrupt in-service status.
7. **NEXUS SMP Preemptive Scheduler (`nexus`):**
   - Per-CPU runqueues protected by individual `IrqSpinLock` instances.
   - Thread affinity bitmask (`u64`) enforced on task scheduling and work-stealing.
   - Work stealing across peer runqueues when a core becomes idle.
   - Safe scheduler detachment (`CPU_SCHED_DETACHED`) during CPU halt.
   - Pre-halt thread migration (`pick_drain_target_cpu`) migrates queued threads before entering `Offline`.
