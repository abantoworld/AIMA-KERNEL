# QEMU_RUNTIME_TEST_PLAN.md — Task 44.2 External Build Host Verification Package

## 1. Overview
Instructions for executing QEMU BIOS boot and runtime verification matrices on an external build host once `build/abanto.img` has been generated.

---

## 2. QEMU Execution Commands

### Test 1 — Single-Core BIOS Boot & Kernel Self-Test Pipeline (`-smp 1`)
```bash
qemu-system-x86_64 \
  -machine q35 -cpu qemu64,+nx \
  -m 256M -smp 1 \
  -drive format=raw,file=build/abanto.img \
  -serial stdio -display none -no-reboot
```
*Expected Serial Output:* Successful Stage 1 MBR active, Stage 2 Long Mode transition, 168 KiB kernel relocation to `0x200000`, and all kernel self-tests completing successfully.

### Test 2 — Multi-Core SMP Boot & Concurrency Suite (`-smp 4`)
```bash
qemu-system-x86_64 \
  -machine q35 -cpu qemu64,+nx \
  -m 512M -smp 4 \
  -drive format=raw,file=build/abanto.img \
  -serial stdio -display none -no-reboot
```
*Expected Serial Output:* AP bring-up via INIT-SIPI-SIPI, local APIC timer calibration, SMP parallel work-stealing, cross-core thread migration, affinity enforcement, TLB shootdown IPIs, Ring-3 preemptive ASE2 execution across BSP and APs, and controlled AP shutdown/offline.
