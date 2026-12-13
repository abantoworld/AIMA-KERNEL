# ABANTO-KERNEL — TASK 27: Generator Integrity Verification

- **Generator:** `v3.22.0-stable-release-freeze.py`
- **Integrity Baseline:** Cryptographic SHA-256 validation of all payload entries and frozen AIMA RC1 components.

---

## 1. Self-Verification Protocol (`--verify-self`)

The generator implements a comprehensive pre-flight verification routine that parses all embedded entries in memory:
1. Decompresses every payload block in memory using `zlib.decompress`.
2. Compares decompressed byte size against the manifest size.
3. Computes the SHA-256 hash of the decoded bytes and checks equality with the recorded hash.
4. Validates that all 65 files under `AIMA-1.0.0-RC1/` match the immutable `FROZEN_AIMA_RC1_SHA256` dictionary byte-for-byte.
5. Verifies required workspace members (`kernel`, `xtask`, `aima-kernel-adapter`) and critical linker/boot inputs.

### Execution Output:
```bash
$ python3 v3.22.0-stable-release-freeze.py --verify-self
[OK] Embedded payload self-check passed (213 files, 65/65 frozen AIMA SHA-256 matched).
```
- **Exit Code:** `0` (Success)
- **Hash Drift:** `0` bytes
- **Integrity Assessment:** **PASSED**
