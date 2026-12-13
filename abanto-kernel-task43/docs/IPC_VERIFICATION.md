# ABANTO OS — IPC Verification Report (Task 16 / Task 19 Branch)
- **Status:** Baseline preserved from Task 16/17/18; Task 19 branch awaiting Rust/QEMU toolchain run (`NOT RUN`).
- **Tests Covered in Kernel Self-Test:** Mailbox send/receive, named pipe creation/write/read, capability permission enforcement, shared memory allocation (now NUMA-local via `PhysicalMemoryManager::allocate_frame()`) and isolated `CR3` mapping, 0 leaks.
