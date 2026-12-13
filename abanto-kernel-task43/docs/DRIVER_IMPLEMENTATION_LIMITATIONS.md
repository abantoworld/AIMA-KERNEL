# ABANTO-KERNEL — Driver Implementation Limitations

- **Scope:** Implemented hardware drivers, unimplemented bus/device subsystems, and missing test environments.

---

## 1. Known Limitations

1. **PCI/PCIe Bus Discovery:** **NOT IMPLEMENTED** (no `0xCF8`/`0xCFC` config-space or ECAM enumeration exists in `kernel/src/main.rs`).
2. **MSI / MSI-X Interrupts:** **NOT IMPLEMENTED** (interrupt routing relies on IOAPIC legacy IRQ0..15 and LAPIC/x2APIC IPIs).
3. **VirtIO Drivers (Core, Net, Block, GPU):** **NOT IMPLEMENTED** (storage uses ATA PIO; display uses VGA text mode + COM1 UART; no network stack exists).
4. **Physical Hardware & QEMU Validation:** Physical PCIe hardware testing is **NOT TESTED**; QEMU runtime tests for Task 43 changes are **NOT RUN** in this container due to absent `rustc`/`cargo`/`nasm`/`qemu-system-x86_64`.
