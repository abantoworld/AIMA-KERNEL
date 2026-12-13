# TASK 43 — Kernel Heap, AOME, SHM, and AEP Safety Report

- **Priority:** P1 (High) & P2 (Additional)
- **Status:** `STATICALLY REVIEWED`
- **Target Files:**
  - `abanto-kernel-task43/kernel/src/main.rs` (`KernelHeap`, `vmm::ProcessHeap`, `ipc`, `aep`, `apm`)
  - `abanto-kernel-task43/aima-kernel-adapter/src/aome_adapter.rs`
  - `abanto-kernel-task43/aima-kernel-adapter/src/lib.rs`

---

## 1. Kernel Heap Alignment & Overflow Hardening (`kernel/src/main.rs`)

- **Vulnerability:** Unchecked `(curr + align - 1) & !(align - 1)` wrapped on `align == 0`, non-power-of-two alignments, or large `align` / `size` near `usize::MAX`, corrupting bump pointer state.
- **Fix Applied:**
  - `KernelHeap::alloc`: rejects `layout.size() == 0`, `align == 0`, `!align.is_power_of_two()`, and uses `checked_add(align - 1)` + `checked_add(layout.size())` before comparing against heap end (`HEAP_START + HEAP_SIZE`). Returns `null_mut()` cleanly on overflow or exhaustion.
  - `KernelHeap::dealloc`: ignores null pointers or invalid `align == 0 || !align.is_power_of_two()`.
  - `ProcessHeap::new` (`vmm`): replaced unchecked addition with `saturating_add` on process heap bounds.
- **Tests Added:** `KernelHeap::run_self_test()` (verified in `_start`) exercises valid aligned alloc/dealloc, zero-size rejection, overflow boundary near `usize::MAX` (`Layout::from_size_align` / raw limits), and clean pool exhaustion recovery.

## 2. AOME Overflow, Truncation & Quarantine Persistence (`aima-kernel-adapter`)

- **Vulnerability:** `alloc_typed` cast `usize` sizes to `u32` without overflow/truncation checks, accepted zero/invalid alignments, and lacked per-slot quarantine persistence across plain `kfree()`.
- **Fix Applied (`aome_adapter.rs`):**
  - Added `quarantine_flag_bitmap: u64` to `AomeSlabMeta` so allocations created with `ALLOC_FLAG_QUARANTINE_ON_FREE` retain their quarantine policy when freed through `kfree()` without explicit flags.
  - Rejected `bytes == 0` (`AimaError::InvalidSize`) and `align == 0 || !align.is_power_of_two()` (`AimaError::InvalidAlignment`).
  - Enforced `u32::try_from` and `checked_add`/`checked_mul` across header, canary, and class sizing calculations.
- **Test Added (`lib.rs`):** `test_aome_quarantine_persistence_and_input_validation` verifies quarantine slot persistence across `kfree()` and checks zero-size, zero-alignment, non-power-of-two, and overflow rejections.

## 3. IPC Shared Memory & AEP Launch Failure Cleanup (`kernel/src/main.rs`)

- **IPC SHM (`ipc`):** Disallowed executable shared memory mappings (`executable = false`), enforced `size > 0` and multi-frame cap (`MAX_SHM_FRAMES = 16`) with checked page counts, added rollback + `destroy_shared_memory`, and added MMIO rejection check in `ipc::run_self_test()`.
- **AEP Cleanup (`aep`, `apm`):** Added `apm::unregister_application(app_id)` and wired failure paths in `aep` / `apm` so failed `spawn_and_run_ase` invocations never leak registered application slots or frames. Added a 10-iteration failure-loop regression test in `aep::run_self_test()`.
