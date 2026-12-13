# ABANTO-K — CORE ENGINEERING PRINCIPLES CHARTER

> **Document ID:** AIMA-CHARTER-CEP-001  
> **Governance Level:** Highest-Level Architectural Requirements (Mandatory Reference)  
> **Status:** RATIFIED BASELINE (Stage 1 Foundation)  
> **Scope:** AFPM, AOME, ANME, HAL, and Future ABANTO-K Kernel Integration Reviews  

---

## 1. Charter Authority & Epistemic Rigor

This Charter establishes the **Seven Core Engineering Principles** as binding architectural requirements (`AIMA-REQ-P1` through `AIMA-REQ-P7`) governing the **ABANTO Independent Memory Architecture (AIMA)**.

### Epistemic Integrity Rule (Unverified Targets vs. Proven Performance)
* **No Unverified Claims:** Design targets (such as `< 0.42%` metadata overhead or `11-cycle` fast-path allocation) represent **engineering goals and acceptance thresholds**, NOT empirically proven production metrics until measured under reproducible, instrumented bare-metal and QEMU benchmarks.
* **Status Classification:** Every metric in this Charter explicitly distinguishes between:
  * `DESIGN TARGET (UNVERIFIED)`: Architectural goal awaiting Stage 7 benchmark execution.
  * `FOUNDATION VERIFIED`: Invariant or structural contract proven by current unit/integration tests (`cargo xtask test`).
  * `BENCHMARK PROVEN`: Empirically measured on specified hardware/QEMU with documented percentiles and variance.
* **Non-Mutation Mandate:** Adoption of this Charter does **not** alter existing AIMA Foundation contracts or any frozen ABANTO OS Kernel baselines (Phase 0/1, Task 17/18/19).

---

## 2. Formal Requirements, Traceability & Design Specifications

### `AIMA-REQ-P1` — Original Clean-Room Design & Provenance
* **Statement:** All AIMA engines shall be designed and implemented from first principles without copying, translating, or mimicking internal code or structures from Linux, BSD, Windows NT, XNU, or MINIX.
* **Traceability:** `AFPM`, `AOME`, `ANME`, `HAL`, `xtask`, `docs/ORIGINALITY_AND_PROVENANCE_AUDIT.md`
* **Design Constraints:**
  * Zero external crate dependencies (`[dependencies]` empty in root `Cargo.toml`).
  * Public hardware standards (x86-64 PML4/PML5, ARMv8/v9 VMSA, RISC-V Sv39/Sv48/Sv57, ACPI 6.5, UEFI 2.10, CXL 2.0/3.0) and established mathematical algorithms (Morrison Radix Trees, Bonwick Magazines) must be explicitly cited with limitations documented.
* **Measurable Acceptance Criteria:**
  * 100% pass on `ORIGINALITY_AND_PROVENANCE_AUDIT.md` 5-point audit checklist.
  * 0 third-party source embeddings or unattributed algorithmic claims.
* **Required Tests & Benchmarks:**
  * `cargo xtask verify` documentation and clean-dependency gate; static provenance & symbol audit.
* **Current Verification Status:** `FOUNDATION VERIFIED` (Clean-room scaffold and provenance audit ratified).

---

### `AIMA-REQ-P2` — Low Overhead (Metadata & Execution Latency)
* **Statement:** AIMA shall minimize resident bookkeeping RAM consumption and hot-path CPU cycle latency across physical frame, object, and NUMA subsystems.
* **Traceability:** `AFPM` (compact extent descriptors, external radix bitmatrix), `AOME` (out-of-band bitmaps, lockless L1 CPU magazines), `ANME` (lightweight access counters), `HAL` (`rdtsc`/cycle counters).
* **Design Constraints:**
  * Zero intrusive freelist pointers inside allocated or freed object payloads.
  * No global spinlocks on per-CPU magazine fast-path operations.

#### Mandatory Specification 2A — `0.42%` Metadata Overhead Measurement Methodology
* **Target Threshold:** Total static + dynamic memory-management metadata $\le 0.42\%$ of total usable physical RAM (`DESIGN TARGET — UNVERIFIED` at full kernel scale; `FOUNDATION VERIFIED` for 8-byte `afpm_extent_t` struct size).
* **Measurement Formula:**
  $$\text{Overhead \%} = \frac{\text{Bytes}(\text{AFPM Extent Matrix + Radix Bitmaps}) + \text{Bytes}(\text{AOME Slab Headers + Bitfields}) + \text{Bytes}(\text{ANME Node Tables})}{\text{Total Usable Physical RAM reported by UEFI/HAL}} \times 100$$
