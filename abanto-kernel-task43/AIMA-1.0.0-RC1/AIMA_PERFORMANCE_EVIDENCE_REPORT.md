# AIMA — Performance Evidence & Resource Accounting Report

**Document Type:** Independent Performance, Overhead, & Scalability Evidence Audit  
**Audit Date:** 2026-12-12  
**Measurement Environment:** Linux 4.19.0-gvisor `x86_64`, 2 vCPUs, 4,096 MiB RAM, `rustc 1.100.1` (`--release` / `opt-level = 3`), `HostSimulatedHal` (`SparsePhysRam`).  
**Epistemic Rule:** All numbers below reflect **user-space host simulation** on OS threads. No bare-metal CPU cycle targets (`11` cycles / `25` cycles) or hardware TLB/MMU latency targets are claimed as proven.

---

## 1. Reproducible Benchmark Results (`cargo xtask bench`)

### 1.1 AFPM Frame Allocator Scaling (`1K` – `10M` Ops, `4,096` Frames = `16 MiB`)
| Operations | Elapsed (ms) | Mean ns/op | Throughput (Mops/s) | p50 | p95 | p99 | AFPM Metadata % |
| :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| 512 | 0.02 ms | 39.10 ns | 25.57 Mops/s | 38 ns | 38 ns | 38 ns | 0.2015% |
| 9,728 | 0.32 ms | 33.06 ns | 30.25 Mops/s | 32 ns | 33 ns | 33 ns | 0.2015% |
| 99,840 | 3.95 ms | 39.54 ns | 25.29 Mops/s | 33 ns | 49 ns | 179 ns | 0.2015% |
| 999,936 | 71.61 ms | 71.62 ns | 13.96 Mops/s | 34 ns | 62 ns | 103 ns | 0.2015% |
| 9,999,872 | 818.82 ms | 81.88 ns | 12.21 Mops/s | 59 ns | 64 ns | 85 ns | 0.2015% |

* **Methodology Caveat:** `bench_afpm_scale` cycles batches of 256 single-frame alloc/free pairs in a tight pre-warmed loop over 4,096 contiguous frames (`Zeroed` flag off, single-threaded, no mixed fragmentation or multi-zone filtering). Under mixed zones, `F-07` rejects valid zones prematurely; under arbitrary sparse holes across 128+ TiB physical spans, `F-08` prevents arena construction.

### 1.2 Direct Single-Thread AOME Magazine Cycling (`64 B`, Warm CPU 0 Magazine, No Outer Lock)
| Operations | Elapsed (ms) | Mean ns/op | Throughput (Mops/s) | p50 | p95 | p99 | Magazine Hit Rate |
| :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| 960 | 0.04 ms | 42.21 ns | 23.69 Mops/s | 30 ns | 36 ns | 36 ns | 93.33% (`448 / 480`) |
| 9,984 | 0.33 ms | 32.69 ns | 30.59 Mops/s | 31 ns | 32 ns | 33 ns | 99.36% (`4,960 / 4,992`) |
| 99,968 | 3.31 ms | 33.07 ns | 30.24 Mops/s | 31 ns | 33 ns | 34 ns | 99.94% (`49,952 / 49,984`) |
| 1,000,000 | 33.42 ms | 33.42 ns | 29.92 Mops/s | 32 ns | 34 ns | 35 ns | 99.99% (`499,968 / 500,000`) |
| 10,000,000 | 379.41 ms | 37.94 ns | 26.36 Mops/s | 30 ns | 33 ns | 34 ns | >99.99% (`4,999,968 / 5,000,000`) |

* **Critical Discrepancy (`F-05`):** Calling through the public unified `AimaEngine::alloc_object` / `free_object` API (instead of raw single-threaded `AomeEngine`) drops performance to `109.1 ns/op` at 1 thread and **collapses to `26,415.6 ns/op` (`0.038 Mops/s`) at 4 threads** due to the outer global `self.anme.lock()`.

### 1.3 ANME Policy Selection & Simulated VMM COW Cycles
* **ANME `LocalFirst` 4-Node Round-Robin (`bench_anme_numa_policy`):** `134.69 ns/op` (`10K`), `129.13 ns/op` (`100K`), `144.61 ns/op` (`1M`, `6.91 Mops/s`). *Note:* Acquires single global `anme` lock on `HostSimulatedHal` virtual nodes.
* **Simulated VMM COW (`bench_vmm_cow_cycles`):** `1,420.4 ns/cycle` (`1,000` cycles, `5,000` simulated TLB counters) and `1,351.0 ns/cycle` (`10,000` cycles, `50,000` simulated TLB counters). Reflects `BTreeMap` `SparsePhysRam` map lookups on host rather than hardware `CR3`/`INVLPG`/IPI shootdowns.

