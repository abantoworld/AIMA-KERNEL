# AIMA API and ABI Compatibility Guide

**Project:** ABANTO Independent Memory Architecture (AIMA)  
**Version:** 1.0.0-rc1  

---

## 1. Public Rust API
- Structured modules under `aima::afpm`, `aima::aome`, `aima::anme`, `aima::vmm`, `aima::smm`, `aima::smp`, `aima::mon`, `aima::hal`.
- Conforms to standard Rust memory safety invariants and error handling via `AimaResult<T>`.

## 2. Public C ABI (`include/aima/*.h`)
- Exactly 42 exported `extern "C"` functions across 9 public headers:
  - `aima.h` (4), `afpm.h` (6), `aome.h` (6), `anme.h` (6), `hal.h` (6), `vmm.h` (5), `smm.h` (3), `smp.h` (3), `mon.h` (3).
- Calling conventions: `C` standard calling convention.
- Type layouts and alignments: explicit repr(C) / primitive width types (`u32`, `u64`, pointers).
- Ownership and lifetime contracts: caller-allocated handles or engine-managed resources with explicit `_create` and `_destroy` / `_teardown` pairs.

## 3. Compatibility & Versioning Policy
- Public APIs maintain backwards compatibility within minor release series.
- Breaking C ABI changes require major version increments.
