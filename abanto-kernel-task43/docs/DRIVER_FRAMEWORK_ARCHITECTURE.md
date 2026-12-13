# ABANTO-KERNEL — Driver Framework Architecture

- **Subsystem:** Native ABANTO-KERNEL Platform Drivers (PCI/PCIe, MSI/MSI-X, VirtIO: **NOT IMPLEMENTED**)
- **Compliance:** `#![no_std]` bare-metal (`x86_64-unknown-none`)
- **Audit Note:** Reconciled under Task 43 (historical architectural aspirations archived in `v3.22.0-stable-release-freeze_ef11a4f8.py`).

---

## 1. Actual Implemented Drivers

Static inspection of `kernel/src/main.rs` confirms the following hardware interfaces are implemented:
- **Serial Console:** COM1 UART (`0x3F8`)
- **Display:** VGA Text Buffer (`0xB8000`)
- **Input:** PS/2 Controller (`0x60`/`0x64`)
- **Timers & Interrupt Controllers:** 8254 PIT, 8259A PIC, Local APIC / x2APIC (`0xFEE0_0000` / MSR `0x800..0x83F`), IOAPIC (`0xFEC0_0000`)
- **Storage:** ATA PIO LBA28 (`0x1F0`)

## 2. Unimplemented Subsystems

- **PCI / PCIe Bus Enumeration (`0xCF8`/`0xCFC`, ECAM):** **NOT IMPLEMENTED**
- **MSI / MSI-X Vector Allocation & Capability Parsing:** **NOT IMPLEMENTED**
- **VirtIO Transport & Drivers (Core / Net / Block / GPU):** **NOT IMPLEMENTED**
