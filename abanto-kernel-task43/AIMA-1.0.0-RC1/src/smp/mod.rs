//! AIMA-SMP — Concurrency, Synchronization & Per-CPU Isolation
//! Explicitly differentiates fair mutual-exclusion `IrqTicketLock<T>` (NOT lock-free)
//! from lock-free `TaggedAtomicStack` (`AtomicU64` packed `(idx, aba_tag)` CAS).

use std::cell::UnsafeCell;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::common::CpuId;
use crate::error::{AimaError, AimaResult};

/// Tracks IRQ/preemption critical-section nesting depth symmetrically.
#[derive(Debug, Default)]
pub struct PreemptIrqState {
    depth: AtomicU32,
}

impl PreemptIrqState {
    pub const fn new() -> Self {
        Self {
            depth: AtomicU32::new(0),
        }
    }

    #[inline]
    pub fn enter_critical(&self) -> u32 {
        self.depth.fetch_add(1, Ordering::AcqRel) + 1
    }

    #[inline]
    pub fn leave_critical(&self) -> u32 {
        self.depth.fetch_sub(1, Ordering::AcqRel) - 1
    }

    #[inline]
    pub fn nesting_depth(&self) -> u32 {
        self.depth.load(Ordering::Acquire)
    }
}

/// Contention telemetry exported by `IrqTicketLock<T>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IrqTicketLockStats {
    pub acquisitions: u64,
    pub contended_acquisitions: u64,
    pub spin_iterations: u64,
}

/// Fair FIFO Ticket Spinlock with IRQ/preemption nesting state tracking.
/// Progress guarantee: Fair Mutual Exclusion (NOT lock-free).
#[repr(align(64))]
pub struct IrqTicketLock<T> {
    next_ticket: AtomicU64,
    serving_ticket: AtomicU64,
    acquisitions: AtomicU64,
    contended_acquisitions: AtomicU64,
    spin_iterations: AtomicU64,
    irq_state: PreemptIrqState,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Send for IrqTicketLock<T> {}
unsafe impl<T: Send> Sync for IrqTicketLock<T> {}

impl<T> IrqTicketLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            next_ticket: AtomicU64::new(0),
            serving_ticket: AtomicU64::new(0),
            acquisitions: AtomicU64::new(0),
            contended_acquisitions: AtomicU64::new(0),
            spin_iterations: AtomicU64::new(0),
            irq_state: PreemptIrqState::new(),
            data: UnsafeCell::new(value),
        }
    }

    #[inline]
    pub fn lock(&self) -> IrqTicketGuard<'_, T> {
        let _ = self.irq_state.enter_critical();
        let my_ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        let mut spins = 0u64;

        while self.serving_ticket.load(Ordering::Acquire) != my_ticket {
            spins += 1;
            core::hint::spin_loop();
            if spins & 0x3FF == 0 {
                std::thread::yield_now();
            }
        }

        self.acquisitions.fetch_add(1, Ordering::Relaxed);
        if spins > 0 {
            self.contended_acquisitions.fetch_add(1, Ordering::Relaxed);
            self.spin_iterations.fetch_add(spins, Ordering::Relaxed);
        }

        IrqTicketGuard {
            lock: self,
            my_ticket,
        }
    }

    pub fn stats(&self) -> IrqTicketLockStats {
        IrqTicketLockStats {
            acquisitions: self.acquisitions.load(Ordering::Relaxed),
            contended_acquisitions: self.contended_acquisitions.load(Ordering::Relaxed),
            spin_iterations: self.spin_iterations.load(Ordering::Relaxed),
        }
    }

    #[inline]
    pub fn irq_nesting_depth(&self) -> u32 {
        self.irq_state.nesting_depth()
    }
}

pub struct IrqTicketGuard<'a, T> {
    lock: &'a IrqTicketLock<T>,
    my_ticket: u64,
}

impl<T> Deref for IrqTicketGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for IrqTicketGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for IrqTicketGuard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        self.lock
            .serving_ticket
            .store(self.my_ticket + 1, Ordering::Release);
        let _ = self.lock.irq_state.leave_critical();
    }
}

const EMPTY_IDX: u32 = u32::MAX;

