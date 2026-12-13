# AIMA — Independent Final Engineering Audit Report

**Project:** ABANTO Independent Memory Architecture (`abanto-independent-memory/`, generator `abanto-independent-memory.py`)  
**Audit Date:** 2026-12-12  
**Audit Scope:** Strict read-only inspection, adversarial verification (`tests/audit_verification_tests.rs`), multi-scale benchmarking (`cargo xtask bench`), and SHA-256 baseline verification across all 16 Rust source modules (`5,809` lines), 9 C ABI headers, build manifests, and 38 architecture/verification documents.  
**Toolchain & Host Environment:** `rustc 1.100.1 (20ddd0171 2026-11-25)`, `gcc` (C11 syntax check), `Linux 4.19.0-gvisor x86_64`, 2 vCPUs, 4,096 MiB RAM.

---

## Final Audit Verdict

**`AUDIT FAILED — CRITICAL/HIGH FINDINGS`**

### Verdict Rationale
1. **Six Reproducible `High` Engineering Findings (Plus 6 `Medium`, 2 `Low`):** Despite passing all existing baseline unit/integration tests and maintaining clean isolation, line-by-line inspection and adversarial verification tests exposed six `High`-severity functional, correctness, ABI-completeness, safety-boundary, and scalability defects:
   - **`F-01` [HIGH]:** Complete C FFI ABI contract in `include/aima/*.h` and `Makefile`/`CMakeLists.txt` has **zero** implemented `#[no_mangle] extern "C"` symbols or `staticlib`/`cdylib` crate outputs.
   - **`F-02` [HIGH]:** `VmmAddressSpace::unmap_region()` leaks orphan `VmRegionKind::Guard` entries, permanently blocking subsequent remapping of those addresses with `RegionOverlap`.
   - **`F-03` [HIGH]:** `VmmAddressSpace::share_region_cow()` mutates parent PTEs and increments AFPM physical refcounts non-atomically before allocation completion, leaving corrupt partial COW state and leaked refcounts upon mid-region OOM.
   - **`F-04` [HIGH]:** `AimaEngine::reclaim_empty_slabs()` hardcodes `NumaNodeId(0)`, failing with `InvalidAddress` when reclaiming empty slabs allocated on NUMA Node `>= 1`.
   - **`F-05` [HIGH]:** `AimaEngine::alloc_object()` and `free_object()` acquire the coarse global `self.anme` lock around `self.aome`, completely serializing per-CPU lockless magazines (`26,415.6 ns/op` at 4 threads vs. `109.1 ns/op` at 1 thread — **242x regression**, **95.0% `anme` lock contention**).
   - **`F-06` [HIGH]:** AOME `expected_canaries` live out-of-band in host heap `Vec<u64>` rather than trailing physical object bytes, failing to detect physical heap-buffer overruns across adjacent slab padding or neighbor slots.
2. **Unverified Bare-Metal & Hardware Claims:** Current validation executes exclusively under `HostSimulatedHal` (`SparsePhysRam`, `std::thread`) inside a 2-vCPU user-space Linux/gVisor container. Bare-metal CPU cycle targets (`<= 11` / `<= 25` cycles), whole-system RAM overhead (`<= 0.42%` including AOME/ANME/VMM), real CR3/MMU execution, hardware IRQ masking (`cli`/`sti`), real ACPI/CXL/PMEM firmware tables, and >4-core bare-metal SMP scaling remain **unverified** (see `AIMA_UNVERIFIED_FEATURES.md`).

---

## 1. Strict Independence, Provenance, & SHA-256 Baseline Integrity

