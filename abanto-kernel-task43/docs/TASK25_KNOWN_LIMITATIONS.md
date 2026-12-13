# ABANTO-KERNEL — TASK 25: Known Limitations

- **Scope:** Documenting unimplemented subsystems, physical hardware status, and toolchain/runtime constraints.

---

## Known Limitations & Boundaries

1. **Physical Hardware Support:** Physical bare-metal x86_64 hardware testing is **NOT TESTED**.
2. **UEFI Boot Support:** Legacy BIOS + AMBP-v2 only; UEFI bootloaders are **NOT IMPLEMENTED**.
3. **PCI/PCIe, MSI/MSI-X, and VirtIO Drivers:** **NOT IMPLEMENTED** in `kernel/src/main.rs` (storage uses ATA PIO; console uses COM1 UART + VGA text mode).
4. **Network Stack Scope:** Full POSIX socket / TCP/IP stack and network drivers are **NOT IMPLEMENTED**.
