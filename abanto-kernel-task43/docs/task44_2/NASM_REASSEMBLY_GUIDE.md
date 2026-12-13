# NASM_REASSEMBLY_GUIDE.md — Task 44.2 External Build Host Verification Package

## 1. Purpose
Ensures that the bootloader binaries `boot/stage1.bin` and `boot/stage2.bin` are freshly assembled from the current Task 43 NASM source files (`stage1.asm` and `stage2.asm`) rather than using stale prebuilt binaries.

---

## 2. Reassembly Instructions

```bash
cd abanto-kernel-task43
nasm -f bin boot/stage1.asm -o boot/stage1.bin
nasm -f bin boot/stage2.asm -o boot/stage2.bin
```

---

## 3. Mandatory Binary Validation Checks

1. **Size Enforcement:** Each binary must be exactly 512 bytes (`512` bytes).
2. **MBR Signature:** `boot/stage1.bin` must end with `0x55AA` (`byte[510] == 0x55`, `byte[511] == 0xAA`).
3. **AMBP-v2 Protocol Verification:** `boot/stage2.bin` must correctly encode the long mode entry code and AMBP checks (`'ABNT'` magic verification, version `2.0`, checksum `0xABAF5EED`, and entry bounds `[0x200020, 0x22A000)`).
4. **SHA-256 Recording:** Record fresh SHA-256 hashes of `boot/stage1.bin` and `boot/stage2.bin` into the result collection template.
