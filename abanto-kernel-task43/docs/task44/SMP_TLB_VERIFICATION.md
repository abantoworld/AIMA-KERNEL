# TASK 44 — SMP Per-CPU Trap State & Remote TLB Shootdown Verification

**Runtime SMP / QEMU Verification Status:** **`NOT TESTED`** (`cargo`, `rustc`, `nasm`, and `qemu-system-x86_64` unavailable, Exit Code `127`)  
**Static Code Verification:** **REVIEWED** (`kernel/src/main.rs`)

---

## 1. Per-CPU Ring-3 Trap State Audit

| Component | Source Location | Static Finding | Runtime Status |
|---|---|---|---|
| **Per-CPU Array** | `kernel/src/main.rs:8695-8754` | Replaced shared global trap state with `RING3_TRAP_STATES: [Ring3TrapState; MAX_CPUS]` aligned to 64 bytes (`cache-line` separation). | **NOT TESTED** |
| **Lookup Helper** | `rust_ring3_trap_state_ptr()`, `ring3_trap_active_for_cpu(cpu)` (`8718-8754`) | Indexes safely via `lapic::current_cpu_index().min(MAX_CPUS - 1)`. | **NOT TESTED** |
| **Ring-3 Entry / Exit** | `enter_ring3_iretq` (`9279-9329`), `ring3_return_trampoline` (`9331-9348`) | Saves per-CPU `saved_rsp`, `saved_cr3`, and callee-saved registers before `iretq`; clears `[rax + 0]` (`active = 0`) and restores `cr3`, callee-saved regs, and `rsp` on exit. | **NOT TESTED** |
| **Exception & Syscall Paths** | `exc_common_stub` (`9857-9895`), `isr_syscall_stub` (`9531-9560`), `rust_exception_dispatch` (`9006-9180`) | Isolates `#DE`, `#BR`, `#UD`, `#GP`, `#PF`, `#XM` from CPL=3 when `ring3_trap_active_for_cpu(cpu)` is true; `SYS_EXIT` routes via `ring3_return_trampoline` only when trap state is active. | **NOT TESTED** |
| **Preemption & IPI Interaction** | `nexus::run_timer_tick_on_cpu`, `on_ipi_resched` (`6320-6560`), `gdt::set_rsp0_for_cpu` (`1733-1758`) | Tracks per-CPU kernel `RSP0` / `IST1` (`CPU_TSSS[idx]`, `CPU_STACKS[idx]`) and only schedules preempted user context back on valid per-CPU state. | **NOT TESTED** |

---

## 2. Remote TLB Shootdown & Safe Address-Space Destruction Audit

| Component | Source Location | Static Finding | Runtime Status |
|---|---|---|---|
| **TLB IPI Handler** | `vmm::handle_tlb_shootdown_ipi()` (`815-845`), `nexus::on_ipi_tlb()` (`6545-6575`), `ipi_tlb_stub` (`9441-9460`) | Reloads `CR3` when shootdown target VA is `0` (full flush) or executes `invlpg [va]` for single-page invalidation, then increments `TLB_SHOOTDOWN_ACK` (`Ordering::Release`) and `TLB_SHOOTDOWNS_COMPLETED`. | **NOT TESTED** |
| **Shootdown Broadcast** | `vmm::broadcast_tlb_shootdown(vaddr)` (`847-922`) | Counts online active APs (`c != self_cpu` where `lapic_enabled` and `cpu_is_active`), sends `IPI_VECTOR_TLB` (`0x42`), waits up to `spin < 500_000` for `ack_target` before returning, and increments shootdown completion telemetry. | **NOT TESTED** |
| **Unmap & Space Destruction Order** | `AddressSpace::unmap_4k` (`1268-1328`), `AddressSpace::destroy` (`1330-1373`) | `destroy()` detaches user PML4 slots first, switches back to kernel `CR3` if active, invokes `broadcast_tlb_shootdown(0)` across remote CPUs, and **only afterwards** frees PT/PD/PDPT/PML4 and leaf physical frames. | **NOT TESTED** |
| **SMP Regression Check** | `nexus::verify_smp_multicore` (`7293-7469, 7541-7566`) | Exercises concurrent BSP + AP Ring-3 execution, AP-side `#PF` fault isolation, burst `IPI_VECTOR_TLB` delivery, and asserts `tlb_shootdown_completed_count()` advances during `clear_finished_processes()` (`diag |= 1 << 14` on failure). | **NOT TESTED** |

### Independent Static Architectural Observations
1. **Single Global Shootdown Mailbox:** `TLB_SHOOTDOWN_TARGET_VA` and `TLB_SHOOTDOWN_ACK` are global atomics (`vmm`, lines `806-813`) without a dedicated shootdown mutex. Under the current kernel usage (`clear_finished_processes()` / `PROCESS_LOCK`), shootdowns execute sequentially; if concurrent address-space teardowns from two CPUs ever invoke `broadcast_tlb_shootdown` in parallel without serialization, target/ack updates could interleave.
2. **Bounded Spin Timeout:** `broadcast_tlb_shootdown` stops spinning at `500_000` iterations (`line 903`) if an AP fails to acknowledge, preventing an infinite hang but assuming responsive AP interrupts during normal operation.
3. **Runtime Proof Missing:** Multi-vCPU TLB shootdown, Ring-3 parallel preemption on BSP/APs, and zero-frame-leak cleanup remain **`NOT TESTED`** until run under QEMU (`-smp 2` / `-smp 4`).