| Check | Outcome | Empirical Proof |
| :--- | :--- | :--- |
| External OS/Kernel isolation (`PROJECT_BASELINE_SHA256SUMS.txt`) | **PASS (22/22 OK)** | `sha256sum -c abanto-independent-memory/docs/PROJECT_BASELINE_SHA256SUMS.txt` exited `0`. |
| AIMA generated artifact integrity (`MANIFEST.sha256`) | **PASS (68/68 OK)** | `env -C abanto-independent-memory sha256sum -c MANIFEST.sha256` & `python3 abanto-independent-memory.py --verify` exited `0`. |
| External dependencies (`Cargo.toml`) | **PASS (0 crates)** | `[dependencies]` is empty (`0` third-party Rust crates); `[workspace]` contains only `.` and `xtask`. |
| C11 header syntax check (`include/aima/*.h`) | **PASS (`C_HEADERS_SYNTAX_OK`)** | `gcc -std=c11 -Wall -Wextra -Werror -pedantic -Iinclude -fsyntax-only` compiled all 8 headers cleanly. |
| Workspace test gate (`cargo test --workspace`) | **PASS (34/34 tests)** | 13 unit tests + 11 integration tests + 10 audit verification tests all passed. |

---

## 2. Subsystem Audit Summary

| Subsystem | Source Files | LOC | Highest Finding | Assessment Summary |
| :--- | :--- | :---: | :---: | :--- |
| **AFPM** | `src/afpm/{mod,bitmatrix,discovery,entry}.rs` | 1,854 | `Medium` (`F-07`, `F-08`) | Conservation, coalescing, shrink, relocate, and 12-bit integrity tags work cleanly within contiguous node arenas; mixed-zone first-fit search prematurely returns `UnsupportedZone` (`F-07`), and dense `Vec<AfpmFrameEntry>` materialization across sparse holes prevents multi-TiB sparse arenas (`F-08`). |
| **AOME** | `src/aome/{mod,size_class}.rs` | 951 | `High` (`F-06`) | 31 size classes maintain `<25%` (`<20%` above 32 B) worst-case internal waste; single-threaded magazine hit throughput reaches `~26–30 Mops/s`. However, out-of-band canaries miss physical intra-slab overruns (`F-06`), large-object size rounding overflows `usize` near `usize::MAX` (`F-10`), and top-level calls serialize behind global `anme` lock (`F-05`). |
| **ANME** | `src/anme/mod.rs` | 428 | `Medium` (`F-09`, `F-14`) | Policy selection (`StrictNode`, `TierPreferred`, `Interleave`, `LocalFirst`) and live migration preserve data cleanly. However, `allocate_extent()` masks `InvalidSize`/`InvalidAlignment`/`UnsupportedZone` into `OutOfMemory` (`F-14`), `from_hal()` aborts whole-system boot if any node lacks CXL CEDT/DVSEC (`F-09`), and `PhysMemoryKind` omits HBM (`F-09`). |
| **VMM** | `src/vmm/{mod,x86_64_paging}.rs` | 826 | `High` (`F-02`, `F-03`) | PML4/PML5 walk, W^X policy, guard fault blocking, and single-page COW split pass positive tests. However, `unmap_region()` leaks adjacent `Guard` descriptors (`F-02`), `share_region_cow()` corrupts parent state on OOM (`F-03`), `protect_region()` lacks rollback (`F-11`), empty PT frames leak until teardown (`F-11`), and `decode_leaf_pte()` hardcodes `READ` (`F-11`). |
| **SMM** | `src/smm/mod.rs`, `src/error.rs` | 241 | `Medium` (`F-12`) | 64-bit SplitMix64 salted canaries, bounded 256-entry FIFO `SafetyLog`, and `SafetyCounters` pass unit tests cleanly; inherits AOME out-of-band canary limitation (`F-06`). |
| **SMP** | `src/smp/mod.rs` | 310 | `High` (`F-05`) | Contains the only `unsafe` blocks in the crate (4 lines total, zero `#![forbid(unsafe_op_in_unsafe_fn)]` violations) and a 64-bit ABA-tagged lock-free stack. However, `PreemptIrqState` tracks nesting per-lock instead of hardware IRQs, spinning uses `std::thread::yield_now()`, and `AimaEngine` serializes AOME fast paths (`F-05`). |
| **MON** | `src/mon/mod.rs` | 279 | `Medium` (`F-12`) | Atomic counters + CAS peak tracker + zero-overhead `Disabled` path operate cleanly; toggling `Disabled -> Detailed` drifts `active_bytes` underflow to `0` (`F-12`). |
| **HAL & Facade** | `src/hal/mod.rs`, `src/lib.rs`, `include/aima/*.h` | 655 | `High` (`F-01`, `F-04`) | `HostSimulatedHal` models `SparsePhysRam` up to 128+ TiB cleanly; `reclaim_empty_slabs()` hardcodes `NumaNodeId(0)` (`F-04`), and C FFI ABI symbols declared in 9 headers are completely absent (`F-01`). |

