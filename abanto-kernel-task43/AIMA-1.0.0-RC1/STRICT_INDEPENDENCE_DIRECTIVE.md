# AIMA — STRICT INDEPENDENT PROJECT DIRECTIVE

> **Document ID:** AIMA-DIR-INDEP-001  
> **Status:** BINDING GOVERNANCE MANDATE  
> **Project Identity:** ABANTO Independent Memory Architecture (AIMA)  

---

## 1. Standalone Identity
AIMA is developed as a **completely standalone and independent memory architecture project**. Its lifecycle, correctness verification, benchmarking, and success or failure are entirely self-contained within `abanto-independent-memory/`.

## 2. Zero External Dependency & Non-Integration
AIMA has **zero** dependency, coupling, linking, or integration with:
* ABANTO OS
* ABANTO-K Kernel
* ETERNITY-X
* `/abanto-os-next/`
* Any existing ABANTO OS memory-management modules or internal kernel structures

No code, crate, header, or internal design is imported, copied, reused, or linked from any external OS or kernel implementation.

## 3. Self-Contained Engineering Stack
AIMA independently owns and maintains:
* Architecture & design specifications (`docs/`)
* Independent memory-management engines (`src/afpm/`, `src/aome/`, `src/anme/`)
* Hardware abstraction interfaces (`src/hal/`)
* Public Rust APIs (`src/lib.rs`, `src/error.rs`)
* Standalone test suites (`cargo xtask test`)
* Standalone benchmarking framework (`benches/aima_benchmarks.rs`, `cargo xtask bench`)
* Build & integrity verification harness (`xtask/`, `MANIFEST.sha256`, `cargo xtask verify`)

## 4. Future Integration Policy
* AIMA is **NOT** being developed as a current ABANTO OS or kernel subsystem.
* Future integration is strictly optional, not assumed, and requires separate explicit authorization after complete independent design, correctness, safety, benchmark, and compatibility audits.
* Compatibility with ABANTO OS is **not** claimed without actual testing.

## 5. Ordered Development Priorities
1. Independent architecture
2. Correctness and memory safety
3. Low CPU and RAM overhead
4. SMP and NUMA scalability
5. Hardware abstraction and portability
6. Extensibility and long-term maintainability
7. Measurable performance
