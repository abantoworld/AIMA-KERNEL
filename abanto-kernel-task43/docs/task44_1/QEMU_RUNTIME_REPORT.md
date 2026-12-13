# TASK 44.1 — QEMU Runtime Verification Matrix Report

**QEMU Execution Status:** **`NOT TESTED`** (`qemu-system-x86_64` missing, Exit Code `127`; `build/abanto.img` not generated)

---

## 1. Executed QEMU Commands (Verbatim)

| # | Command | Exit Code | Verbatim Output | Status |
|---|---|---|---|---|
| 1 | `qemu-system-x86_64 --version` | `127` | `bash: line 1: qemu-system-x86_64: command not found` | **NOT TESTED** |
| 2 | `qemu-system-x86_64 -drive format=raw,file=build/abanto.img -serial stdio -display none -smp 1 -m 256M` | `127` | `bash: line 1: qemu-system-x86_64: command not found` | **NOT TESTED** |
| 3 | `qemu-system-x86_64 -drive format=raw,file=build/abanto.img -serial stdio -display none -smp 4 -m 256M` | `127` | `bash: line 1: qemu-system-x86_64: command not found` | **NOT TESTED** |

Note: `/dev/kvm` is also unavailable (`ls: cannot access '/dev/kvm': No such file or directory`), so any external QEMU run on a similar host without `/dev/kvm` runs under TCG software emulation.

---

## 2. Required QEMU Runtime Matrix

*(All cells follow the strict classification `PASS` / `FAIL` / `SKIP` / `NOT TESTED`.)*

| Configuration / Scenario | Precondition | Outcome | Reason |
|---|---|---|---|
| **Single-CPU BIOS Boot (`-smp 1`)** | Fresh `stage1.bin`/`stage2.bin` + `abanto-kernel` -> `build/abanto.img` | **NOT TESTED** | Missing `nasm`, `cargo`/`rustc`, and `qemu-system-x86_64` (`EXIT: 127`) |
| **Multi-Core SMP Boot (`-smp 4`)** | Fresh `build/abanto.img` + `qemu-system-x86_64` | **NOT TESTED** | Missing toolchain & QEMU (`EXIT: 127`) |
| **Memory Isolation & User-Space Fault Tests (`#DE`, `#UD`, `#GP`, `#PF`, Guard Page, `PDPT[3]`)** | Live kernel boot in QEMU | **NOT TESTED** | Missing toolchain & QEMU (`EXIT: 127`) |
| **AIMA Memory-Management Regression (`aima_mm::run_self_test`)** | Live kernel boot in QEMU | **NOT TESTED** | Missing toolchain & QEMU (`EXIT: 127`) |
| **Bootloader Manifest & A20 Validation** | Rebuilt `stage1.bin` & `stage2.bin` in QEMU | **NOT TESTED** | Missing `nasm` & QEMU (`EXIT: 127`); stale prebuilt `.bin` excluded |
| **Stale Prebuilt Bootloader Execution** | Policy prohibition | **SKIP** | Explicitly skipped per Task 44.1 rule prohibiting verification on stale `.bin` binaries |

---

## 3. Multi-Node NUMA Note

No QEMU run occurred here (`NOT TESTED`). When executed on a full QEMU host without multi-node `-numa` topology definitions or physical multi-socket hardware, ACPI SRAT/SLIT initializes single-node fallback rather than real hardware NUMA.
