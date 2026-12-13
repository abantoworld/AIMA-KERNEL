# TASK 43 — Kernel W^X and Memory Protection Report

- **Priority:** P1 (High)
- **Status:** `STATICALLY REVIEWED`
- **Target Files:**
  - `abanto-kernel-task43/kernel/linker.ld`
  - `abanto-kernel-task43/kernel/src/main.rs` (`vmm`, `lapic`)
  - `abanto-kernel-task43/xtask/src/main.rs`

---

## 1. Root Cause Analysis

1. `KERNEL_PDT_PHYS` previously mapped the entire first `1 GiB` using `2 MiB` writable+executable huge pages (`BIT_PRESENT | BIT_RW | BIT_HUGE`, `NX` unset), leaving kernel `.text` writable, kernel `.data`/`.bss` executable, and MMIO/unused RAM executable.
2. `kernel/linker.ld` aligned `.rodata`, `.data`, and `.bss` to 16 bytes rather than 4 KiB page boundaries, making page-granular W^X permissions impossible without co-locating read-only, executable, and writable data on the same 4 KiB page.
3. The SMP AP trampoline at physical `0x8000` resided inside an identity page that needed temporary executable permissions only during AP startup.

## 2. Remediations Implemented

### A. Linker Section Page Separation (`kernel/linker.ld`)
- Kept `.ambp_v2_manifest` (`0x200000`, 32 bytes) and `.text` (`0x200020`, `R|X`).
- Inserted `. = ALIGN(4096);` before `.rodata` (`__rodata_start`), `.data` (`__data_start`), `.bss` (`__bss_start`), and at `__bss_end`.
- Enforced `ASSERT(__bss_end <= 0x400000)` and `ASSERT((__data_start - 0x200000) <= 172032)` to remain within the `168 KiB` Stage 1/2 window.

### B. 4 KiB Kernel Page-Table W^X + NX Split (`kernel/src/main.rs`, `vmm` lines ~913..1080)
- Added `KERNEL_LOW_PT` (`0x0000_0000 .. 0x0020_0000`): 512 × 4 KiB pages mapped `Present | Writable | NX` (leaving VGA `0xB8000` and low BIOS RAM non-executable by default).
- Added `vmm::set_low_page_wx(phys_addr, writable, executable)` to toggle page `0x8000` permissions strictly during `lapic::boot_aps` and `lapic::retry_failed_ap`, immediately restoring `executable = false` (`NX`) once AP startup/retry finishes.
- Added `KERNEL_IMAGE_PT` (`0x0020_0000 .. 0x0040_0000`): 512 × 4 KiB pages mapped by exact linker bounds:
  - `[0x200000 .. align_up(__rodata_start, 4096))`: `Present` only (`R|X`, NOT `BIT_RW`, NOT `BIT_NX`).
  - `[__rodata_start .. __data_start)`: `Present | BIT_NX` (`R`, neither writable nor executable).
  - `[__data_start .. __bss_end)`: `Present | BIT_RW | BIT_NX` (`R|W`, non-executable).
- Applied `BIT_NX` to `KERNEL_PDT_PHYS[2..512]` (and `PDPT[3]` MMIO huge pages) when `EFER.NXE` is enabled.
- Added `vmm::verify_kernel_wx_protection()` checking `KERNEL_IMAGE_PT` entries against linker symbols and invoked it from `vmm::run_self_test()`.

### C. ELF Build-Time Verification (`xtask/src/main.rs`)
- `inspect_and_verify_elf()` asserts no `PT_LOAD` segment sets both `PF_W` (`0x2`) and `PF_X` (`0x1`), verifies `.rodata`/`.data`/`.bss` are 4 KiB page-aligned, and enforces section `SHF_WRITE`/`SHF_EXECINSTR` flags.
