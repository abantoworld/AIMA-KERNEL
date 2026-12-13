use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

pub const MON_MAX_NUMA_NODES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MonitoringMode {
    Disabled = 0,
    LowOverhead = 1,
    Detailed = 2,
}

impl MonitoringMode {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Disabled,
            1 => Self::LowOverhead,
            _ => Self::Detailed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MemoryPressure {
    Normal = 0,
    Elevated = 1,
    Critical = 2,
    Exhausted = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LatencyPercentiles {
    pub samples: usize,
    pub min: u64,
    pub avg: u64,
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
    pub max: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MonitorSnapshot {
    pub alloc_ops: u64,
    pub free_ops: u64,
    pub oom_events: u64,
    pub bytes_allocated: u64,
    pub bytes_freed: u64,
    pub active_bytes: u64,
    pub peak_active_bytes: u64,
    pub cow_faults: u64,
    pub tlb_shootdowns: u64,
    pub wx_violations: u64,
    pub canary_mismatches: u64,
    pub local_alloc_hits: u64,
    pub remote_fallbacks: u64,
    pub vmm_page_allocs: u64,
    pub topology_updates: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NodeMonitorSnapshot {
    pub node_id: usize,
    pub local_alloc_hits: u64,
    pub remote_fallbacks: u64,
    pub alloc_ops: u64,
    pub free_ops: u64,
    pub bytes_allocated: u64,
    pub bytes_freed: u64,
    pub active_bytes: u64,
    pub peak_active_bytes: u64,
    pub vmm_page_allocs: u64,
    pub topology_updates: u64,
    pub oom_events: u64,
}

struct NodeAtomicCounters {
    local_alloc_hits: AtomicU64,
    remote_fallbacks: AtomicU64,
    alloc_ops: AtomicU64,
    free_ops: AtomicU64,
    bytes_allocated: AtomicU64,
    bytes_freed: AtomicU64,
    active_bytes: AtomicU64,
    peak_active_bytes: AtomicU64,
    vmm_page_allocs: AtomicU64,
    topology_updates: AtomicU64,
    oom_events: AtomicU64,
}

impl NodeAtomicCounters {
    const fn new() -> Self {
        Self {
            local_alloc_hits: AtomicU64::new(0),
            remote_fallbacks: AtomicU64::new(0),
            alloc_ops: AtomicU64::new(0),
            free_ops: AtomicU64::new(0),
            bytes_allocated: AtomicU64::new(0),
            bytes_freed: AtomicU64::new(0),
            active_bytes: AtomicU64::new(0),
            peak_active_bytes: AtomicU64::new(0),
            vmm_page_allocs: AtomicU64::new(0),
            topology_updates: AtomicU64::new(0),
            oom_events: AtomicU64::new(0),
        }
    }
}

/// Lock-free atomic monitor matching AIMA-MON semantics (`compare_exchange_weak` CAS peaks)
/// with per-node NUMA locality, VMM, and topology-update telemetry.
pub struct AimaKernelMonitor {
    mode: AtomicU8,
    alloc_ops: AtomicU64,
    free_ops: AtomicU64,
    oom_events: AtomicU64,
    bytes_allocated: AtomicU64,
    bytes_freed: AtomicU64,
    active_bytes: AtomicU64,
    peak_active_bytes: AtomicU64,
    cow_faults: AtomicU64,
    tlb_shootdowns: AtomicU64,
    wx_violations: AtomicU64,
    canary_mismatches: AtomicU64,
    local_alloc_hits: AtomicU64,
    remote_fallbacks: AtomicU64,
    vmm_page_allocs: AtomicU64,
    topology_updates: AtomicU64,
    nodes: [NodeAtomicCounters; MON_MAX_NUMA_NODES],
}

impl AimaKernelMonitor {
    pub const fn new() -> Self {
        Self {
            mode: AtomicU8::new(MonitoringMode::Disabled as u8),
            alloc_ops: AtomicU64::new(0),
            free_ops: AtomicU64::new(0),
            oom_events: AtomicU64::new(0),
            bytes_allocated: AtomicU64::new(0),
            bytes_freed: AtomicU64::new(0),
            active_bytes: AtomicU64::new(0),
            peak_active_bytes: AtomicU64::new(0),
            cow_faults: AtomicU64::new(0),
            tlb_shootdowns: AtomicU64::new(0),
            wx_violations: AtomicU64::new(0),
            canary_mismatches: AtomicU64::new(0),
            local_alloc_hits: AtomicU64::new(0),
            remote_fallbacks: AtomicU64::new(0),
            vmm_page_allocs: AtomicU64::new(0),
            topology_updates: AtomicU64::new(0),
            nodes: [const { NodeAtomicCounters::new() }; MON_MAX_NUMA_NODES],
        }
    }

    #[inline]
    pub fn mode(&self) -> MonitoringMode {
        MonitoringMode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_mode(&self, mode: MonitoringMode) {
        self.mode.store(mode as u8, Ordering::Release);
    }

    #[inline]
    fn update_peak_cell(cell: &AtomicU64, current_active: u64) {
        let mut prev = cell.load(Ordering::Relaxed);
        while current_active > prev {
            match cell.compare_exchange_weak(
                prev,
                current_active,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => prev = actual,
            }
        }
    }

    #[inline]
    fn sub_active_cell(cell: &AtomicU64, bytes: u64) {
        let mut cur = cell.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_sub(bytes);
            match cell.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    pub fn record_alloc(&self, bytes: u64) {
        if self.mode() == MonitoringMode::Disabled {
            return;
        }
        self.alloc_ops.fetch_add(1, Ordering::Relaxed);
        self.bytes_allocated.fetch_add(bytes, Ordering::Relaxed);
        let new_active = self.active_bytes.fetch_add(bytes, Ordering::Relaxed) + bytes;
        Self::update_peak_cell(&self.peak_active_bytes, new_active);
    }

    #[inline]
    pub fn record_free(&self, bytes: u64) {
        if self.mode() == MonitoringMode::Disabled {
            return;
        }
        self.free_ops.fetch_add(1, Ordering::Relaxed);
        self.bytes_freed.fetch_add(bytes, Ordering::Relaxed);
        Self::sub_active_cell(&self.active_bytes, bytes);
    }

    #[inline]
    pub fn record_node_alloc(
        &self,
        preferred_node: usize,
        actual_node: usize,
        bytes: u64,
        is_vmm: bool,
    ) {
        if self.mode() == MonitoringMode::Disabled {
            return;
        }
        self.record_alloc(bytes);
        let is_remote = preferred_node != actual_node;
        if is_remote {
            self.remote_fallbacks.fetch_add(1, Ordering::Relaxed);
        } else {
            self.local_alloc_hits.fetch_add(1, Ordering::Relaxed);
        }
        if is_vmm {
            self.vmm_page_allocs.fetch_add(1, Ordering::Relaxed);
        }
        if preferred_node < MON_MAX_NUMA_NODES {
            if is_remote {
                self.nodes[preferred_node].remote_fallbacks.fetch_add(1, Ordering::Relaxed);
            } else {
                self.nodes[preferred_node].local_alloc_hits.fetch_add(1, Ordering::Relaxed);
            }
        }
        if actual_node < MON_MAX_NUMA_NODES {
            let n = &self.nodes[actual_node];
            n.alloc_ops.fetch_add(1, Ordering::Relaxed);
            n.bytes_allocated.fetch_add(bytes, Ordering::Relaxed);
            let new_act = n.active_bytes.fetch_add(bytes, Ordering::Relaxed) + bytes;
            Self::update_peak_cell(&n.peak_active_bytes, new_act);
            if is_vmm {
                n.vmm_page_allocs.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[inline]
    pub fn record_node_free(&self, owner_node: usize, bytes: u64) {
        if self.mode() == MonitoringMode::Disabled {
            return;
        }
        self.record_free(bytes);
        if owner_node < MON_MAX_NUMA_NODES {
            let n = &self.nodes[owner_node];
            n.free_ops.fetch_add(1, Ordering::Relaxed);
            n.bytes_freed.fetch_add(bytes, Ordering::Relaxed);
            Self::sub_active_cell(&n.active_bytes, bytes);
        }
    }

    #[inline]
    pub fn record_topology_update(&self, node_id: usize) {
        if self.mode() == MonitoringMode::Disabled {
            return;
        }
        self.topology_updates.fetch_add(1, Ordering::Relaxed);
        if node_id < MON_MAX_NUMA_NODES {
            self.nodes[node_id].topology_updates.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn record_node_oom(&self, node_id: usize) {
        if self.mode() == MonitoringMode::Disabled {
            return;
        }
        self.oom_events.fetch_add(1, Ordering::Relaxed);
        if node_id < MON_MAX_NUMA_NODES {
            self.nodes[node_id].oom_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn record_oom(&self) {
        if self.mode() != MonitoringMode::Disabled {
            self.oom_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn record_cow_fault(&self) {
        if self.mode() != MonitoringMode::Disabled {
            self.cow_faults.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn record_tlb_shootdown(&self, count: u64) {
        if self.mode() != MonitoringMode::Disabled {
            self.tlb_shootdowns.fetch_add(count, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn record_wx_violation(&self) {
        if self.mode() != MonitoringMode::Disabled {
            self.wx_violations.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn record_canary_mismatch(&self) {
        if self.mode() != MonitoringMode::Disabled {
            self.canary_mismatches.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn pressure(&self, total_capacity_bytes: u64) -> MemoryPressure {
        if total_capacity_bytes == 0 {
            return MemoryPressure::Exhausted;
        }
        let active = self.active_bytes.load(Ordering::Relaxed);
        let pct = active.saturating_mul(100) / total_capacity_bytes;
        if pct >= 95 {
            MemoryPressure::Exhausted
        } else if pct >= 85 {
            MemoryPressure::Critical
        } else if pct >= 70 {
            MemoryPressure::Elevated
        } else {
            MemoryPressure::Normal
        }
    }

    pub fn node_pressure(&self, node_id: usize, node_capacity_bytes: u64) -> MemoryPressure {
        if node_capacity_bytes == 0 || node_id >= MON_MAX_NUMA_NODES {
            return MemoryPressure::Exhausted;
        }
        let active = self.nodes[node_id].active_bytes.load(Ordering::Relaxed);
        let pct = active.saturating_mul(100) / node_capacity_bytes;
        if pct >= 95 {
            MemoryPressure::Exhausted
        } else if pct >= 85 {
            MemoryPressure::Critical
        } else if pct >= 70 {
            MemoryPressure::Elevated
        } else {
            MemoryPressure::Normal
        }
    }

    pub fn snapshot(&self) -> MonitorSnapshot {
        MonitorSnapshot {
            alloc_ops: self.alloc_ops.load(Ordering::Relaxed),
            free_ops: self.free_ops.load(Ordering::Relaxed),
            oom_events: self.oom_events.load(Ordering::Relaxed),
            bytes_allocated: self.bytes_allocated.load(Ordering::Relaxed),
            bytes_freed: self.bytes_freed.load(Ordering::Relaxed),
            active_bytes: self.active_bytes.load(Ordering::Relaxed),
            peak_active_bytes: self.peak_active_bytes.load(Ordering::Relaxed),
            cow_faults: self.cow_faults.load(Ordering::Relaxed),
            tlb_shootdowns: self.tlb_shootdowns.load(Ordering::Relaxed),
            wx_violations: self.wx_violations.load(Ordering::Relaxed),
            canary_mismatches: self.canary_mismatches.load(Ordering::Relaxed),
            local_alloc_hits: self.local_alloc_hits.load(Ordering::Relaxed),
            remote_fallbacks: self.remote_fallbacks.load(Ordering::Relaxed),
            vmm_page_allocs: self.vmm_page_allocs.load(Ordering::Relaxed),
            topology_updates: self.topology_updates.load(Ordering::Relaxed),
        }
    }

    pub fn node_snapshot(&self, node_id: usize) -> NodeMonitorSnapshot {
        if node_id >= MON_MAX_NUMA_NODES {
            return NodeMonitorSnapshot::default();
        }
        let n = &self.nodes[node_id];
        NodeMonitorSnapshot {
            node_id,
            local_alloc_hits: n.local_alloc_hits.load(Ordering::Relaxed),
            remote_fallbacks: n.remote_fallbacks.load(Ordering::Relaxed),
            alloc_ops: n.alloc_ops.load(Ordering::Relaxed),
            free_ops: n.free_ops.load(Ordering::Relaxed),
            bytes_allocated: n.bytes_allocated.load(Ordering::Relaxed),
            bytes_freed: n.bytes_freed.load(Ordering::Relaxed),
            active_bytes: n.active_bytes.load(Ordering::Relaxed),
            peak_active_bytes: n.peak_active_bytes.load(Ordering::Relaxed),
            vmm_page_allocs: n.vmm_page_allocs.load(Ordering::Relaxed),
            topology_updates: n.topology_updates.load(Ordering::Relaxed),
            oom_events: n.oom_events.load(Ordering::Relaxed),
        }
    }
}

/// Computes `min`, `avg`, `p50`, `p95`, `p99`, `max` in-place without heap allocation.
pub fn compute_percentiles(samples: &mut [u64]) -> LatencyPercentiles {
    let n = samples.len();
    if n == 0 {
        return LatencyPercentiles::default();
    }
    for i in 1..n {
        let key = samples[i];
        let mut j = i;
        while j > 0 && samples[j - 1] > key {
            samples[j] = samples[j - 1];
            j -= 1;
        }
        samples[j] = key;
    }
    let mut sum: u128 = 0;
    for &s in samples.iter() {
        sum += s as u128;
    }
    let idx = |pct: usize| -> usize { ((n - 1) * pct) / 100 };
    LatencyPercentiles {
        samples: n,
        min: samples[0],
        avg: (sum / (n as u128)) as u64,
        p50: samples[idx(50)],
        p95: samples[idx(95)],
        p99: samples[idx(99)],
        max: samples[n - 1],
    }
}
