# ABANTO-KERNEL — Backup and Recovery Procedure

- **Release Status:** FROZEN WITH DOCUMENTED LIMITATIONS

---

## Backup & Recovery Protocol

1. **Generator Backup:** `AIMA-KERNEL.py.bak` is preserved alongside `AIMA-KERNEL.py`.
2. **Integrity Verification:** Run generator self-check prior to workspace regeneration:
   ```bash
   python3 AIMA-KERNEL.py --verify-self
   ```
3. **Restoration:** In the event of workspace corruption, regenerate from the last-known-good generator script:
   ```bash
   python3 AIMA-KERNEL.py --output AIMA-KERNEL
   ```
4. **Frozen AIMA Integrity:** Verify that all 65 frozen AIMA RC1 files match their SHA-256 baselines.