---

## 3. Complete Finding Registry

### `F-01` [HIGH] — C FFI ABI Contract Declared Without Any Implemented Symbols or Static/Dynamic Library Target
* **Affected Component:** `include/aima/{aima,afpm,aome,anme,hal,mon,smm,smp,vmm}.h`, `Cargo.toml:19-22`, `Makefile:14-31`, `CMakeLists.txt:27-31`, `src/lib.rs`
* **Evidence:** Eight C headers declare complete `extern "C"` C11 functions (e.g., `afpm_alloc_frames`, `aome_cache_create`, `aome_alloc`, `aima_vmm_map_region`, `aima_smp_lock_acquire`, `aima_mon_get_snapshot`). Source search via `grep -rnE 'no_mangle|extern "C"' abanto-independent-memory/src` returns **zero matches**. `Cargo.toml` defines `[lib]` as Rust `rlib` only (no `staticlib` or `cdylib`), and `Makefile:29-30` archives an empty `.placeholder` file into `build/lib/libaima.a`.
* **Reproduction Method:** Compile C headers cleanly (`gcc -std=c11 -Iinclude -fsyntax-only` passes), then attempt to link any C object calling `aima_subsystem_init()` or `afpm_alloc_frames()` against `build/lib/libaima.a` or `cargo build --release` output — linking fails with undefined symbol references.
* **Recommended Correction:** Add `crate-type = ["rlib", "staticlib", "cdylib"]` to `Cargo.toml`, implement a dedicated `#![no_mangle]` C FFI adapter module bridging C handles/status codes (`aima_status_t`) to Rust engines, update `Makefile`/`CMakeLists.txt` to link Cargo's static archive, and add a C smoke-link test in `xtask verify`.

### `F-02` [HIGH] — `VmmAddressSpace::unmap_region()` Leaks Adjacent `VmRegionKind::Guard` Descriptors
* **Affected Component:** `src/vmm/mod.rs:176-198` (`map_region`), `src/vmm/mod.rs:204-238` (`unmap_region`)
* **Evidence:** When `guard_edges == true`, `map_region()` inserts three separate entries into `self.regions`: leading `VmRegionKind::Guard` `[start - 4096, start)`, payload `[start, start + size)`, and trailing `VmRegionKind::Guard` `[start + size, start + size + 4096)`. However, `unmap_region(..., start)` searches solely for `r.start == start` (`line 213`), removes only the payload descriptor (`line 225`), and leaves both adjacent `Guard` entries orphaned inside `self.regions`.
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_repro_f02_vmm_unmap_leaks_guard_regions`: call `map_region(..., va, 4096, ..., guard_edges=true)`, call `unmap_region(..., va)`, then call `map_region(..., va, 4096, ..., guard_edges=true)` again -> fails with `Err(AimaError::RegionOverlap)`.
* **Recommended Correction:** Either track `guard_edges: bool` (or paired guard bounds) inside the owning `VmRegion`, or have `unmap_region()` inspect and remove matching immediately adjacent `VmRegionKind::Guard` descriptors (`r.end() == region.start.0` and `r.start.0 == region.end()`) atomically with payload removal.

### `F-03` [HIGH] — `VmmAddressSpace::share_region_cow()` Non-Atomic Partial Mutation & Refcount Leak on OOM
* **Affected Component:** `src/vmm/mod.rs:286-341` (`share_region_cow`)
* **Evidence:** Inside the per-page loop (`lines 308-328`), for each page `i`, the code unconditionally increments `arena.inc_ref(pfn)` (`line 314`), sets `cow_perms` on the parent PTE (`line 318`), and then attempts `dst.backend.map_page(hal, arena, d_va, pfn, cow_perms)` (`line 319`). If `dst.backend.map_page` returns `Err(OutOfMemory)` while allocating an intermediate `dst` page-table frame, the loop aborts immediately with `?` without restoring already-processed parent PTEs or decrementing incremented `AFPM` physical refcounts.
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_repro_f03_vmm_cow_partial_oom_non_atomic_state`: exhaust free frames after parent maps a 2-page region and invoke `share_region_cow` targeting a disjoint `dst` PML4 subtree (`0x0000_0080_0000_0000`) -> returns `Err(AimaError::OutOfMemory)`, yet parent page `0` retains `VmPermissions::COW` and `refcount == 2`, causing frame leak even after both spaces call `teardown()`.
* **Recommended Correction:** Perform `dst.backend.map_page` before mutating parent PTEs and track committed `(parent_va, dst_va, pfn)` entries in a rollback vector (or pre-allocate/reserve required page-table frames first); upon any mid-loop error, unmap `dst` pages already created, decrement `arena` refcounts, and restore original parent permissions before returning `Err`.

