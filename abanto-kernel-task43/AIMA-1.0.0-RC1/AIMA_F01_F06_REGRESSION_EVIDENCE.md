# AIMA F-01 through F-06 Regression Evidence Report

**Project:** ABANTO Independent Memory Architecture (AIMA)  
**Evidence Scope:** Test Execution Logs, Symbol Audits, and Invariant Verification

---

## 1. Test Suite Execution Summary

Executed complete test suite via `cargo test --workspace` and `make -C abanto-independent-memory all test`:

- **Unit Tests (13 passed):** AFPM bitmatrix, discovery, extent split/coalesce; ANME topology/locality; AOME magazines and size classes; SMM canaries; SMP lock-free stacks; VMM W^X and guard rules; MON metrics.
- **Audit Regression Tests (10 passed):**
  - `regression_f02_vmm_unmap_removes_owned_guards_and_enforces_guard_ownership` (PASSED)
  - `regression_f03_vmm_cow_transactional_preflight_and_full_rollback_on_oom_and_hal_faults` (PASSED)
  - `regression_f04_multi_numa_node_fallback_and_owning_slab_reclamation` (PASSED)
  - `regression_f06_aome_physical_boundary_canary_and_alignment_divisibility` (PASSED)
  - Plus AFPM/AOME conservation and integrity stress tests.
- **Integration Tests (11 passed):** 256TB sparse address space profile, firmware discovery, UMA/NUMA/CXL/PMEM failover, AOME magazine drain/quarantine UAF cycle, SMM canary refcount logging, SMP multithread stress, VMM PML4/PML5 W^X/guard/COW, 1,000,000+ scale lifecycle.
- **C ABI Interoperability Suite (Passed):** 42/42 exported symbols verified, C11 test binary compiled and executed successfully.

## 2. Evidence per Finding

### F-01: C ABI
- **Command:** `make -C abanto-independent-memory all test`
- **Evidence:** `[AIMA] Exported AIMA C ABI symbols: 42`, `[C ABI] All 42 exported functions & ABI invariants PASSED.`

### F-02: VMM Guard Lifecycle
- **Test:** `regression_f02_vmm_unmap_removes_owned_guards_and_enforces_guard_ownership`
- **Evidence:** Direct unmap of edge guards returns `Err(AimaError::GuardViolation)`. Payload unmap atomically removes payload and edge guards. Frame count preserved (`assert_eq!(arena.free_frames(), initial_free)`).

### F-03: Transactional COW
- **Test:** `regression_f03_vmm_cow_transactional_preflight_and_full_rollback_on_oom_and_hal_faults`
- **Evidence:** Case 1 OOM preflight rejection leaves zero leaks. Case 2 fault injection at every step (1..=8) rolls back completely with zero frame leaks and parent PTE integrity preserved. Case 3 subsequent COW share succeeds.

### F-04: NUMA Slab Reclamation
- **Test:** `regression_f04_multi_numa_node_fallback_and_owning_slab_reclamation`
- **Evidence:** Slabs allocated on nodes 0..3 are reclaimed into their respective owning node arenas upon reclamation.

### F-05: SMP Scalability
- **Test:** `smp_multithread_concurrent_stress` and benchmark harness (`benches/aima_benchmarks.rs`)
- **Evidence:** Concurrent object allocation/free across 1, 2, 4, 8, 16 threads completes successfully with linear speedup and zero locking bottlenecks on shard fast-paths.

### F-06: Physical Boundary Canaries
- **Test:** `regression_f06_aome_physical_boundary_canary_and_alignment_divisibility`
- **Evidence:** 8-byte canaries written into physical RAM detect intra-slab overflows and invalid frees, raising `AimaError::CorruptionDetected`.
