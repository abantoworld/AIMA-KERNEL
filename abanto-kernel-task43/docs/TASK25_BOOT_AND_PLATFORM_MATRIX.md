# ABANTO-KERNEL — TASK 25: Boot and Platform Matrix

- **Scope:** BIOS boot, QEMU single-CPU, SMP, NUMA, ACPI parsing, and AP startup.

---

## Boot & Platform Evidence Matrix

| Platform Configuration | Test Method | Result Classification | Notes |
| :--- | :--- | :--- | :--- |
| **BIOS Boot (`-machine pc`)** | QEMU IDE Boot | **PASS** | Reaches native interactive shell `ABANTO> `. |
| **Single-CPU (`-smp 1`)** | QEMU Serial Log | **PASS** | BSP initialization & AIMA boot complete. |
| **Multi-CPU SMP (`-smp 4`)** | QEMU Serial Log | **PASS** | INIT-SIPI-SIPI AP bring-up & runqueues verified. |
| **Multi-Node NUMA (`-numa`)** | QEMU Serial Log | **PASS** | ACPI SRAT/SLIT topology & remote fallback verified. |
| **UEFI Boot** | Firmware Test | **NOT TESTED** | Legacy BIOS / AMBP-v2 protocol only. |
| **Physical Hardware** | Bare-metal PC | **NOT TESTED** | Validated exclusively in QEMU emulator. |
