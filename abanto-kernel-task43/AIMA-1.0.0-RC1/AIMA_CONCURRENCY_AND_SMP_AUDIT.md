# AIMA — Concurrency & SMP Scalability Audit Report

**Document Type:** Independent Concurrency, Lock-Ordering, & Scalability Evaluation  
**Audit Date:** 2026-12-12  
**Host Test Topology:** 2 hardware threads (Linux 4.19.0-gvisor x86_64), OS-scheduled `std::thread` simulation  
**Related Master Audit:** `AIMA_INDEPENDENT_FINAL_ENGINEERING_AUDIT.md`

---

## 1. Concurrency Architecture & Primitives Audited

1. **`IrqTicketLock<T>` (`src/smp/mod.rs:42-144`):** Fair FIFO ticket lock tracking `next_ticket` / `serving_ticket` atomics (`Ordering::Relaxed` fetch_add -> `Acquire` spin wait -> `Release` unlock) and `AtomicU64` contention telemetry.
2. **`TaggedAtomicStack` (`src/smp/mod.rs:146-248`):** Fixed-capacity lock-free LIFO freelist encoding `(epoch_tag: u32, head_idx: u32)` inside a single 64-bit `AtomicU64` (`CAS Acquire/Relaxed`, 32-bit epoch tag against ABA).
3. **`PerCpuWorkspaces` (`src/smp/mod.rs:250-270`):** Cache-line-padded (`#[repr(align(64))]`) per-CPU slots holding local operation counters.
4. **`AimaEngine` Synchronization Topology (`src/lib.rs:25-33, 167-212`):** `anme: IrqTicketLock<AnmeEngine>`, `aome: IrqTicketLock<AomeEngine>`, `vmm_registry: IrqTicketLock<Vec<Asid>>`, `smm_log: IrqTicketLock<SafetyLog>`, `monitor: AimaMonitor` (`AtomicU64` / `AtomicU8`).

---

## 2. Empirical Multi-Thread Scaling Measurements (`--release`)

Executed via `cargo test --release --test audit_verification_tests audit_smp_scaling_and_metadata_accounting_report -- --nocapture` (`10,000` alloc+free pairs per thread = `20,000` ops/thread; `MonitoringMode::Disabled`):

### 2.1 `AimaEngine::alloc_object` / `free_object` Scaling
| Threads | Total Ops | Elapsed (ms) | Mean ns/op | Scaling vs. 1T | `anme` Contended / Total | `aome` Contended / Total |
| :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **1** | 20,000 | 2.18 ms | **109.1 ns/op** | 1.00x (baseline) | 0 / 20,000 (0.0%) | 0 / 20,000 (0.0%) |
| **2** | 40,000 | 16.43 ms | **410.7 ns/op** | **0.27x** (3.76x slower) | **21,334 / 40,000 (53.3%)** | 0 / 40,000 (0.0%) |
| **4** | 80,000 | 2,113.25 ms | **26,415.6 ns/op** | **0.004x** (242x slower) | **75,995 / 80,000 (95.0%)** | 0 / 80,000 (0.0%) |

### 2.2 Isolated `TaggedAtomicStack` (256 slots, Lock-Free ABA-Tagged) Scaling
| Threads | Total Ops | Elapsed (ms) | Mean ns/op | Notes |
| :---: | :---: | :---: | :---: | :--- |
| **1** | 100,000 | 1.60 ms | **16.0 ns/op** | Cache-hot single-core CAS loop |
| **2** | 200,000 | 57.14 ms | **285.7 ns/op** | Expected cache-line bouncing across 2 shared cores on single head word |
| **4** | 400,000 | 107.62 ms | **269.0 ns/op** | Bounded without lock-convoy cliff (compared to 26.4 us/op on `AimaEngine`) |

---

## 3. Critical & High Concurrency Findings