* **Measurement Protocol:**
  1. Exclude hardware-mandated architectural page tables (PML4/PML5/VMSA translation tables), as those are fixed by CPU ISA rather than allocator design.
  2. Measure across three workload states: (a) Cold Boot Idle, (b) Steady-State 70% Utilization with 64B–4KB object mix, and (c) Fragmented Checkerboard Stress.
  3. Report peak resident metadata ratio across all three phases.

#### Mandatory Specification 2B — `11-Cycle` Fast-Path Allocation Methodology
* **Target Threshold:** Lockless L1 CPU magazine `aome_alloc()` hit latency $\le 11$ CPU cycles at $p50$ and $\le 25$ CPU cycles at $p99$ (`DESIGN TARGET — UNVERIFIED` on bare-metal).
* **Target Reference Profile:**
  * **CPU Architecture Class:** Modern out-of-order superscalar 64-bit core (e.g., x86-64 Zen 4 / Golden Cove @ $\ge 3.5\text{ GHz}$ or ARM Neoverse V2) with hot L1 Data Cache.
  * **Workload Condition:** Thread-pinned single-core warm L1 magazine pop (magazine non-empty, no L2 depot refill, interrupts disabled/preemption-safe kernel context).
  * **Measurement Method:** Serialized cycle measurement (`CPUID` + `RDTSC` before; `RDTSCP` + `LFENCE` after) averaged over $1,000,000$ loop iterations with compiler optimization barriers (`core::hint::black_box`), subtracting calibrated empty-loop overhead.
  * **Required Percentiles:** Report `min`, `p50`, `p95`, `p99`, and `p99.9` separately for L1 Magazine Hit vs. L2 Depot Refill vs. AFPM Slow Path.
* **Required Tests & Benchmarks:**
  * `bench_metadata_footprint` (Stage 7) and `bench_aome_l1_cycles` (Stage 7); currently `afpm::tests::test_arbitrary_size_allocation_no_buddy_waste` verifies zero $2^N$ rounding waste (`FOUNDATION VERIFIED`).

---

### `AIMA-REQ-P3` — Memory Safety by Construction
* **Statement:** AIMA shall detect and contain spatial and temporal memory safety violations (Use-After-Free, Double-Free, Heap Buffer Overrun) natively within the object and frame engines.
* **Traceability:** `AOME` (`GenerationalQuarantine`, `CANARY_MAGIC`, out-of-band bitfields), `AFPM` (guard extents, zero-on-alloc scrubbing), `HAL` (W^X / NX enforcement hooks, ARM MTE bindings when present).
* **Design Constraints:**
  * Freed objects must enter an epoch-delayed quarantine window before reuse.
  * Double-free detection must occur via out-of-band state tracking without dereferencing user payload memory.

#### Mandatory Specification 3A — 64-Bit Canary Collision & Detection Limitations
* **Mechanism:** AOME places a 64-bit boundary canary (`0xABA7_0CAF_EBAB_E001` baseline / per-boot randomized XOR-salted token in Stage 3+) adjacent to guarded object allocations.
* **Collision Probability:** Under uniform random 64-bit corruption, the false-negative collision probability is $2^{-64} \approx 5.42 \times 10^{-20}$.
* **Explicitly Documented Detection Limitations:**
  1. *Non-Linear / Strided Arbitrary Writes:* A stray pointer or indexed write that jumps past the canary boundary without modifying the 8-byte canary word will not be detected by the canary check alone.
  2. *Out-of-Bounds Reads (Information Disclosure):* Canaries detect boundary *writes* upon check/free; they do not prevent or detect out-of-bounds *reads* (mitigated separately by page guard bands or hardware MTE).
  3. *Temporal Detection Delay:* Without hardware memory tagging (MTE/CHERI), software canary verification is synchronous on `aome_free()` or `aome_verify_canary()`, meaning corruption occurring mid-lifetime is detected at verification/deallocation time rather than on the exact faulting store instruction.
  4. *Known-Plaintext Bypass:* If an attacker leaks a static canary value via an unmitigated info-leak, they could rewrite the canary during a linear overflow. Stage 3+ must derive per-cache randomized canary secrets XORed with object address.
* **Required Tests & Benchmarks:**
  * `aome::tests::test_double_free_rejection`, `aome::tests::test_canary_corruption_detection`, `aome::tests::test_uaf_interception` (`FOUNDATION VERIFIED`); Stage 3/7 fuzzing and exploit battery.

---

### `AIMA-REQ-P4` — Platform Adaptability (`16MB–256TB` Profiles)
* **Statement:** AIMA shall adapt cleanly from resource-constrained embedded microkernels (`16 MB`) to multi-socket exascale memory systems (`256 TB`) without altering core engine logic.
* **Traceability:** `AFPM` (configurable extent bitmatrix depth & PFN bit-width), `AOME` (tunable magazine capacity & quarantine window), `ANME` (UMA bypass vs. full multi-node matrix), `HAL`.

