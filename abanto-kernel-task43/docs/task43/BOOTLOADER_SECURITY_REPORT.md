# TASK 43 — Bootloader & Image Builder Security Report

- **Priority:** P2 (Additional)
- **Status:** `STATICALLY REVIEWED` (`nasm` not present in container; `.bin` images require host rebuild via `cargo run --package xtask`)
- **Target Files:**
  - `abanto-kernel-task43/boot/stage1.asm`
  - `abanto-kernel-task43/boot/stage2.asm`
  - `abanto-kernel-task43/xtask/src/main.rs`

---

## 1. Stage 1 MBR A20 Gate Handling (`boot/stage1.asm`)

- **Vulnerability:** Stage 1 previously loaded Stage 2 and kernel payloads and handed off to Stage 2 (which builds 4-level paging and relocates the kernel to `0x200000` with `.bss` extending above `0x300000`) without enabling or verifying the A20 address line. On hardware/BIOS where A20 remains masked, physical bit 20 is forced to zero, aliasing odd-MiB physical pages (`0x100000..0x1FFFFF`, `0x300000..0x3FFFFF`) onto even-MiB memory.
- **Fix Applied:**
  - Added `check_a20`: saves original bytes at `0x0000:0x0500` (`0x000500`) and `0xFFFF:0x0510` (`0x100500`), tests distinctness without wrap-around, and restores original bytes before returning.
  - Added `enable_a20`: skips if A20 is already open; tries BIOS `INT 15h AX=0x2401`; falls back to Fast A20 Port `0x92` (`in al, 0x92`, `or al, 0x02`, `and al, 0xFE` to explicitly prevent asserting bit-0 fast system reset, `out 0x92, al`); re-verifies with `check_a20` and halts cleanly (`boot_err`) if A20 fails to open.
  - Fits comfortably inside the 512-byte MBR sector (`~423 / 510` bytes used before `0xAA55`).

## 2. Stage 2 AMBP-v2 Manifest Checksum & Entry Validation (`boot/stage2.asm`)

- **Vulnerability:** Stage 2 previously checked only the 4-byte `'ABNT'` magic (`[0x200]`) before switching to Long Mode and relocating `168 KiB` to `0x200000`, ignored the AMBP-v2 `protocol_version` and `checksum`, and silently fell back to `0x200020` only if `[0x200008] == 0`—meaning a corrupted non-zero entry pointer could branch to an arbitrary 64-bit address.
- **Fix Applied:**
  - Before initializing paging or relocating the kernel, `stage2_entry` validates at `[0x200..0x21F]` (`phys 0x10200..0x1021F`):
    1. `magic == 0x544E4241` (`'ABNT'`)
    2. `protocol_version == 0x00020000` (`v2.0`)
    3. `checksum == 0xABAF5EED`
    4. Upper 32 bits of `entry_point` (`[0x20C]`) `== 0`
    5. Lower 32 bits of `entry_point` (`[0x208]`) satisfy `0x200020 <= entry < 0x22A000` (inside the 168 KiB kernel payload window).
  - In 64-bit mode right before branching, Stage 2 re-validates `0x200020 <= rax < 0x22A000` and halts cleanly (`.bad_entry`) instead of jumping to an invalid target.
  - Shortened banner strings to keep the entire 16-bit + 64-bit Stage 2 binary under `512` bytes (`~480..495 / 512` bytes).

## 3. Image Builder W^X Verification (`xtask/src/main.rs`)

- Updated `inspect_and_verify_elf()` to assert no `PT_LOAD` segment combines `PF_W` and `PF_X`, verify `.rodata`, `.data`, and `.bss` 4 KiB page alignments, verify ELF section permissions (`SHF_WRITE`/`SHF_EXECINSTR`), and verify `protocol_version == 0x00020000` in flat `kernel.bin`.
- **Important Rebuild Note:** Prebuilt binary artifacts `boot/stage1.bin` and `boot/stage2.bin` in the repository were NOT regenerated here because `nasm` is missing from this container; `cargo run --package xtask` must be run on a host with `nasm`, `rustc`, and `cargo`.
