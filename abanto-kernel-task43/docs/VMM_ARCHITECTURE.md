# VMM Architecture: ABANTO OS
- Kernel identity map: `0x0000_0000 .. 0x4000_0000` (1 GiB via 2 MiB huge pages at `PDPT 0x3000`, `PDT 0x4000`) plus uncached MMIO hole (`LAPIC 0xFEE0_0000` & `IOAPIC 0xFEC0_0000`).
- PMM Kernel Reservation: `0..4 MiB` (`1024` frames) protecting kernel binary + `.bss` heap/tables.
- Hardware NX: CPUID `0x80000001` EDX[20] + `IA32_EFER.NXE` enabled before setting `VMM_NX` (bit 63).
- Process Address Spaces: Isolated `PML4` + `PDPT` (`PDPT[0]` -> kernel + MMIO, `PDPT[1]` at `0x4000_0000+` -> private 4 KiB pages) with `W^X` enforcement, `invlpg`, cross-core TLB shootdown (`IPI 0x42`), `ProcessHeap`, and full PMM reclamation on `destroy()`.
