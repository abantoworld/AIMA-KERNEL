# .ASE Format Specification: ABANTO OS
- **ASE v1 (`ASE1`):** 64-byte header, x86_64 (`0x8664`), SECURA `RIGHT_EXEC` gated (backward compatibility preserved for LBA 128).
- **ASE v2 (`ASE2` + `ADIR`):**
  - 64B `AseHeader` + 64B `AseV2Directory` (`ADIR`) + `AseSegmentDesc` (32B) + `AseRelocEntry` (16B) + `AseSymbolEntry` (32B) + String Table.
  - Segments: `SEG_CODE` (`R|X`), `SEG_RODATA` (`R`), `SEG_DATA` (`R|W`), `SEG_BSS` (`R|W` zero-filled). Strict `W^X`.
  - Relocations: `RELOC_ABS64`, `RELOC_REL32`, `RELOC_BASE_OFFSET64` (restricted to mapped writable pages).
  - Integrity: 32-bit FNV-1a checksum verified before mapping any segment.