### 3.1 `F-05` [HIGH] — Global `anme` Lock Serializes Per-CPU Magazines & Masks Contention Metrics
* **Evidence:** In `src/lib.rs:167-175` and `200-206`, `AimaEngine` holds **both** `self.anme.lock()` (first) and `self.aome.lock()` (second) across every `alloc_object()` and `free_object()` call — *even when the request hits the CPU's local L1 magazine without touching `AFPM` or `ANME`!*
* **Hidden Telemetry Defect:** Because all threads wait at `self.anme.lock()`, `self.aome.stats().contended_acquisitions` remains `0 / 200,000` (`[BENCH SMP]` in `benches/aima_benchmarks.rs`), creating an illusion of zero AOME lock contention while `anme` suffers **95.0% contention** and a **242x latency collapse** at 4 threads on a 2-vCPU host (exceeding the 2-core ticket fairness budget and triggering `std::thread::yield_now()` oversubscription storms).
* **Requirement Violation:** Fails charter requirement `AIMA-REQ-P2` (*"No global spinlocks on per-CPU magazine fast-path operations"*) and `AIMA-REQ-P6` (*"Zero global mutexes or spinlocks acquired on L1 magazine allocation/free paths"*).

### 3.2 `F-12` [MEDIUM] — Simulated Per-Lock IRQ State & Non-Kernel Yielding
* **Evidence (`src/smp/mod.rs:14-35, 92-104`):**
  1. `PreemptIrqState` stores `preempt_disable_depth` and `irq_saved` on `IrqTicketLock<T>` rather than per-CPU hardware state; nested acquisition of *two different locks* (`anme` then `aome`) drops IRQ/preemption nesting state onto separate lock objects instead of a monotonic per-CPU IRQ-disable counter, risking premature interrupt re-enabling if lock release order ever differs from acquisition order in bare-metal code.
  2. `IrqTicketLock::lock()` invokes `std::thread::yield_now()` every 1,024 spins (`line 100`), which depends on host OS scheduler syscalls and cannot run inside `#![no_std]` kernel interrupt contexts.

---

## 4. Lock-Ordering & Deadlock Analysis

| Subsystem Call Path | Lock Acquisition Order | Deadlock Risk |
| :--- | :--- | :--- |
| `AimaEngine::alloc_object` / `free_object` | `anme` -> `aome` -> (on error: drops `aome`, `anme`, then `smm_log`) | **Safe (Consistent Hierarchy)** — `smm_log` is always acquired outside `anme`/`aome`. |
| `AimaEngine::write_object` / `read_object` | `aome` -> (on error: drops `aome`, then `smm_log`) | **Safe** — Single lock + `smm_log` after release. |
| `AimaEngine::alloc_frames` / `free_frames` | `anme` -> (on error: drops `anme`, then `smm_log`) | **Safe** |
| `AimaEngine::audit_all` | `anme` -> `aome` -> (on error: drops `aome`, `anme`, then `smm_log`) | **Safe** — Matches `alloc_object` order `anme -> aome`. |
| `AimaEngine::reclaim_empty_slabs` | `anme` -> `aome` | **Safe Lock Order / Broken Multi-NUMA Logic (`F-04`)** |

* **Finding:** Within the current `src/lib.rs` API, lock ordering is strictly hierarchical (`anme -> aome`, never inverted). However, `AimaEngine` exposes `pub fn anme(&self)` and `pub fn aome(&self)` directly to callers (`tests/integration_tests.rs:170, 245`), so external callers locking `aome` before `anme` can invert order and deadlock.

---

## 5. Atomic Memory Ordering & ABA Verification

* **`TaggedAtomicStack` (`src/smp/mod.rs:177-247`):** Uses `Acquire` on `load`, `Acquire`/`Relaxed` on CAS success/failure in `pop()`, and `Release`/`Relaxed` in `push()`. Combined with 32-bit epoch tagging on every push/pop, ABA hazard probability is bounded to $2^{-32}$ wraps between preemption of a single CAS window — sound under current single-slab/fixed-slot indices (`test_tagged_atomic_stack_multithread_lock_free` passes).
* **`AimaMonitor` (`src/mon/mod.rs:130-198`):** Uses `Acquire`/`Release` on mode switches (`AtomicU8`) and `Relaxed` fetch-add for fast telemetry counters plus `AcqRel` CAS loop for `peak_active_bytes`. Monotonic peak tracking is lock-free and race-free; only cross-mode toggling (`Disabled -> Detailed`) exhibits `active_bytes` drift (`F-12`).
