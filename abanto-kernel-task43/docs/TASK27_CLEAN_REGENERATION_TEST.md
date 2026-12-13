# ABANTO-KERNEL — TASK 27: Clean Regeneration Test

- **Generator:** `v3.22.0-stable-release-freeze.py`
- **Output Target:** `v3.22.0-stable-release-freeze/`

---

## 1. Test Methodology

To ensure total portability and zero dependency on original paths, the generator was invoked targeting a clean, non-existent directory.

### Command:
```bash
python3 v3.22.0-stable-release-freeze.py
```

### Staging and Atomic Promotion Verification:
1. **Directory Isolation:** Files were initially staged in a hidden temporary directory `.v3.22.0-stable-release-freeze.staging.<pid>`.
2. **On-Disk Checksum Verification:** After writing all files and restoring POSIX permissions, every on-disk file was read back and verified against the SHA-256 manifest.
3. **Atomic Swap:** Upon 100% verification, `os.replace` promoted the staging folder to `v3.22.0-stable-release-freeze`.
4. **Collision Protection:** Re-running the command against the existing folder immediately returned an error:
   ```
   [ERROR] Destination directory already exists and will NOT be overwritten: .../v3.22.0-stable-release-freeze
   ```
- **Exit Code:** `0` (Success on fresh directory)
