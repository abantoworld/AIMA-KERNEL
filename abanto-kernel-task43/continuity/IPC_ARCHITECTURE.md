# ABANTO OS — Advanced IPC & Shared Memory Architecture (Task 16)
1. **Process Mailboxes:** Asynchronous message passing between processes with ring-buffer storage and owner-PID dispatch.
2. **Named & Anonymous Pipes:** 4 KiB ring buffers registered in ARS (`[ARS]/ipc/pipes/*`) with read/write synchronization.
3. **Shared Memory Mapping:** Physical frame allocation via PMM and zero-overhead virtual mapping into target process address space with isolated `CR3` table entries.
4. **SECURA Capability Integration:** Mandatory capability token validation (`RIGHT_READ`, `RIGHT_WRITE`) for shared memory creation and mapping.
5. **SMP-Safe Synchronization:** Hierarchical `IrqSpinLock` protecting global IPC core state across multiple CPU cores.
