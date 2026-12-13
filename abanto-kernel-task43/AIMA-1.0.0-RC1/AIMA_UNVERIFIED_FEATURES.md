# AIMA — Unverified Features & Hardware Validation Gap Register

**Document Type:** Independent Epistemic & Hardware-Readiness Inventory  
**Audit Date:** 2026-12-12  
**Related Master Audit:** `AIMA_INDEPENDENT_FINAL_ENGINEERING_AUDIT.md`

---

## Purpose

Per the strict epistemic integrity mandate (*"Distinguish what was verified in simulation or host tests from what still requires bare-metal or hardware validation; never claim production readiness if required hardware validation is missing"*), this document enumerates every architecture claim, target metric, and subsystem capability that **has NOT been verified on real hardware or privileged kernel execution**.

---

## 1. Unverified Performance & Hardware Metrics

| Metric / Claim | Referenced Document | Host / Simulation Status | Missing Real-Hardware Validation |
| :--- | :--- | :--- | :--- |
| **`<= 11` CPU cycles ($p50$) / `<= 25` cycles ($p99$) fast-path alloc** | Charter `AIMA-REQ-P2` Spec 2B (`ABANTO_K_CORE_ENGINEERING_PRINCIPLES.md:57-65`) | **Measured wall-clock only:** `30–35 ns` direct single-thread `AomeEngine`; `109.1 ns` (1T) to `26,415.6 ns` (4T) via `AimaEngine` (`F-05`). | Requires pinned bare-metal `CPUID` + `RDTSC`/`RDTSCP` + `LFENCE` cycle counters with `#![no_std]` L1 lockless path (`F-05` currently breaks multi-core L1 path). |
| **`<= 0.42%` whole-system resident metadata overhead** | Charter `AIMA-REQ-P2` Spec 2A (`ABANTO_K_CORE_ENGINEERING_PRINCIPLES.md:48-55`) | **Partial AFPM only (`0.2015%`):** measured on `16 MiB` contiguous `AfpmArena`. Excludes `AOME` `SlabPage` vectors (`28 B/slot`), `ANME`, and `BTreeMap` overflow tables. | Needs full kernel-heap `AFPM + AOME + ANME` resident memory accounting across cold boot, 70% mixed object load, and fragmented stress. |
| **Exascale / 256 TB (`PROF-EXA-256T`) multi-arena addressing** | Charter `AIMA-REQ-P4` Spec 4A; `test_256tb_sparse_address_space_profile` | **Synthetic `SparsePhysRam` write only:** wrote 8 bytes to `128 TiB` in `HostSimulatedHal` without constructing `AfpmArena` across sparse gaps (`F-08`). | Real firmware E820/UEFI sparse memory maps cannot currently be backed by `AfpmArena::from_hal_descriptors` due to dense `max_pfn - min_pfn` indexing (`F-08`). |
| **Multi-socket SMP scaling (16–4,096 cores)** | Charter `AIMA-REQ-P6` (`ABANTO_K_CORE_ENGINEERING_PRINCIPLES.md:119-128`) | **Tested on 2-vCPU container (`1, 2, 4` threads):** exposed catastrophic `242x` contention collapse on `AimaEngine` at 4 threads (`F-05`). | Requires multi-socket NUMA hardware / QEMU SMP (`>= 16` cores) after removing the coarse global `anme` lock (`F-05`). |

---

## 2. Features Simulated / Stubbed in `HostSimulatedHal` (Not Real Hardware)

| Capability | Host Simulation Behavior (`src/hal/mod.rs`) | Unverified Hardware / Bare-Metal Gap |
| :--- | :--- | :--- |
| **x86-64 PML4 / PML5 Paging (`src/vmm/x86_64_paging.rs`)** | Reads/writes 64-bit integers in user-space `BTreeMap<Pfn, [u8; 4096]>` (`SparsePhysRam`). | Zero execution against hardware CR3 load, MMU page-table walker, CPU page-fault `#PF` (vector 14) trap delivery, PCID/ASID switching, `CR4.LA57` 5-level paging, or `PAT`/cacheability bits. |
| **TLB Shootdowns & Cross-Core Ordering** | Increments atomic `tlb_shootdowns` counter (`HostSimulatedHal::flush_tlb_*`). | Zero real `INVLPG` instruction, zero APIC inter-processor interrupts (`IPI`), zero shootdown ACK barrier across remote CPUs. |
| **IRQ Masking & Preemption Guards (`IrqTicketLock`)** | Tracks `preempt_disable_depth` integer on lock struct; spins via `std::thread::yield_now()`. | Zero hardware `PUSHFQ`/`CLI`/`POPFQ` or ARM64 `DAIF` masking; unsafe against nested multi-lock IRQ restoration or interrupt handler re-entrancy (`F-12`). |
| **NUMA / ACPI SRAT & SLIT Discovery** | Static caller-supplied `CpuTopologyInfo` vector & matrix in `HostSimulatedHal::new_numa()`. | No real ACPI `RSDP`/`RSDT`/`XSDT`/`SRAT`/`SLIT` binary table parser; assumes contiguous 0-based `NumaNodeId` indices (`F-14`). |
| **CXL (`CEDT`/`DVSEC`/`HMAT`) & PMEM (`NFIT`)** | Boolean capability flags (`cxl_cedt_dvsec`, `pmem_nfit`) + `HostSimulatedHal` `Vec` descriptors. | Zero PCIe config-space `DVSEC` (`0x1E98`) register probing, zero ACPI `CEDT`/`HMAT`/`NFIT` table parsing, zero `CLWB`/`SFENCE` persistence barrier semantics; missing `PhysMemoryKind::Hbm` (`F-09`). |
| **Hardware Memory Tagging (ARM MTE / Intel LAM / CHERI)** | `HalCapabilities::arm_mte` field exists (`src/hal/mod.rs:14`), defaults `false`. | Zero MTE `IRG`/`STG` tag-granule codegen or hardware sync/async tag fault integration. |
| **`#![no_std]` Kernel Target Compilation** | Crate compiles only against Rust `std` (`std::sync`, `std::collections`, `std::thread`, `Vec`). | Workspace cannot currently compile for bare-metal `x86_64-unknown-none` or `aarch64-unknown-none` targets without `no_std` + `alloc` refactor. |
| **C11 Kernel/Driver Binary ABI Linkage (`include/aima/*.h`)** | C headers parse cleanly with `gcc -fsyntax-only`. | **Zero** Rust symbols exported (`#[no_mangle] pub extern "C"`); `libaima.a` is an empty placeholder archive (`F-01`). |

---

## 3. Unverified Architecture Targets Beyond Current Implementation Scope

* **ARMv8/v9 VMSA & RISC-V Sv39/Sv48/Sv57 Backends:** Only `X86_64PageTable` (`src/vmm/x86_64_paging.rs`) implements `ArchPageTableBackend`. ARM64 and RISC-V paging backends specified in Charter `AIMA-REQ-P4` do not yet exist in `src/`.
* **2 MiB Huge Pages & 1 GiB Gigapages in VMM:** `X86_64PageTable` maps strictly 4 KiB leaf PT entries (`level 1`); `PS` bit huge/giga page mappings in PD/PDPT are unimplemented.
* **Autonomous CXL Hot/Cold Page Migration:** `AnmeEngine::migrate_extent_to_node` provides manual one-shot synchronous extent copy only; background access tracking / PEBS / CXL hot-cold page promotion daemon does not exist.
