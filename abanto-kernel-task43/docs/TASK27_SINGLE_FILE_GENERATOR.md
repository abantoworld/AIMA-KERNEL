# ABANTO-KERNEL — TASK 27: Single-File Generator Architecture

- **Generator File:** `v3.22.0-stable-release-freeze.py`
- **Release Version:** `v3.22.0-stable-release-freeze`
- **Target Workspace:** `v3.22.0-stable-release-freeze/`
- **Implementation:** 100% Python Standard Library (no external dependencies, no network access, zero third-party packages)

---

## 1. Architectural Design & Objectives

`v3.22.0-stable-release-freeze.py` is an autonomous, self-contained generator capable of reproducing the entire frozen ABANTO-KERNEL v3.22.0 project in a single command on any machine with Python 3.8+:

```bash
python3 v3.22.0-stable-release-freeze.py
cd v3.22.0-stable-release-freeze
cargo xtask build
qemu-system-x86_64 -machine pc -m 512M -vga std -drive file=build/abanto.img,format=raw,if=ide,index=0 -boot order=c -serial stdio
```

### Core Capabilities
1. **Embedded Payload Encoding:** Each file is compressed using `zlib` (maximum compression level 9) and encoded in standard Base64, preserving exact binary representations, file modes (`0o644` / `0o755`), and directory hierarchy.
2. **Safe Extraction Pipeline:**
   - Detects script directory using `pathlib.Path(__file__).resolve().parent`.
   - Default output directory is `v3.22.0-stable-release-freeze/` beside the generator.
   - Extracts into an isolated temporary staging directory (`.v3.22.0-stable-release-freeze.staging.<pid>`).
   - Validates every file against its embedded SHA-256 digest before promotion.
   - Performs an atomic directory swap using `os.replace`.
   - Rejects path traversal (`..`) and absolute path targets.
   - Fails safely with an informative error if the target directory already exists (never overwrites silently).
3. **CLI Inspection Interfaces:**
   - `--verify-self`: Cryptographically verifies all embedded payloads and frozen AIMA RC1 checksums without writing to disk.
   - `--list`: Prints the complete inventory of embedded files, sizes, and SHA-256 digests.
   - `--output <dir>`: Allows directing extraction to a custom destination directory.
