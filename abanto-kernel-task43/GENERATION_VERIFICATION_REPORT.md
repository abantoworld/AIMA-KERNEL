# ABANTO-KERNEL Generation & Integrity Verification Report
- **Generator:** `v3.22.0-stable-release-freeze_ef11a4f8.py` (`v3.22.0-stable-release-freeze`)
- **Generator SHA-256:** `ef11a4f84a2c480fdb6d2b9bc42d426be3fea33079c8ecc1781b64e821b40583`
- **Generated At (UTC):** `2026-12-13T10:04:16.490329+00:00`
- **Reconstructed Embedded Files:** `211 / 211` (All SHA-256 verified)
- **Frozen AIMA 1.0.0-RC1 Files:** `65 / 65` (All match SHA-256 baselines)
- **Cargo Workspace Members Verified:** `xtask, kernel, aima-kernel-adapter`
- **cargo xtask Alias & Bootloader/Linker Inputs:** Verified present

## Next Commands
```bash
cd v3.22.0-stable-release-freeze
cargo xtask build
qemu-system-x86_64 -machine pc -m 512M -vga std -drive file=build/abanto.img,format=raw,if=ide,index=0 -boot order=c -serial stdio
```
> Note: Bare-metal build & QEMU runtime require `rustc`/`cargo` with target `x86_64-unknown-none`, `nasm`, and `qemu-system-x86_64` installed on the host.