### 1.4 Multi-Thread `AimaEngine` SMP Scaling (`audit_verification_tests.rs`, `--release`)
| Benchmark Variant | 1 Thread | 2 Threads | 4 Threads | Bottleneck Cause |
| :--- | :---: | :---: | :---: | :--- |
| `AimaEngine::alloc/free_object` (`64 B`) | **109.1 ns/op** (`0%` cont.) | **410.7 ns/op** (`53.3%` `anme` cont.) | **26,415.6 ns/op** (`95.0%` `anme` cont.) | Global `self.anme.lock()` wraps per-CPU magazines (`F-05`) |
| Isolated `TaggedAtomicStack` (`256` slots) | **16.0 ns/op** | **285.7 ns/op** | **269.0 ns/op** | Single shared cache-line head CAS across 2 vCPUs |

---

## 2. Metadata Overhead Accounting (`<= 0.42%` Target vs. Reality)

Charter Specification 2A (`ABANTO_K_CORE_ENGINEERING_PRINCIPLES.md:48-55`) defines:
$$\text{Overhead \%} = \frac{\text{Bytes}(\text{AFPM}) + \text{Bytes}(\text{AOME}) + \text{Bytes}(\text{ANME})}{\text{Total Usable Physical RAM}} \times 100$$

1. **Measured AFPM Component Only (`16 MiB` / `4,096` Frames):**
   * `entries`: `4,096 * 8 B = 32,768 B` (`0.1953%` of RAM)
   * `RadixBitmatrix` (3 levels): `(64 + 1 + 1)` u64 words? Measured exact `meta_bytes = 33,808 B` (**`0.2015%`** of `16,777,216 B` RAM).
2. **Unaccounted AOME + ANME Host-Heap Metadata (Excludes Total Ratio Verification):**
   * `AfpmArena::stats().metadata_bytes` measures **only** `AFPM` (`entries + bitmatrix`) and excludes `AFPM` dynamic `overflow_spans` / `overflow_refcounts` (`BTreeMap`) AND excludes **all** `AOME` metadata (`SlabPage`: `Vec<usize>` `requested_sizes`, `Vec<u64>` `expected_canaries`, `Vec<u64>` `object_ids`, `Vec<u32>` `refcounts`, `[u64; 4]` bitmaps, `large_objects` `BTreeMap`, `GenerationalQuarantine` `VecDeque + HashSet`) AND `ANME` heap allocations.
   * For example, on a slab holding `256` x `16 B` objects (`4,096 B` RAM), `SlabPage`'s per-slot vectors alone store `requested_sizes` (`8 B`) + `expected_canaries` (`8 B`) + `object_ids` (`8 B`) + `refcounts` (`4 B`) = **`28 B/slot` (>175% of a 16 B object's size, or ~175% of that 4 KiB page!)** when fully allocated in host RAM — far exceeding `0.42%` if small-slab allocations occupy a large fraction of RAM!
   * Therefore, while **`AFPM` structural metadata alone stays near `~0.20%` on dense contiguous arenas**, whole-system metadata $\le 0.42\%$ per Formula 2A is **NOT proven** and is exceeded under dense small-object `AOME` workloads.

---

## 3. Fragmentation Accounting

* **Internal Waste (Class Geometry `src/aome/size_class.rs:7-15`):** Verified exhaustively across `1..=4096 B` (`test_size_classes_bounded_internal_fragmentation`): `<25%` across `33..=4096 B` (`<20%` across typical classes), zero power-of-two rounding waste for multi-frame `AFPM` extents (`e.g. 7-frame = 28 KiB`, `512-frame = 2 MiB`).
* **Large-Object External Overhead:** Requests `> 4096 B` round up to 4 KiB frame multiples (`(bytes + 4095) / 4096`), capped by `usize` overflow bug `F-10` near `usize::MAX`.
* **External Arena Fragmentation:** Verified bidirectional coalescing in `test_afpm_split_coalesce_shrink_and_relocate` and `audit_randomized_afpm_conservation_and_integrity_stress` (`25,000` randomized ops returned `4096 / 4096` frames with 100% coalescing).

---

## 4. Comparative Baseline Policy Check

* No unsubstantiated `1,000,000x` speedup or comparative Linux/Windows benchmark claims exist in `src/` or `benches/aima_benchmarks.rs`. Historical design documentation targets (`11 cycles`, `<0.42%`) must remain labeled `DESIGN TARGET (UNVERIFIED)` on bare metal.