/// Proven lock-free Treiber stack over a pre-allocated slot table using packed
/// `(head_idx: u32, aba_tag: u32)` CAS to mitigate ABA reuse hazards.
#[repr(align(64))]
pub struct TaggedAtomicStack {
    head: AtomicU64,
    next_links: Vec<AtomicU32>,
}

impl TaggedAtomicStack {
    pub fn new(capacity: usize) -> Self {
        let mut links = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            links.push(AtomicU32::new(EMPTY_IDX));
        }
        Self {
            head: AtomicU64::new(Self::pack(EMPTY_IDX, 0)),
            next_links: links,
        }
    }

    #[inline]
    const fn pack(idx: u32, tag: u32) -> u64 {
        ((tag as u64) << 32) | (idx as u64)
    }

    #[inline]
    const fn unpack(word: u64) -> (u32, u32) {
        ((word & 0xFFFF_FFFF) as u32, (word >> 32) as u32)
    }

    /// Lock-free push of slot `idx` (`0..capacity`).
    pub fn push(&self, idx: u32) -> AimaResult<()> {
        if (idx as usize) >= self.next_links.len() {
            return Err(AimaError::InvalidAddress);
        }
        let mut cur = self.head.load(Ordering::Acquire);
        loop {
            let (head_idx, tag) = Self::unpack(cur);
            self.next_links[idx as usize].store(head_idx, Ordering::Relaxed);
            let next = Self::pack(idx, tag.wrapping_add(1));
            match self.head.compare_exchange_weak(
                cur,
                next,
                Ordering::Release,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(actual) => cur = actual,
            }
        }
    }

    /// Lock-free pop returning `Some(idx)` or `None` when empty.
    pub fn pop(&self) -> Option<u32> {
        let mut cur = self.head.load(Ordering::Acquire);
        loop {
            let (head_idx, tag) = Self::unpack(cur);
            if head_idx == EMPTY_IDX {
                return None;
            }
            let next_idx = self.next_links[head_idx as usize].load(Ordering::Acquire);
            let next = Self::pack(next_idx, tag.wrapping_add(1));
            match self.head.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(head_idx),
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.next_links.len()
    }
}

/// Cache-line-padded sharded per-CPU container supporting safe CPU offline/migration drain.
#[repr(align(64))]
struct CpuShard<T> {
    items: IrqTicketLock<Vec<T>>,
}

pub struct ShardedCpuCache<T> {
    shards: Vec<CpuShard<T>>,
}

impl<T> ShardedCpuCache<T> {
    pub fn new(cpu_count: usize) -> Self {
        let count = cpu_count.max(1);
        let mut shards = Vec::with_capacity(count);
        for _ in 0..count {
            shards.push(CpuShard {
                items: IrqTicketLock::new(Vec::new()),
            });
        }
        Self { shards }
    }

    #[inline]
    fn shard_idx(&self, cpu: CpuId) -> usize {
        (cpu.0 as usize) % self.shards.len()
    }

    pub fn push_local(&self, cpu: CpuId, item: T) {
        let idx = self.shard_idx(cpu);
        self.shards[idx].items.lock().push(item);
    }

    pub fn pop_local(&self, cpu: CpuId) -> Option<T> {
        let idx = self.shard_idx(cpu);
        self.shards[idx].items.lock().pop()
    }

    /// Drains every item queued on `cpu` cleanly during CPU hot-unplug or thread migration.
    pub fn drain_cpu_cache(&self, cpu: CpuId) -> Vec<T> {
        let idx = self.shard_idx(cpu);
        let mut guard = self.shards[idx].items.lock();
        core::mem::take(&mut *guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn test_tagged_atomic_stack_multithread_lock_free() {
        let stack = Arc::new(TaggedAtomicStack::new(256));
        for i in 0..256u32 {
            stack.push(i).unwrap();
        }
        let mut handles = Vec::new();
        for _ in 0..4 {
            let s = Arc::clone(&stack);
            handles.push(thread::spawn(move || {
                let mut local = Vec::new();
                while let Some(v) = s.pop() {
                    local.push(v);
                }
                for v in local {
                    s.push(v).unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let mut seen = [false; 256];
        while let Some(v) = stack.pop() {
            seen[v as usize] = true;
        }
        assert!(seen.iter().all(|&x| x));
    }
}
