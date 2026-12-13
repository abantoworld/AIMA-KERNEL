# ABANTO Independent Memory Architecture (AIMA) — Architecture Specification

> **Document ID:** AIMA-SPEC-ARCH-001  
> **Status:** ACTIVE STANDALONE BASELINE  
> **Project Relationship:** Completely Independent Engineering Project (NOT an OS/Kernel Subsystem)  

---

## 1. Executive Summary
**ABANTO Independent Memory Architecture (AIMA)** is a completely standalone, clean-room three-engine memory management architecture project.

AIMA is **NOT** a current subsystem of ABANTO OS, ABANTO-K Kernel, ETERNITY-X, or `/abanto-os-next/`, and carries zero dependencies on any external operating system or kernel source code.

AIMA cleanly separates physical extent management, guarded object caching, and NUMA/CXL topology orchestration into independent modules:

1. **AFPM (Abanto Frame & Page Manager):** Physical memory management via Continuous Extent Matrix, avoiding Buddy Allocator power-of-two rounding waste.
2. **AOME (Abanto Object Memory Engine):** Typed object cache with per-CPU magazine buffers, generational quarantine against UAF, and 64-bit canary guard bands.
3. **ANME (Abanto Non-uniform Memory Engine):** Topology orchestrator for local DDR5, near HBM tiers, and CXL.mem far-memory with graceful fallback when unsupported.
4. **HAL (Hardware Abstraction Layer):** Architecture-agnostic boundary isolating hardware interfaces (x86-64, ARM64, RISC-V).
