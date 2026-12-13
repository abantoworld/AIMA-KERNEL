# TASK 43 — User MMIO Isolation Report

- **Priority:** P0 (Critical)
- **Status:** `STATICALLY REVIEWED`
- **Target Files:**
  - `abanto-kernel-task43/aima-kernel-adapter/src/vmm_adapter.rs`
  - `abanto-kernel-task43/aima-kernel-adapter/src/lib.rs`
  - `abanto-kernel-task43/kernel/src/main.rs` (`vmm`, `ipc`)

---

## 1. Root Cause Analysis

1. The kernel identity map uses `KERNEL_PDPT_PHYS` where `PDPT[0..3]` cover `0..4 GiB`, including `PDPT[3]` (`0xC000_0000..0x1_0000_0000`, PCI/APIC/IOAPIC MMIO aperture).
2. Prior user validation allowed ranges touching `PDPT[3]` or lower physical addresses to pass into user page-table helpers, risking mutation of shared kernel `PDPT`/`PD` entries or user access to hardware MMIO (`0xFEE0_0000`, `0xFEC0_0000`).
3. Page-table walkers also lacked an explicit guard refusing to descend into shared huge-page (`BIT_HUGE`) supervisor entries on user mapping requests.

## 2. Remediations Implemented

### A. Adapter Policy Validation (`aima-kernel-adapter/src/vmm_adapter.rs`)
- Defined `MMIO_GUARD_START = 0xC000_0000` (`PDPT[3]` start) and `MMIO_GUARD_END = 0x1_0000_0000` (`4 GiB`).
- Added `is_kernel_or_mmio_region(vaddr)` and `user_range_overflows(base, size)`.
- Updated `validate_user_mapping` and `validate_user_mapping_result` to:
  - Reject unaligned `vaddr` (`& 0xFFF != 0`) or non-canonical addresses.
  - Reject `< user_space_base`, `>= 0xFFFF_8000_0000_0000`, and `[0xC000_0000 .. 0x1_0000_0000)`.
  - Enforce strict W^X (`writable && executable` rejected).
- Added `validate_user_layout_disjoint` for non-overlapping, overflow-free user ranges.

### B. Kernel Page-Table Hardening (`kernel/src/main.rs`)
- `AddressSpace::ensure_subtable` (lines ~1210+): rejects `user == true` requests whose VA is `< 0x1000_0000`, `>= 0xFFFF_8000_0000_0000`, non-canonical, or inside `PDPT[3]` (`0xC000_0000..0x1_0000_0000`).
- Refuses to mutate shared supervisor page tables (`KERNEL_PDPT_PHYS`, `KERNEL_PDT_PHYS`, `KERNEL_LOW_PT`, `KERNEL_IMAGE_PT`) or split/modify huge-page (`BIT_HUGE`) entries when `user == true`.
- `map_4k`, `map_specific_frame`, and `unmap_4k` apply identical MMIO and canonical guards before walking page tables (`PDPT[3]` rejected with `Err`).

## 3. Regression & Boundary Tests Added

- **`aima-kernel-adapter/src/lib.rs` (`test_vmm_mmio_guard_and_layout_bounds`)**:
  - Verifies rejection of `0xC000_0000`, `0xFEE0_0000` (LAPIC), `0xFEC0_0000` (IOAPIC), `0xFFFF_F000`, `0x0`, and kernel high-half VAs for user mappings, while allowing valid user VA `0x4000_0000`.
  - Verifies `user_range_overflows` boundary checks and `validate_user_layout_disjoint` overlap detection.
- **`kernel/src/main.rs` (`vmm::run_self_test`, `ipc::run_self_test`)**:
  - Verifies rejection of user mapping attempts targeting `0xC000_0000`, `0xFEE0_0000`, and `0xFFFF_8000_0000_0000`, huge-page guard behavior, and zero leaked frames.