#### Mandatory Specification 4A — Separate Platform Compatibility Profiles

| Profile ID | Profile Name | RAM Envelope | CPU / Topology | AFPM Extent Config | AOME Quarantine / Mag | ANME Behavior | HAL Paging Target |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`PROF-EMB-16M`** | Embedded / Microkernel | `16 MB – 512 MB` | Single-core / 2–4 core UMA | 4KB frames, 2-level radix bitmap, static pool cap | Magazine cap = `8`, compact quarantine depth = `16` | **Direct UMA Bypass** (0 overhead, static local node 0) | ARMv8 4KB / RISC-V Sv39 / x86-64 PML4 |
| **`PROF-STD-4T`** | Workstation & Cloud Server | `512 MB – 4 TB` | 4–256 cores, 1–4 NUMA sockets | 4KB / 64KB / 2MB extents, 3-level radix bitmatrix | Magazine cap = `32`, epoch quarantine = `4` cycles | Full ACPI SRAT/SLIT distance matrix + hot/cold tracking | x86-64 PML4/PML5 / ARM64 VMSA / RISC-V Sv48 |
| **`PROF-EXA-256T`** | Exascale & CXL Disaggregated | `4 TB – 256 TB` | 256–4,096+ cores, multi-socket + CXL fabrics | 4KB / 2MB / 1GB gigapage extents, 40-bit+ PFN, sharded per-socket arenas | Magazine cap = `64`, per-node L2 depot, hardware MTE if supported | Full HMAT + CXL.mem tiering, autonomous background migration | x86-64 PML5 (57-bit) / RISC-V Sv57 / ARM64 52-bit LVA |

* **Design Constraints:** Profile selection must occur via compile-time configuration features and runtime HAL topology sizing without code duplication.
* **Measurable Acceptance Criteria:** Successful compilation and test pass under synthetic memory budgets matching `16 MB`, `16 GB`, and simulated `256 TB` PFN addressing ranges.

---

### `AIMA-REQ-P5` — Modularity & Strict HAL Separation
* **Statement:** AFPM, AOME, and ANME shall maintain strictly decoupled responsibilities and interact exclusively through versioned engine contracts and the `HardwareAbstractionLayer` trait.
* **Traceability:** `src/lib.rs`, `src/afpm/mod.rs`, `src/aome/mod.rs`, `src/anme/mod.rs`, `src/hal/mod.rs`, `docs/ENGINE_INTERFACE_CONTRACTS.md`.
* **Design Constraints:**
  * `afpm` shall never import `aome` internal cache structures.
  * `aome` shall acquire raw backing extents exclusively through `afpm` interfaces.
  * Hardware-specific operations (MMU page tables, TLB invalidations, atomic CAS, `RDTSC`) are prohibited inside engine core logic and must route through `HAL`.
* **Measurable Acceptance Criteria:**
  * Host simulation tests compile and pass using `HostHal` without privileged CPU instructions.
  * `tests/integration_tests.rs` validates cross-engine flow (`ANME -> AFPM -> AOME`).

---

### `AIMA-REQ-P6` — SMP & Exascale Scalability
* **Statement:** Memory operations across hundreds or thousands of logical cores shall scale without global allocator lock contention.
* **Traceability:** `AFPM` (per-socket sharded extent arenas), `AOME` (per-CPU lockless L1 magazines + lock-free depot), `ANME` (RCU-style topology reads), `HAL` (atomic primitives).
* **Design Constraints:**
  * Zero global mutexes or spinlocks acquired on L1 magazine allocation/free paths.
  * Cross-socket NUMA migration must batch TLB shootdowns to avoid IPI storms.
* **Measurable Acceptance Criteria:**
  * Multi-threaded concurrency benchmarks (Stage 7) demonstrating linear scaling across $1 ightarrow N$ host cores without lock-convoy degradation.
  * Currently `DESIGN TARGET (UNVERIFIED)` for 1,024-core scalability; `FOUNDATION VERIFIED` for per-CPU magazine data structure isolation.

---

### `AIMA-REQ-P7` — Long-Term Extensibility (CXL & Persistent Memory)
* **Statement:** AIMA shall cleanly support disaggregated CXL memory fabrics and byte-addressable Persistent Memory (PMEM/NVDIMM) while gracefully degrading on hardware without those capabilities.
* **Traceability:** `AFPM` (`MemoryZone::CxlFar`, `MemoryZone::HighBandwidth`), `ANME` (`MemoryTier::FarCxl`, dynamic tier migration), `HAL` (ACPI/PCIe discovery).

