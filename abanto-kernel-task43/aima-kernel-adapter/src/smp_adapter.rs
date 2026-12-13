use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::error::{AimaError, AimaResult};

pub const MAX_SMP_CPUS: usize = 16;
pub const MAX_SMP_NUMA_NODES: usize = 8;

/// Tracks IRQ/preemption critical-section nesting depth symmetrically (AIMA-SMP semantics).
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
        let mut cur = self.depth.load(Ordering::Acquire);
        loop {
            let next = cur.saturating_sub(1);
            match self.depth.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return next,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    pub fn nesting_depth(&self) -> u32 {
        self.depth.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SmpCpuNodeSnapshot {
    pub cpu_idx: usize,
    pub apic_id: u32,
    pub node_id: u8,
    pub registered: bool,
    pub online: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SmpAdapterStats {
    pub registered_cpus: usize,
    pub online_cpus: usize,
    pub cpu_node_remaps: u64,
    pub cpu_online_events: u64,
    pub cpu_offline_events: u64,
    pub irq_depth: u32,
}

struct SmpCpuSlot {
    apic_id: AtomicU32,
    node_id: AtomicU8,
    registered: AtomicBool,
    online: AtomicBool,
}

impl SmpCpuSlot {
    const fn empty() -> Self {
        Self {
            apic_id: AtomicU32::new(0),
            node_id: AtomicU8::new(0),
            registered: AtomicBool::new(false),
            online: AtomicBool::new(false),
        }
    }
}

/// Lock-free `#![no_std]` AIMA-SMP CPU/NUMA association & lifecycle telemetry registry.
/// Zero-initialized in `const fn new()` so static instances stay in `.bss`.
pub struct AimaSmpRegistry {
    slots: [SmpCpuSlot; MAX_SMP_CPUS],
    node_cpu_masks: [AtomicU64; MAX_SMP_NUMA_NODES],
    registered_count: AtomicUsize,
    online_mask: AtomicU64,
    cpu_node_remaps: AtomicU64,
    cpu_online_events: AtomicU64,
    cpu_offline_events: AtomicU64,
    preempt_irq: PreemptIrqState,
}

impl AimaSmpRegistry {
    pub const fn new() -> Self {
        Self {
            slots: [const { SmpCpuSlot::empty() }; MAX_SMP_CPUS],
            node_cpu_masks: [const { AtomicU64::new(0) }; MAX_SMP_NUMA_NODES],
            registered_count: AtomicUsize::new(0),
            online_mask: AtomicU64::new(0),
            cpu_node_remaps: AtomicU64::new(0),
            cpu_online_events: AtomicU64::new(0),
            cpu_offline_events: AtomicU64::new(0),
            preempt_irq: PreemptIrqState::new(),
        }
    }

    pub fn reset(&self) {
        for i in 0..MAX_SMP_CPUS {
            self.slots[i].apic_id.store(0, Ordering::Release);
            self.slots[i].node_id.store(0, Ordering::Release);
            self.slots[i].registered.store(false, Ordering::Release);
            self.slots[i].online.store(false, Ordering::Release);
        }
        for n in 0..MAX_SMP_NUMA_NODES {
            self.node_cpu_masks[n].store(0, Ordering::Release);
        }
        self.registered_count.store(0, Ordering::Release);
        self.online_mask.store(0, Ordering::Release);
    }

    fn rebuild_node_masks(&self) {
        let mut masks = [0u64; MAX_SMP_NUMA_NODES];
        let reg = self.registered_count.load(Ordering::Acquire).min(MAX_SMP_CPUS);
        for c in 0..reg {
            if self.slots[c].registered.load(Ordering::Acquire) {
                let nid = (self.slots[c].node_id.load(Ordering::Acquire) as usize)
                    .min(MAX_SMP_NUMA_NODES - 1);
                masks[nid] |= 1u64 << (c as u64);
            }
        }
        for n in 0..MAX_SMP_NUMA_NODES {
            self.node_cpu_masks[n].store(masks[n], Ordering::Release);
        }
    }

    pub fn register_cpu(&self, cpu_idx: usize, apic_id: u32, online: bool) -> AimaResult<()> {
        if cpu_idx >= MAX_SMP_CPUS {
            return Err(AimaError::CapacityExceeded);
        }
        let reg = self.registered_count.load(Ordering::Acquire).min(MAX_SMP_CPUS);
        for i in 0..reg {
            if i != cpu_idx
                && self.slots[i].registered.load(Ordering::Acquire)
                && self.slots[i].apic_id.load(Ordering::Acquire) == apic_id
            {
                return Err(AimaError::RegionOverlap);
            }
        }
        self.slots[cpu_idx].apic_id.store(apic_id, Ordering::Release);
        self.slots[cpu_idx].registered.store(true, Ordering::Release);
        self.slots[cpu_idx].online.store(online, Ordering::Release);
        if online {
            self.online_mask.fetch_or(1u64 << (cpu_idx as u64), Ordering::AcqRel);
        } else {
            self.online_mask.fetch_and(!(1u64 << (cpu_idx as u64)), Ordering::AcqRel);
        }

        let mut cur = self.registered_count.load(Ordering::Acquire);
        let needed = cpu_idx + 1;
        while cur < needed {
            match self.registered_count.compare_exchange_weak(
                cur,
                needed,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        self.rebuild_node_masks();
        Ok(())
    }

    pub fn set_cpu_online(&self, cpu_idx: usize, online: bool) -> AimaResult<()> {
        if cpu_idx >= MAX_SMP_CPUS || !self.slots[cpu_idx].registered.load(Ordering::Acquire) {
            return Err(AimaError::InvalidRange);
        }
        let was_online = self.slots[cpu_idx].online.swap(online, Ordering::AcqRel);
        if online {
            self.online_mask.fetch_or(1u64 << (cpu_idx as u64), Ordering::AcqRel);
            if !was_online {
                self.cpu_online_events.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            self.online_mask.fetch_and(!(1u64 << (cpu_idx as u64)), Ordering::AcqRel);
            if was_online {
                self.cpu_offline_events.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    pub fn set_cpu_node(
        &self,
        cpu_idx: usize,
        node_id: u8,
        node_count: usize,
    ) -> AimaResult<(u8, u8)> {
        let valid_nodes = node_count.clamp(1, MAX_SMP_NUMA_NODES);
        if cpu_idx >= MAX_SMP_CPUS {
            return Err(AimaError::InvalidRange);
        }
        if (node_id as usize) >= valid_nodes {
            return Err(AimaError::UnsupportedNode);
        }
        let old = self.slots[cpu_idx].node_id.swap(node_id, Ordering::AcqRel);
        if old != node_id {
            self.cpu_node_remaps.fetch_add(1, Ordering::Relaxed);
        }
        self.rebuild_node_masks();
        Ok((old, node_id))
    }

    pub fn remap_cpu_by_apic(
        &self,
        apic_id: u32,
        new_node: u8,
        node_count: usize,
    ) -> AimaResult<(usize, u8, u8)> {
        let cpu_idx = self.apic_to_cpu_index(apic_id).ok_or(AimaError::InvalidRange)?;
        let (old, new) = self.set_cpu_node(cpu_idx, new_node, node_count)?;
        Ok((cpu_idx, old, new))
    }

    #[inline]
    pub fn cpu_node(&self, cpu_idx: usize) -> u8 {
        if cpu_idx < MAX_SMP_CPUS {
            self.slots[cpu_idx].node_id.load(Ordering::Acquire)
        } else {
            0
        }
    }

    #[inline]
    pub fn cpu_apic_id(&self, cpu_idx: usize) -> u32 {
        if cpu_idx < MAX_SMP_CPUS && self.slots[cpu_idx].registered.load(Ordering::Acquire) {
            self.slots[cpu_idx].apic_id.load(Ordering::Acquire)
        } else {
            0
        }
    }

    pub fn apic_to_cpu_index(&self, apic_id: u32) -> Option<usize> {
        let reg = self.registered_count.load(Ordering::Acquire).min(MAX_SMP_CPUS);
        for c in 0..reg {
            if self.slots[c].registered.load(Ordering::Acquire)
                && self.slots[c].apic_id.load(Ordering::Acquire) == apic_id
            {
                return Some(c);
            }
        }
        None
    }

    #[inline]
    pub fn node_cpu_mask(&self, node_id: usize) -> u64 {
        if node_id < MAX_SMP_NUMA_NODES {
            self.node_cpu_masks[node_id].load(Ordering::Acquire)
        } else {
            0
        }
    }

    #[inline]
    pub fn online_mask(&self) -> u64 {
        self.online_mask.load(Ordering::Acquire)
    }

    #[inline]
    pub fn online_mask_for_node(&self, node_id: usize) -> u64 {
        self.node_cpu_mask(node_id) & self.online_mask()
    }

    #[inline]
    pub fn registered_cpus(&self) -> usize {
        self.registered_count.load(Ordering::Acquire).min(MAX_SMP_CPUS)
    }

    #[inline]
    pub fn enter_critical(&self) -> u32 {
        self.preempt_irq.enter_critical()
    }

    #[inline]
    pub fn leave_critical(&self) -> u32 {
        self.preempt_irq.leave_critical()
    }

    pub fn cpu_snapshot(&self, cpu_idx: usize) -> Option<SmpCpuNodeSnapshot> {
        if cpu_idx >= MAX_SMP_CPUS || !self.slots[cpu_idx].registered.load(Ordering::Acquire) {
            return None;
        }
        Some(SmpCpuNodeSnapshot {
            cpu_idx,
            apic_id: self.slots[cpu_idx].apic_id.load(Ordering::Acquire),
            node_id: self.slots[cpu_idx].node_id.load(Ordering::Acquire),
            registered: true,
            online: self.slots[cpu_idx].online.load(Ordering::Acquire),
        })
    }

    pub fn stats(&self) -> SmpAdapterStats {
        let omask = self.online_mask();
        SmpAdapterStats {
            registered_cpus: self.registered_cpus(),
            online_cpus: omask.count_ones() as usize,
            cpu_node_remaps: self.cpu_node_remaps.load(Ordering::Acquire),
            cpu_online_events: self.cpu_online_events.load(Ordering::Acquire),
            cpu_offline_events: self.cpu_offline_events.load(Ordering::Acquire),
            irq_depth: self.preempt_irq.nesting_depth(),
        }
    }
}