### `F-04` [HIGH] — `AimaEngine::reclaim_empty_slabs()` Hardcodes `NumaNodeId(0)` for Multi-NUMA Systems
* **Affected Component:** `src/lib.rs:272-276` (`AimaEngine::reclaim_empty_slabs`), `src/aome/mod.rs:731-752` (`AomeEngine::reclaim_empty_slabs`)
* **Evidence:** `AimaEngine::alloc_object()` (`src/lib.rs:170-173`) acquires backing slabs from the calling CPU's home NUMA arena (`home = anme.cpu_home_node(cpu)` -> `anme.arena_mut(home)`). However, `AimaEngine::reclaim_empty_slabs()` passes only `&mut self.anme.lock().arena_mut(NumaNodeId(0))?` to `aome.reclaim_empty_slabs(arena)`. When `reclaim_empty_slabs` calls `arena.deallocate(slab.extent.base_pfn)`, any empty slab allocated on Node `>= 1` falls outside Node 0's PFN range and returns `Err(AimaError::InvalidAddress)`, leaving `self.slabs[sid]` already `.take()`n (permanently leaking the physical slab extent!).
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_repro_f04_multi_numa_reclaim_empty_slabs_fails`: construct 2-node NUMA HAL, switch to `CpuId(1)`, allocate & free 128-byte object, drain CPU 1 magazine, call `engine.reclaim_empty_slabs()` -> returns `Err(AimaError::InvalidAddress)`.
* **Recommended Correction:** Route each slab deallocation through `anme.deallocate_extent(slab.extent)` (using `slab.extent.node_id` or passing `&mut AnmeEngine`) instead of a single `AfpmArena`, and only remove the slab slot after `deallocate_extent` succeeds.

### `F-05` [HIGH] — Coarse Outer `self.anme` Lock Serializes AOME Per-CPU Magazines Across All Cores
* **Affected Component:** `src/lib.rs:167-175` (`alloc_object`), `src/lib.rs:200-206` (`free_object`), `benches/aima_benchmarks.rs:228-237`
* **Evidence:** Even when an allocation or free hits a thread's local `CpuId` magazine without requiring any backing slab or NUMA frame operation, `AimaEngine::alloc_object()` and `free_object()` unconditionally acquire `self.anme.lock()` (global `IrqTicketLock<AnmeEngine>`) *around* `self.aome.lock()`. Empirical release measurements (`audit_smp_scaling_and_metadata_accounting_report`) demonstrate severe lock convoy degradation:
  * **1 Thread:** `109.1 ns/op`, `anme_contended = 0 / 20,000`
  * **2 Threads:** `410.7 ns/op` (**3.76x slower**), `anme_contended = 21,334 / 40,000` (`53.3%`)
  * **4 Threads:** `26,415.6 ns/op` (**242x slower**), `anme_contended = 75,995 / 80,000` (`95.0%`)
  * Note also that `benches/aima_benchmarks.rs:228` reported `aome.stats().contended_acquisitions = 0/200000`, obscuring the outer `anme` lock bottleneck that caused `27,024–29,986 ns/op`.
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_smp_scaling_and_metadata_accounting_report` and `cargo xtask bench`.
* **Recommended Correction:** Partition `AomeEngine` into genuinely independent per-CPU L1 caches (protected by per-CPU IRQ/preemption guards or TLS/sharded slots) plus a sharded per-class/per-node L2 depot, locking the target NUMA node `AFPM` arena *only* on magazine + depot misses requiring slab allocation/reclamation.

