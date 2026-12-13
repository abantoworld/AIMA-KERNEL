# ABANTO Independent Memory Architecture (AIMA) — Interface Contracts

> **Document ID:** AIMA-CONTRACTS-001  
> **Status:** APPROVED BASELINE  

---

## Engine Contract Invariants:
* **AFPM:** `allocate_extent(count, align)` returns exactly `count` contiguous frames. Never rounds up to powers-of-two.
* **AOME:** `free(obj)` places objects into quarantine for $N$ epochs. Double-frees return immediate errors.
* **ANME:** Near-memory locality target is $\ge 95\%$ across dynamic access shifts (`DESIGN TARGET — UNVERIFIED`).
