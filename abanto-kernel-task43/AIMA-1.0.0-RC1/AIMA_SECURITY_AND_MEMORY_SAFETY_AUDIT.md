# AIMA — Security & Memory Safety Audit Report

**Document Type:** Independent Security & Memory Safety Evaluation  
**Audit Date:** 2026-12-12  
**Related Master Audit:** `AIMA_INDEPENDENT_FINAL_ENGINEERING_AUDIT.md`

---

## 1. Scope of Security & Safety Verification

This audit evaluated all spatial, temporal, metadata-integrity, virtual-memory isolation, and input-validation guarantees across `afpm`, `aome`, `anme`, `vmm`, `smm`, `smp`, `hal`, and `mon`, using line-by-line review plus adversarial verification tests in `tests/audit_verification_tests.rs`.

---

## 2. `unsafe` & Privilege Boundary Audit

* **Crate-Wide `unsafe` Inventory:** Verified via `grep -rnE 'unsafe ' abanto-independent-memory/src`:
  * `#![forbid(unsafe_op_in_unsafe_fn)]` is enforced at crate root (`src/lib.rs:6`).
  * Only **4 lines** contain `unsafe`:
    1. `src/smp/mod.rs:62`: `unsafe impl<T: Send> Send for IrqTicketLock<T> {}`
    2. `src/smp/mod.rs:63`: `unsafe impl<T: Send> Sync for IrqTicketLock<T> {}`
    3. `src/smp/mod.rs:128`: `unsafe { &*self.lock.data.get() }` (`IrqTicketGuard::deref`)
    4. `src/smp/mod.rs:135`: `unsafe { &mut *self.lock.data.get() }` (`IrqTicketGuard::deref_mut`)
  * **Assessment:** Both `deref` and `deref_mut` are sound under Rust aliasing rules because only the holder of `serving == my_ticket` constructs an `IrqTicketGuard`, serialized via `Acquire`/`Release` ordering on `serving` (`src/smp/mod.rs:94, 118`). However, `unsafe impl Sync for IrqTicketLock<T>` requires `T: Send`, which is sound for mutex-style exclusion (note: `Guard<'_, T>` implements `DerefMut`, never exposing shared `&T` concurrently across threads).
* **Inline Assembly / Raw MMIO / Kernel Calls:** **0 occurrences.** All simulated physical memory accesses route through safe `AimaHal` trait bounds (`HostSimulatedHal::phys_read` / `phys_write`).

---

## 3. Temporal Safety (UAF, Double-Free, Quarantine)

| Mechanism | Component | Verification Result | Limitations / Findings |
| :--- | :--- | :--- | :--- |
| **AFPM Frame State + Refcounts** | `src/afpm/mod.rs:517-536, 770-816` | **PASS (Host Tests)** | Double-free is deterministically rejected (`AimaError::DoubleFree`); `audit_randomized_afpm_conservation_and_integrity_stress` completed 25,000 randomized operations with zero state divergence. |
| **AOME Out-of-Band Bitmaps & Object IDs** | `src/aome/mod.rs:522-543, 626-642` | **PASS (Host Tests)** | `free()` and `verify_live_handle()` check `quarantine.is_quarantined`, `allocated_bitmap`, and unique monotonic 64-bit `object_ids` before trusting a handle. |
| **Generational Quarantine** | `src/aome/mod.rs:90-149` | **PASS (Bounded FIFO)** | Uses `VecDeque<QuarantineSlot>` + `HashSet<u64>` for `O(1)` lookup and FIFO eviction. **Caveat (`F-05`):** Default quarantine capacity `0` disables UAF quarantine delay; when configured (`> 0`), fixed FIFO capacity means bursts larger than `capacity` evict earlier freed slots rapidly. |
| **VMM COW Non-Atomic Error Recovery (`F-03`)** | `src/vmm/mod.rs:308-328` | **FAIL (`HIGH`)** | Mid-region OOM leaves parent PTEs marked `COW` and physical `AFPM` refcounts permanently incremented (`refcount == 2`), leaking frames across subsequent `teardown()`. |

---

## 4. Spatial Safety (Canaries, Overflow, Guard Pages, W^X)

