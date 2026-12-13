# ABANTO-KERNEL — Stable Release Limitations

- **Status:** REMEDIATED WITH LIMITATIONS (Task 43)

---

## Documented Limitations & Constraints

1. **Container Toolchain Absence:** `rustc`, `cargo`, `nasm`, and `qemu-system-x86_64` are not installed in this container; bare-metal compilation, bootloader `.bin` re-assembly, and QEMU multi-core runtime execution remain unexecuted here.
2. **Physical Hardware Validation:** Physical bare-metal x86_64 hardware execution is **NOT TESTED**.
3. **Boot Mechanism:** Legacy BIOS boot (AMBP-v2 protocol) is implemented; UEFI firmware bootloaders are **NOT IMPLEMENTED**.
4. **Driver Scope:** COM1 UART, VGA Text, PS/2, PIT, PIC, LAPIC/IOAPIC, and ATA PIO are implemented; PCI/PCIe, MSI/MSI-X, and VirtIO (Core/Net/Block/GPU) are **NOT IMPLEMENTED**.
