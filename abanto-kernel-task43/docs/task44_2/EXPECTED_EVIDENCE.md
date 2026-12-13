# EXPECTED_EVIDENCE.md — Task 44.2 External Build Host Verification Package

## 1. Required Evidence Artifacts
When executing verification on the external host, the operator must capture and archive:

1. **Host Toolchain Version Log:** Output of `rustc --version`, `cargo --version`, `nasm -v`, `qemu-system-x86_64 --version`, `gcc --version`, and `objcopy --version`.
2. **Bootloader Rebuild Output:** SHA-256 hashes of freshly assembled `boot/stage1.bin` and `boot/stage2.bin` and size verification (`512` bytes).
3. **Cargo Build & Test Logs:** Complete stdout/stderr for `cargo fmt`, `cargo clippy`, `cargo test`, and `cargo build --target x86_64-unknown-none --release`.
4. **Xtask Disk Image Log:** `xtask build` output confirming valid ELF sections, `W^X` segment checks, and 2 MiB `build/abanto.img` generation.
5. **QEMU Serial Logs:** Captured serial output from `-smp 1` and `-smp 4` runs showing zero assertion failures and successful completion of all self-tests.
6. **Integrity Manifest Verification Log:** Confirmation that all 65 frozen AIMA RC1 files and the original stable freeze script (`v3.22.0-stable-release-freeze_ef11a4f8.py`) match their expected SHA-256 hashes.