### `F-06` [HIGH] — Out-of-Band AOME Canaries Do Not Detect In-RAM Physical Buffer Overruns
* **Affected Component:** `src/aome/mod.rs:162, 545-548`
* **Evidence:** `SlabPage::expected_canaries: Vec<u64>` lives solely in out-of-band Rust heap vectors (`SlabPage`), while zero canary bytes are placed after `requested_bytes` inside the physical RAM slot (`backing_phys`). While the safe wrapper `write_payload()` checks `offset + len <= requested_bytes`, raw stores via `hal.phys_write()` or future kernel/C pointer writes past `requested_bytes` into unused slot padding or neighboring slots leave `expected_canaries` intact and pass `free_object()` undetected.
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_repro_f06_aome_out_of_band_canary_physical_overflow_blindness`: allocate 17 bytes with `AomeObjectFlags::CANARY_GUARD`, write `0xDEAD_DEAD_DEAD_DEAD` at `backing_phys + 17`, call `free_object()` -> returns `Ok(())`.
* **Recommended Correction:** Retain out-of-band expected tokens (`expected_canaries`) *and* write/verify a physical boundary trailer canary inside `[backing_phys + requested_bytes .. backing_phys + requested_bytes + 8]` whenever `CANARY_GUARD` is active (sizing effective slot requirement as `requested_bytes + 8`), verifying both physical trailer and out-of-band token on `free` / `verify_live_handle`.

### `F-07` [MEDIUM] — `AfpmArena::allocate()` Rejects Mixed-Zone Arenas After Unfiltered Radix First-Fit Search
* **Affected Component:** `src/afpm/mod.rs:424-434` (`AfpmArena::allocate`)
* **Evidence:** `allocate()` searches `bitmatrix.find_contiguous_run(...)` first with no zone filter, then inspects `self.entries[start_idx].zone()`. If the first free run belongs to a different `MemoryZone`, `allocate()` fails immediately with `Err(AimaError::UnsupportedZone)` rather than scanning subsequent runs in the arena.
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_repro_f07_afpm_mixed_zone_first_fit_rejection`.
* **Recommended Correction:** Maintain per-zone bitmatrices or advance the radix search cursor past runs whose `zone() != req_zone` until either a matching zone extent succeeds or the arena ends.

### `F-08` [MEDIUM] — `AfpmArena::from_hal_descriptors()` Materializes Dense Entry Arrays Across Disjoint Physical Holes
* **Affected Component:** `src/afpm/mod.rs:172-193` (`from_hal_descriptors`)
* **Evidence:** Computing `total_frames = max_pfn - min_pfn` allocates an 8-byte `AfpmFrameEntry` and radix bitmatrix slot for every 4 KiB frame across unpopulated physical address holes. Systems with low DRAM + high MMIO/CXL holes (e.g., DDR at `0..4 GiB` and CXL at `128 TiB`) would attempt multi-terabyte metadata allocations. (Existing test `test_256tb_sparse_address_space_profile` bypasses `AfpmArena` and calls `HostSimulatedHal::phys_write_u64` directly.)
* **Reproduction Method:** Static code inspection of `src/afpm/mod.rs:160-193` & `tests/integration_tests.rs:480-488`.
* **Recommended Correction:** Organize each disjoint usable segment (or chunked 1 GiB/64 MiB physical regions) as independent segment descriptors / sparse radix chunks rather than one flat `[min_pfn .. max_pfn]` vector.

