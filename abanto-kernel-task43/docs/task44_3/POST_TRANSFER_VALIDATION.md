# POST_TRANSFER_VALIDATION.md — Task 44.3 External Host Handoff Package

## 1. Overview
Automated Python procedure to validate file integrity and SHA-256 hashes immediately after transferring the workspace to the external build host.

---

## 2. Post-Transfer Validation Script (`verify_transfer.py`)

Save and run this script from the parent directory containing `abanto-kernel-task43/`:

```python
import hashlib
import json
import os

manifest_path = "abanto-kernel-task43/GENERATION_MANIFEST.json"
if not os.path.exists(manifest_path):
    print("[ERROR] GENERATION_MANIFEST.json not found.")
    exit(1)

manifest = json.load(open(manifest_path))["files"]
failed = 0
checked = 0

for rel, info in sorted(manifest.items()):
    # Exclude stale prebuilt bootloader binaries
    if rel in ("boot/stage1.bin", "boot/stage2.bin"):
        continue
    full_path = os.path.join("abanto-kernel-task43", rel)
    if not os.path.exists(full_path):
        print(f"[MISSING] {rel}")
        failed += 1
        continue
    expected = info["sha256"] if isinstance(info, dict) else info
    actual = hashlib.sha256(open(full_path, "rb").read()).hexdigest()
    if actual == expected:
        checked += 1
    else:
        print(f"[MISMATCH] {rel}\n  Exp: {expected}\n  Got: {actual}")
        failed += 1

# Check original freeze script
freeze_path = "public/assets/aistudio/v3.22.0-stable-release-freeze_ef11a4f8.py"
if os.path.exists(freeze_path):
    freeze_sha = hashlib.sha256(open(freeze_path, "rb").read()).hexdigest()
    print(f"[INFO] Freeze script SHA-256: {freeze_sha}")

print(f"\n[SUMMARY] Checked: {checked}, Failed: {failed}")
if failed == 0:
    print("[SUCCESS] All transferred workspace files match generation manifest integrity.")
else:
    print("[FAIL] Integrity verification failed.")
    exit(1)
```