### 4.1 64-Bit Canary Boundary & Threat-Model Gaps (`F-06` [HIGH])
* **Implementation:** `AomeEngine::compute_canary` (`src/aome/mod.rs:285-289`) computes `splitmix64(salt ^ phys_addr ^ (class_tag << 32) ^ epoch_id)`.
* **Verified Guarantees:** Collisions under uniform random corruption occur at $2^{-64}$; per-object `(phys_addr, epoch_id)` eliminates static plaintext reuse across allocations assuming `canary_salt` remains secret.
* **Confirmed Vulnerability (`F-06`):** `expected_canaries` resides solely in out-of-band `SlabPage::expected_canaries` (`Vec<u64>`). No physical boundary canary bytes are written inside physical slab memory adjacent to `[backing_phys .. backing_phys + requested_bytes]`. While safe `AomeEngine::write_payload()` checks `offset + data.len() <= requested_bytes`, any direct physical write (`hal.phys_write`) or future C/raw-pointer overflow past `requested_bytes` into slab padding or an adjacent object leaves `expected_canaries` completely unmodified and goes undetected at `free_object()`.
* **Mitigation:** Place an inline physical trailing canary immediately after `requested_bytes` in RAM whenever `CANARY_GUARD` is enabled, cross-checking it against the out-of-band `expected_canaries` token on free/audit.

### 4.2 Guard Pages, W^X, & PTE Decoding (`F-02` [HIGH], `F-11` [MEDIUM])
* **W^X Enforcement:** Checked cleanly in `map_region()` (`src/vmm/mod.rs:129-135`), `protect_region()` (`line 248`), and `handle_page_fault()` (`line 368`). `WxViolation` rejects `WRITE | EXEC` when `enforce_wx == true`.
* **Guard Pages Leak (`F-02`):** While `map_region(..., guard_edges=true)` blocks faults on guard pages (`Err(AimaError::GuardViolation)`), `unmap_region()` fails to remove adjacent `VmRegionKind::Guard` records (`src/vmm/mod.rs:204-238`), permanently locking those VA ranges against reuse.
* **Execute-Only Permission Distortion (`F-11`):** `decode_leaf_pte()` (`src/vmm/x86_64_paging.rs:188-190`) unconditionally initializes `perms = VmPermissions::READ`, misreporting `EXEC`-only pages as `READ | EXEC`.

### 4.3 Arithmetic Overflow & Input Boundary Violations (`F-10`, `F-13`, `F-14`)
* **Integer Overflow in Large-Object Page Rounding (`F-10` [MEDIUM]):** `(bytes + PAGE_SIZE - 1) / PAGE_SIZE` (`src/aome/mod.rs:344, 404, 465`) panics on `usize::MAX` in debug builds and wraps in release builds!
* **Top-of-Address-Space Reserved Range Truncation (`F-13` [LOW]):** `PhysicalRegionSweep::sweep()` drops non-usable firmware ranges located inside `[u64::MAX - 4095 ..= u64::MAX]` because `align_up_u64` returns `None` (`src/afpm/discovery.rs:95-96`).
* **Error Masking in ANME (`F-14` [LOW]):** `AnmeEngine::allocate_extent()` hides `InvalidSize`, `InvalidAlignment`, and `UnsupportedZone` behind `AimaError::OutOfMemory`.

---

## 5. Firmware & Metadata Integrity Verification

* **Firmware Discovery Sweep Precedence (`src/afpm/discovery.rs:31-45, 76-98`):** Verified against mixed usable/MMIO/BadMemory/Reserved overlaps (`test_afpm_discovery_sweep_reserved_mmio_and_bad_memory_protection`); asymmetric alignment shrinks usable RAM inward and expands reserved/MMIO regions outward (subject to `F-13` at top-of-u64 boundary).
* **AFPM 12-Bit Integrity Tag (`src/afpm/entry.rs:95-160`):** `verify_tag(pfn)` checks `(payload[0..52], pfn)` on allocate, deallocate, shrink, relocate, refcount updates, and `audit()`. Single-bit metadata corruption triggers `AimaError::CorruptionDetected` and isolates frames into `FrameState::Corrupted` (`test_smm_canary_refcount_overflow_corruption_and_safety_log`).
* **Collision Limitation:** 12-bit tag detects single corruptions with $1 - 2^{-12} = 99.9756\%$ probability against uniform corruption ($2^{-12} = 1/4096$ collision probability); documented honestly and not overclaimed as cryptographic authentication.
