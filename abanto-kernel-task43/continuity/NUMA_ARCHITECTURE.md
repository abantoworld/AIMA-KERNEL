# ABANTO OS — NUMA Architecture Specification (Task 19 & Integrated Tasks 17–18)

## 1. Architectural Scope & Locality Model
ABANTO OS implements non-uniform memory access (NUMA) awareness across ACPI, PMM, and NEXUS Scheduler:
1. **ACPI Discovery (`pub mod acpi`):**
   - Discovers `SRAT` and `SLIT` alongside `APIC` (MADT) in XSDT/RSDT.
   - Validates signature, length, 8-bit ACPI checksum, and record lengths.
   - SRAT Type 0 (Processor Local APIC Affinity), Type 1 (Memory Affinity), Type 2 (Processor Local x2APIC Affinity).
   - SLIT Matrix: $N \times N$ matrix of normalized locality distances (local = 10, remote >= 11).
2. **Sparse Proximity Domains & Fallback (`pub mod numa`):**
   - Supports up to `MAX_NUMA_NODES = 8`.
   - Handles sparse or non-contiguous proximity domains (e.g., `[0, 2]`, `[1, 3]`) by indexing SLIT matrix via actual SRAT proximity-domain ID.
   - Unmapped CPUs automatically fall back to Node 0.
   - When SRAT/SLIT are absent or invalid, system falls back to deterministic single-node UMA mode (`fallback_single_node = 1`).
3. **Memory Range Sanitization & Physical Frame Ownership:**
   - Overlapping physical memory ranges are trimmed and clamped deterministically.
   - `FRAME_NODE_OWNER` tracks node assignment for all frames `1024..32768` (4 MiB to 128 MiB).
   - Reserved low memory frames `0..1023` (0..4 MiB) are excluded from node allocation and protected from freeing.
4. **NUMA-Aware Physical Memory Manager (`PhysicalMemoryManager`):**
   - Local-Node-First Allocation: attempts frame allocation on calling CPU's NUMA node.
   - SLIT-Ordered Remote Fallback: if local node is exhausted, iterates remote nodes sorted ascending by SLIT distance.
   - Atomic Accounting: tracks per-node free frames, allocated frames, and remote fallback counts (`NODE_REMOTE_FALLBACKS`).
   - Double-Free Guard: `free_frame` verifies physical address alignment, checks reserved range, and decrements owner node's allocated counter exactly once.
5. **NEXUS NUMA-Aware Scheduler (`nexus`):**
   - Threads track `preferred_node` in TCB.
   - `bind_thread_to_numa_node(tid, node)` constrains CPU affinity to cores residing on target node.
   - Work Stealing: idle cores search local-node runqueues first, then search remote nodes in ascending SLIT distance order.
   - Pre-Halt Drain: migrating threads from a halting CPU prioritizes node-local peers before remote nodes.
