# TASK 43 — Protected File & Artifact Integrity Report

## 1. Read-Only Generator Preservation

| File | Expected SHA-256 Prefix | Observed SHA-256 | Status |
|---|---|---|---|
| `public/assets/aistudio/v3.22.0-stable-release-freeze_ef11a4f8.py` | `ef11a4f8` | `ef11a4f84a2c480fdb6d2b9bc42d426be3fea33079c8ecc1781b64e821b40583` | **UNCHANGED** |

## 2. Frozen AIMA `1.0.0-RC1` Integrity (65 Files)

- Baseline verification (`sha256sum -c /tmp/aima_before.sha256` against `abanto-kernel-task43/AIMA-1.0.0-RC1/`):
  - **Matched (`OK`):** `65 / 65`
  - **Mismatched / Missing:** `0`

## 3. Modified Development Files (`abanto-kernel-task43/`) — Before vs After SHA-256

Baseline hashes come from `abanto-kernel-task43/GENERATION_MANIFEST.json` matching the unmodified generated copy.

| File | Before SHA-256 | After SHA-256 |
|---|---|---|
| `kernel/src/main.rs` | `f577eef4aa2bdd802841bdf0e5c9cc1b4cfb7a3dbc5557f82e6dc311e9209705` | `39bef69b486ec3600e5e9fabf1d4bab3c99256228a5d3b3317a50d3a8ba63086` |
| `kernel/linker.ld` | `04c510727145805d743c3d58e542b7d3b0f970a28858e4b16b4fce2f7cb63569` | `52d6b0a1fe1a66da1e8a0607564107a7582cb494587a45ef76997561ec6e8d63` |
| `aima-kernel-adapter/src/vmm_adapter.rs` | `67bac0f6bc437b961ea615b6416c831412b3bcbb36f50e768e8d21916a938861` | `65fc9cbf4083fe8478b51aa79b0bd30f5e8af8c3277162e474237f66aa093344` |
| `aima-kernel-adapter/src/aome_adapter.rs` | `a70fccf686b6a61e10c53f3759525143bb07f931d29257236db34ef832189256` | `90fcb354e1075f9a72252ec1891a6bb71b7f7cc34a06c97b06fa965a8c4f2e80` |
| `aima-kernel-adapter/src/lib.rs` | `6f0596f0ee50708d484c7c7b85d2b21d361a41a33b3ac490ff90b49dbf1c00a9` | `69122f8d507f631677e4836c24f2abbed03cbce1815d7ba5802de1fbbcd81d17` |
| `boot/stage1.asm` | `aa71d548c3aa7f4e283c8d79835dd2e8ee560d494b898df56d8d292fed52d03f` | `a9adc0a83908be414440cd00f4b1a8358e100f75248e39c46459b29f7ccdd11e` |
| `boot/stage2.asm` | `21f304f016bba760ea9d6f03ad037cc8bc8b3587bd55c6d24cdf15d8913bbd6c` | `d5ab01091e5ee9e0138c0044e0535ece7cd7503c18d30139366c1c9e4463ffe4` |
| `xtask/src/main.rs` | `f6afd95475506a3d2b9ade40d6b23853da989b485d945a820400cd86fb20edd4` | `7ff968ec0eeb603505cac56c1c45b2f73535342ddddb622a2a5b3ec5933c561f` |

In addition, 22 documentation files under `docs/` were reconciled for documentation integrity and 12 new Task 43 reports were added under `docs/task43/`.
