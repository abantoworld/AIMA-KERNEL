# TASK 43 — SMP Ring-3 Trap State and TLB Shootdown Report

- **Priority:** P1 (High)
- **Status:** `STATICALLY REVIEWED`
- **Target File:** `abanto-kernel-task43/kernel/src/main.rs` (`vmm`, `lapic`, `nexus`, `process`, IDT `global_asm!`)

---

## 1. Root Cause Analysis

### E. Global Ring-3 Trap State Race
- `RING3_TRAP_STATE` was a single global static struct shared across all CPUs. Concurrent Ring-3 execution, `#PF`/`#GP` exceptions, timer preemption, or reschedule IPIs on multiple cores could overwrite `saved_rsp`, `active`, or `fault_*` fields across CPUs, corrupting kernel stacks on trap exit.

### G. Missing Pre-Free Remote TLB Shootdown
- `AddressSpace::unmap_4k` and `AddressSpace::destroy` freed physical frames and page-table pages without first broadcasting a remote TLB shootdown IPI (`IPI_VECTOR_TLB`), leaving remote CPUs with stale TLB translations pointing to reallocated frames.

## 2. Remediations Implemented

### A. Per-CPU Ring-3 Trap State (`process` & `nexus`, lines ~8701..8725, ~9889+)
- Replaced `RING3_TRAP_STATE` with `pub static mut RING3_TRAP_STATES: [Ring3TrapState; MAX_CPUS]`.
- Added `pub extern "C" fn rust_ring3_trap_state_ptr() -> *mut Ring3TrapState` returning `&raw mut RING3_TRAP_STATES[smp::current_cpu_index().min(MAX_CPUS - 1)]`, and `pub fn ring3_trap_active_for_cpu(cpu_idx: usize) -> bool`.
- Updated `enter_ring3_iretq`, `ring3_return_trampoline`, `isr_syscall_stub`, `isr_pf_stub`, `isr_gp_stub`, `exc_common_stub`, `rust_exception_dispatch`, and `process::verify_ring3_protection` to access solely the current CPU's slot (`grep` confirms `0` leftover references to singular `RING3_TRAP_STATE.`).
- Updated `nexus::run_timer_tick_on_cpu`, `on_ipi_resched`, and `on_yield_interrupt` to query `process::ring3_trap_active_for_cpu(cpu)`.

### B. Generation-Based SMP TLB Shootdown Before Frame Release (`vmm` & `nexus`, lines ~837..875, ~1402, ~1515, ~6554)
- Added `TLB_SHOOTDOWN_GEN`, `TLB_SHOOTDOWN_ACK_MASK`, and `TLB_SHOOTDOWN_COMPLETED` atomics plus `vmm::handle_tlb_shootdown_ipi(cpu_idx)` (reloading `CR3` and setting CPU bit in `TLB_SHOOTDOWN_ACK_MASK`).
- Added `vmm::broadcast_tlb_shootdown(retiring_pml4)`:
  - Determines online remote CPUs via `lapic::smp_ready()` / `lapic::is_cpu_online_for_ipi(cpu)`.
  - Sends `IPI_VECTOR_TLB` (`0x42`) to each online peer and bounded-waits for ACKs before returning.
  - Invoked in `AddressSpace::unmap_4k` **before** calling `pmm_free_frame`, and in `AddressSpace::destroy` **before** walking/freeing any user data or page-table frames.
- Updated `nexus::on_ipi_tlb` (line ~6554) to call `vmm::handle_tlb_shootdown_ipi(cpu)` before `lapic::send_eoi()`.
- Updated `nexus::verify_smp_multicore` (`diag |= 1 << 14`) to verify `vmm::tlb_shootdown_completed_count() > pre_shootdowns` across live SMP shootdowns.
