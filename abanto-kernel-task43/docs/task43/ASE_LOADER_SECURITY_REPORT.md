# TASK 43 — ASE Loader Security Report

- **Priority:** P0 (Critical) & P2 (ASE v2 Relocations / Layout)
- **Status:** `STATICALLY REVIEWED`
- **Target Files:**
  - `abanto-kernel-task43/kernel/src/main.rs` (`ase`, `apm`, `aep`, `_start`)

---

## 1. Root Cause Analysis

1. **Untrusted Ring-0 Execution (ASE v1):** `AseLoader::load_and_execute` copied ASE v1 binaries into kernel memory and called the entry point directly in Ring 0 (`CPL=0`), granting arbitrary kernel-mode code execution to any disk/storage binary (e.g., LBA 128).
2. **Unchecked Arithmetic & Bounds:** Header offsets (`code_offset + code_size`, `data_offset + data_size`), `entry_offset`, and `memory_req` were not checked with overflow-safe arithmetic against `binary.len()` and maximum allowed allocations.
3. **ASE v2 Relocation & Directory Validation:** Directory table offsets (`segments_offset`, `relocs_offset`, `symbols_offset`, `strings_offset`), counts, segment overlap/MMIO bounds, relocation widths, and `RELOC_REL32` signed displacement range lacked strict adversarial bounds.

## 2. Remediations Implemented

### A. Permanent Ring-0 ASE v1 Execution Disablement
- Added `AseError::Ring0ExecutionDisabled` and `AseError::LayoutCollision` in `kernel/src/main.rs` (line ~7765).
- Extracted `AseLoader::validate_v1_image(binary, caller_token)` (line ~7834):
  - Validates minimum 64-byte header, `ASE1` magic, version `1`, arch `0x8664`, `header_size >= 64`.
  - Uses `checked_add` for `code_offset + code_size` and `data_offset + data_size` against `binary.len()`.
  - Rejects `code_size == 0`, out-of-bounds `entry_offset >= code_size`, and `memory_req == 0` or exceeding safe cap (`64 MiB`), including `memory_req < code_size`.
- `AseLoader::load_and_execute` still runs `validate_v1_image` (to return accurate format/security errors on malformed inputs) and then unconditionally returns `Err(AseError::Ring0ExecutionDisabled)` without allocating executable Ring-0 memory or branching to untrusted code.
- `apm::launch_application` rejects `AseFormat::AseV1` and routes Ring-3 execution exclusively through isolated `AddressSpace` / ASE2.

### B. ASE v2 & Layout Hardening (`kernel/src/main.rs` lines ~7901..8200)
- Added `AseLoader::validate_user_process_layout(heap_size, stack_size)` enforcing 4 KiB guard pages between heap (`USER_HEAP_BASE..`), syscall stubs (`USER_SYSCALL_STUBS_VA`), and user stack (`..USER_STACK_TOP`).
- Hardened `load_v2_into_address_space`:
  - Rejects `image_base` overlapping `PDPT[3]` MMIO, `< 0x1000_0000`, or non-page-aligned.
  - Enforces `segment_count <= MAX_ASE2_SEGS (16)`, `reloc_count <= MAX_ASE2_RELOCS (128)`, and table offsets `>= 128` (`header + dir`) with checked spans inside `binary.len()`.
  - Enforces segment W^X, non-overlap across segments, MMIO non-overlap, and `file_size <= mem_size`.
  - Validates relocation target VA falls completely inside a writable mapped segment (`target + width`), and checks `RELOC_REL32` fits in `i32::MIN..=i32::MAX`.

## 3. Adversarial & Regression Tests Added (`ase::run_self_test`, `_start`)

- Confirms `AseLoader::load_and_execute(&TEST_ASE_BINARY, ...)` returns `Err(AseError::Ring0ExecutionDisabled)`.
- Tests truncated header (`[..16]`), `u64::MAX` `code_offset` overflow, out-of-bounds `entry_offset`, excessive `memory_req`, invalid `ASE2` `segments_offset < 128`, segment overlap / MMIO collision, `RELOC_REL32` / writable-target bounds failures, and `validate_user_process_layout` overflow/collision cases.
- In `_start`, LBA 128 (`sys.storage.ase` ASE v1 payload) is verified to return `Err(AppError::ExecutionFailed)` rather than executing in Ring 0.
