# ABANTO-KERNEL — Driver Compatibility Matrix

- **Scope:** Hardware, virtualization, interrupt modes, and platform features.
- **Audit Note:** Reconciled under Task 43 against actual source code in `kernel/src/main.rs` and `aima-kernel-adapter/`. Unimplemented subsystems are marked `NOT IMPLEMENTED` (original frozen baseline docs preserved in `v3.22.0-stable-release-freeze_ef11a4f8.py`).

---

## Compatibility Matrix

| Component / Device | Transport | Interrupt Mode | Implementation Status | QEMU Runtime Status | Notes |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **COM1 UART (`0x3F8`)** | x86 I/O Ports | Polled / Serial | **IMPLEMENTED** | **NOT RUN (No QEMU)** | Active in Stage 1/2 & kernel serial console. |
| **VGA Text (`0xB8000`)** | MMIO | N/A | **IMPLEMENTED** | **NOT RUN (No QEMU)** | Text console driver in kernel. |
| **PS/2 Controller (`0x60`/`0x64`)** | x86 I/O Ports | Legacy IRQ1 / IOAPIC | **IMPLEMENTED** | **NOT RUN (No QEMU)** | Keyboard input & 8042 init. |
| **8254 PIT & 8259A PIC** | x86 I/O Ports | Vector 32..47 | **IMPLEMENTED** | **NOT RUN (No QEMU)** | PIT Ch2 LAPIC calibration & PIC masking/remapping. |
| **LAPIC / x2APIC & IOAPIC** | MMIO / MSR | Vectors 32..255 | **IMPLEMENTED** | **NOT RUN (No QEMU)** | xAPIC (`0xFEE0_0000`), x2APIC MSR (`0x800..0x83F`), IOAPIC (`0xFEC0_0000`). |
| **ATA PIO (`0x1F0`)** | x86 I/O Ports | Polled LBA28 | **IMPLEMENTED** | **NOT RUN (No QEMU)** | Used for LBA 64 AbantoFS & LBA 128/136 package storage. |
| **PCI/PCIe Bus** | I/O Ports / MMIO | N/A | **NOT IMPLEMENTED** | **NOT IMPLEMENTED** | Historical Task 24 claim superseded; no `0xCF8`/`0xCFC` or ECAM driver exists in codebase. |
| **MSI / MSI-X** | PCI Capability | Message Vector | **NOT IMPLEMENTED** | **NOT IMPLEMENTED** | Historical Task 24 claim superseded; no MSI/MSI-X capability parser or binder exists. |
| **VirtIO Core** | PCI / MMIO | IRQ / Polled | **NOT IMPLEMENTED** | **NOT IMPLEMENTED** | Historical Task 24 claim superseded; no virtqueue or feature negotiation code exists. |
| **VirtIO-Net** | VirtIO PCI | MSI / Legacy IRQ | **NOT IMPLEMENTED** | **NOT IMPLEMENTED** | Historical Task 24 claim superseded; no VirtIO-Net code exists. |
| **VirtIO-Block** | VirtIO PCI | MSI / Legacy IRQ | **NOT IMPLEMENTED** | **NOT IMPLEMENTED** | Historical Task 24 claim superseded; no VirtIO-Block code exists. |
| **VirtIO-GPU** | VirtIO PCI | MSI / Legacy IRQ | **NOT IMPLEMENTED** | **NOT IMPLEMENTED** | Historical Task 24 claim superseded; no VirtIO-GPU code exists. |
