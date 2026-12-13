# AIMA VMM Transactional COW Verification Report (F-02 & F-03)

**Project:** ABANTO Independent Memory Architecture (AIMA)  
**Task:** F-02 (Guard Ownership) & F-03 (Transactional COW with Rollback)  
**Status:** PASSED

---

## 1. Overview & Scope

Findings **F-02** and **F-03** addressed virtual memory management correctness invariants:
- **F-02:** Preventing orphan guard leaks and direct unmapping of edge guard pages belonging to an enclosing payload region.
- **F-03:** Guaranteeing atomic Copy-on-Write (COW) sharing via two-phase execution with deterministic full rollback on OOM or HAL faults.

## 2. Technical Implementation Details

### F-02: Guard Region Ownership
- Edge guard regions are tracked with `guard_owner: Some(payload_start)`.
- Direct attempts to call `unmap_region` on an edge guard return `AimaError::GuardViolation`.
- Unmapping the payload region atomically removes the payload and its associated leading and trailing guard regions.
- VMM teardown filters out owned edge guards to prevent double-unmapping or `GuardViolation` aborts.

### F-03: Transactional Copy-on-Write (COW)
- **Phase 1 (Preflight):** Validates all source page translations, reference counts, destination non-overlapping address rules, and preflights child page table allocations via `preflight_map_range()`. Checks `arena.free_frames() >= needed_dst_tables`.
- **Phase 2 (Staged Commit & Rollback):** Incrementally increments physical frame refcounts, maps destination pages with COW permissions, and write-protects parent pages.
- **Fault-Injection & Rollback Safety:** If any step fails (or if HAL physical write fails via injected faults), `rollback_cow_transaction` restores parent permissions, unmaps committed destination pages, rolls back destination page tables via `rollback_tables_since()`, and decrements physical refcounts in reverse order. `hal.disable_faults()` ensures rollback cleanup succeeds unconditionally.

## 3. Verification Results
- Regression tests `regression_f02` and `regression_f03` verify guard ownership protection, OOM preflight rejection, mid-transaction fault injection at every step (1..=8) with zero memory/frame leaks, and successful subsequent healthy COW sharing.
