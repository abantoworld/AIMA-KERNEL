# AIMA 1.0.0-RC1 Out-of-Tree Build Workspace

This directory provides a non-destructive external build wrapper referencing `../AIMA-1.0.0-RC1/` read-only while keeping all build outputs (`target/`, `build/`) isolated here.

- Frozen source files in `../AIMA-1.0.0-RC1/` and `../abanto-independent-memory/AIMA-1.0.0-rc1/` are never modified.
- Zero external Rust crate dependencies are used (`[dependencies]` is empty).
- Missing upstream `xtask` targets are **not** fabricated or claimed here.

## Usage (On a Host With Rust Stable `rustc >= 1.100.1` / Edition 2021, `gcc`, `make`, `cmake >= 3.16`)

```bash
cd aima-external-build
cargo build --release
cargo test
make all
```

## C11 Header & Object Syntax Check (Works With `gcc` + `make` Only)

```bash
cd aima-external-build
make c-syntax
make c-object
```