### `F-09` [MEDIUM] — `AnmeEngine::from_hal()` Aborts Entire Boot on Any Uncapable CXL/PMEM Node & Omits HBM Classification
* **Affected Component:** `src/anme/mod.rs:79-115` (`AnmeEngine::from_hal`), `src/hal/mod.rs:24-35` (`PhysMemoryKind`)
* **Evidence:** If any memory descriptor has `PhysMemoryKind::CxlMemory` while `caps.cxl_cedt_dvsec == false`, `from_hal()` fails initialization globally (`return Err(UnsupportedPlatformFeature)`) instead of marking only that node degraded/offline and preserving local DDR nodes. Additionally, `PhysMemoryKind` lacks an `Hbm` variant, making `MemoryTier::Hbm` (`src/anme/mod.rs:12`) unreachable from HAL discovery.
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_repro_f09_f10_f12_f13_edge_findings`.
* **Recommended Correction:** Degrade individual uncapable CXL/PMEM descriptors to `NodeHealth::Offline` with an informational audit warning while still booting healthy DDR nodes, and add `PhysMemoryKind::Hbm`.

### `F-10` [MEDIUM] — `AomeEngine::alloc()` Large-Object Rounding Integer Overflow & Host-Heap Zero/Poison Buffers
* **Affected Component:** `src/aome/mod.rs:344, 404, 465, 564`
* **Evidence:** On large objects (`> 4096 B`), `(bytes + PAGE_SIZE - 1) / PAGE_SIZE` overflows in release builds (wrapping to `0` frames, then misallocating `1` frame cleanly!) or panics in debug builds when `bytes > usize::MAX - 4095`. Furthermore, `ZERO_ON_ALLOC` and `POISON_ON_FREE` allocate dynamic `vec![0u8; ...]` buffers on the host heap.
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_repro_f09_f10_f12_f13_edge_findings` (`usize::MAX` triggers panic in debug).
* **Recommended Correction:** Replace with `bytes.checked_add(PAGE_SIZE - 1).ok_or(AimaError::InvalidSize)? / PAGE_SIZE` (and likewise checked `align.max(PAGE_SIZE)`), and write zero/poison patterns via fixed stack scratch slices (`[u8; 4096]`) rather than heap `Vec`.

### `F-11` [MEDIUM] — VMM Intermediate Page Table Retention, Non-Atomic `protect_region`, Execute-Only Read Bit, & Shared/MMIO COW
* **Affected Component:** `src/vmm/mod.rs:240-296`, `src/vmm/x86_64_paging.rs:188-207, 305-330`
* **Evidence:**
  1. `unmap_page` clears only the leaf PTE, retaining empty PT/PD/PDPT frames until full `teardown()`.
  2. `protect_region` mutates page permissions sequentially without rollback if any PTE lookup fails mid-region.
  3. `decode_leaf_pte()` unconditionally sets `VmPermissions::READ` (`x86_64_paging.rs:190`), misreporting execute-only mappings as `R+X`.
  4. `share_region_cow` allows COW sharing on `VmRegionKind::DeviceMmio` / `Shared` regions rather than restricting COW to `Anonymous` / `CowClone`.
* **Reproduction Method:** Static inspection of `src/vmm/mod.rs:240-341` and `src/vmm/x86_64_paging.rs:188-207`.
* **Recommended Correction:** Enforce region-kind policy checks before `share_region_cow`, restore permissions on `protect_region` errors, reconstruct `READ` cleanly or track SW permission bits, and reclaim zeroed intermediate page tables lazily or during `unmap_region`.