#### Mandatory Specification 7A — CXL & Persistent Memory Capability Detection & Fallback Policy
* **Strict Honesty Rule:** Unsupported hardware features MUST NEVER be reported as active or hardware-accelerated.
* **Hardware Capability Detection Sequence (Boot-Time via HAL):**
  1. **CXL Detection:** Inspect ACPI `CEDT` (CXL Early Discovery Table) and `HMAT` (Heterogeneous Memory Attribute Table), followed by PCIe Extended Capability `DVSEC` (Designated Vendor-Specific Extended Capability, Vendor ID `0x1E98`) for `CXL.mem` capability flags.
  2. **Persistent Memory (PMEM/NVDIMM) Detection:** Inspect ACPI `NFIT` (NVDIMM Firmware Interface Table) and UEFI `EFI_PERSISTENT_MEMORY` (`Type 14`) memory map descriptors.
  3. **Hardware Tagging Detection:** Query CPUID / ID_AA64PFR1_EL1 for ARM MTE or x86 memory protection extensions.
* **Unsupported-Device Fallback Behavior:**
  * *No CXL Hardware Detected:* `ANME` disables `FarCxl` hardware tiering, marks `CxlCapability = Unsupported`, and routes all allocations through `LocalDdr5` / `RemoteUpi` (or UMA bypass on single-socket systems).
  * *No Persistent Memory (NFIT) Detected:* PMEM zones remain unpopulated (`0 bytes`), returning `AimaError::OperationNotSupported("PMEM hardware not present")` if explicitly requested by drivers.
  * *No Hardware MTE Detected:* `AOME` enforces software-based `0xABA7_0CAF_EBAB_E001` boundary canaries and epoch quarantine without claiming hardware tag acceleration.

---

## 3. Master Acceptance Matrix

| Req ID | Principle | Linked Modules | Design Constraints | Acceptance Gate / Metric | Required Tests / Benchmarks | Current Status |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`AIMA-REQ-P1`** | Original Design | All (`afpm`, `aome`, `anme`, `hal`) | Zero copied kernel code; zero external crates | Clean-room audit pass; provenance cited | `cargo xtask verify`; `ORIGINALITY_AND_PROVENANCE_AUDIT.md` | **FOUNDATION VERIFIED** |
| **`AIMA-REQ-P2`** | Low Overhead | `afpm`, `aome`, `anme`, `hal` | Out-of-band metadata; no fast-path global locks | Metadata $\le 0.42\%$ RAM; L1 hit $\le 11$ cycles ($p50$) | `test_arbitrary_size_allocation_no_buddy_waste`; Stage 7 `bench_metadata_footprint`, `bench_aome_l1_cycles` | **TARGET DEFINED / PARTIAL UNIT PASS** |
| **`AIMA-REQ-P3`** | Memory Safety | `aome`, `afpm`, `hal` | Quarantine ring; 64-bit boundary canary; limitations documented | 100% UAF/double-free/canary detection in test suite | `test_double_free_rejection`, `test_canary_corruption_detection`, `test_uaf_interception` | **FOUNDATION VERIFIED** (Core checks) / Stage 3 Fuzz Pending |
| **`AIMA-REQ-P4`** | Adaptability | `afpm`, `aome`, `anme`, `hal` | Distinct `16MB`, `4TB`, `256TB` platform profiles | Boot & pass across all 3 profiles in QEMU/Host | Profile-parameterized unit & QEMU memory-map tests (Stage 2–8) | **SPECIFIED / STANDBY** |
| **`AIMA-REQ-P5`** | Modularity | `lib.rs`, `hal`, all engines | Strict API boundaries; zero direct hardware calls in engines | Compiles with `HostHal`; zero circular deps | `test_host_hal_interface`, `test_cross_engine_coordination_pipeline` | **FOUNDATION VERIFIED** |
| **`AIMA-REQ-P6`** | Scalability | `afpm`, `aome`, `anme` | Per-CPU magazines; sharded arenas; batched TLB | Linear multi-core scaling; zero fast-path lock contention | Multi-threaded contention benchmark (Stage 7) | **DESIGN TARGET (UNVERIFIED)** |
| **`AIMA-REQ-P7`** | Extensibility | `anme`, `afpm`, `hal` | Explicit ACPI/PCIe detection; graceful fallback on unsupported HW | Truthful capability reporting; clean fallback without panic | `test_heterogeneous_topology_and_tiering`; Stage 4/8 unsupported-HW QEMU tests | **SPECIFIED / PARTIAL UNIT PASS** |

---

## 4. Mandatory Governance Rule

No AIMA engine implementation (`AFPM`, `AOME`, or `ANME`) may claim verified compliance until every requirement ID (`AIMA-REQ-P1` through `AIMA-REQ-P7`) transitions from `DESIGN TARGET (UNVERIFIED)` to `BENCHMARK PROVEN` or `VERIFIED` with reproducible empirical logs attached to `BUILD_AND_VERIFICATION_REPORT.md`. Any future external OS integration remains strictly optional and requires separate explicit authorization.
