# .AEP Package Format Specification: ABANTO OS
- **`AepHeader` (64B, magic `AEP1`):** version `1`, arch `0x8664`, manifest/payload offsets and sizes, full-package FNV-1a checksum, payload FNV-1a checksum.
- **`AepManifest` (96B):** app name, `required_rights` (SECURA), `min_kernel_abi`, version, APM `dependencies` bitmask, `max_mem_bytes`, `entry_symbol`.
- **Execution Pipeline:** Verify checksums -> validate APM dependencies -> verify SECURA rights -> register in APM -> spawn ASE v2 payload in isolated `CR3` `ProcessControlBlock` -> terminate cleanly with 0 PMM frame leaks.