### `F-12` [MEDIUM] — `AimaMonitor` Mode-Toggle Drift (`active_bytes`) & `IrqTicketLock` Non-Hardware Preemption/Spin Simulation
* **Affected Component:** `src/mon/mod.rs:136-175`, `src/smp/mod.rs:14-122`
* **Evidence:** Switching `MonitoringMode` from `Disabled` to `Detailed` mid-run leaves pre-existing allocations unaccounted; freeing them decrements `active_bytes` via `fetch_sub` saturation (`saturating_sub(0)`), corrupting net live-byte metrics (`audit_repro_f09_f10_f12_f13_edge_findings`). Meanwhile, `PreemptIrqState` lives per-lock rather than per-CPU, and `IrqTicketLock::lock()` calls `std::thread::yield_now()` (host-only `std`, incompatible with bare-metal `#![no_std]` interrupt contexts).
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_repro_f09_f10_f12_f13_edge_findings`.
* **Recommended Correction:** Maintain lightweight per-engine live allocation counters (or seed monitor baseline bytes on mode transitions), route `cpu_relax()` / IRQ masking (`save_and_disable_irqs` / `restore_irqs`) cleanly through `AimaHal`, and gate `std::thread::yield_now()` behind host simulation only.

### `F-13` [LOW] — `PhysicalRegionSweep` Top-of-64-Bit-Space Edge Truncation
* **Affected Component:** `src/afpm/discovery.rs:95-96`
* **Evidence:** For non-usable (`Reserved`/`Mmio`/`BadMemory`) descriptors ending within the final 4 KiB page before `u64::MAX` (e.g., `base = u64::MAX - 255, size = 256`), `align_up_u64(raw_end, 4096)` returns `None`; `.unwrap_or(raw_end & !(page - 1))` rounds **down** instead of protecting the top 4 KiB page (`start >> 12 ..= u64::MAX >> 12`), dropping the descriptor when `base` is in that same last page.
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_repro_f09_f10_f12_f13_edge_findings` (`cleaned.is_empty()`).
* **Recommended Correction:** Operate directly on `Pfn` end intervals (`end_pfn = (raw_end / page) + u64::from(raw_end % page != 0)`) so the final physical page `u64::MAX >> 12` is never truncated.

### `F-14` [LOW] — `AnmeEngine::allocate_extent()` Masks `AfpmArena` Validation Errors as `OutOfMemory` & Uses Dense `arenas[nid.0]` Indexing
* **Affected Component:** `src/anme/mod.rs:285-299`, `src/lib.rs:240-260`
* **Evidence:** `allocate_extent()` loops over candidate nodes ignoring `Err(e)` via `if let Ok(ext)` and unconditionally returns `Err(AimaError::OutOfMemory)`. Passing `frame_count == 0`, non-power-of-two `align_frames == 3`, or an unavailable zone yields `OutOfMemory` (and increments `oom_events`) rather than propagating `InvalidSize`, `InvalidAlignment`, or `UnsupportedZone`. Also, indexing `self.arenas[nid.0 as usize]` assumes contiguous 0-based `NumaNodeId` numbering.
* **Reproduction Method:** Executed in `tests/audit_verification_tests.rs::audit_boundary_and_error_path_checks`.
* **Recommended Correction:** Propagate deterministic argument errors (`InvalidSize`, `InvalidAlignment`, `CorruptionDetected`) immediately rather than folding them into `OutOfMemory`, and map `NumaNodeId` via explicit lookup if non-contiguous ACPI Proximity Domains (`PXM`) appear.

---

## 4. Accompanying Audit Verification Reports
* `AIMA_SECURITY_AND_MEMORY_SAFETY_AUDIT.md` — Detailed temporal/spatial safety, `unsafe` audit, canary threat model, VMM isolation, and quarantine boundaries.
* `AIMA_CONCURRENCY_AND_SMP_AUDIT.md` — Atomic memory ordering, ABA protection, lock-hierarchy deadlock analysis, and multi-thread empirical contention scaling.
* `AIMA_PERFORMANCE_EVIDENCE_REPORT.md` — Reproducible `1K`–`10M` host simulation benchmarks, metadata accounting math (`0.2015%` AFPM vs. system-wide target), fragmentation analysis, and telemetry integrity.
* `AIMA_UNVERIFIED_FEATURES.md` — Explicit inventory of unverified bare-metal hardware targets, missing C FFI symbols, and host-vs-hardware simulation gaps.
