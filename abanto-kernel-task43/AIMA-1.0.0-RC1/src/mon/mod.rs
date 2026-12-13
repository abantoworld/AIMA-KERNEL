//! AIMA-MON — Telemetry, Latency Percentiles, & Memory Pressure Monitor
//! Features explicit CAS peak tracking (`compare_exchange_weak`) and three modes:
//! `Disabled`, `LowOverhead`, and `Detailed`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use crate::smp::IrqTicketLock;

/// Monitoring verbosity & overhead profile.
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

/// System-wide memory pressure level derived from live consumption ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MemoryPressure {
    Normal = 0,
    Elevated = 1,
    Critical = 2,
    Exhausted = 3,
}

/// Quantitative latency summary (host nanoseconds or hardware cycles depending on HAL clock).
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

/// Snapshot of atomic counters reported by `AimaMonitor`.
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
}

/// Subsystem telemetry monitor supporting zero-write disabled mode & detailed latency histograms.
pub struct AimaMonitor {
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
    sample_cap: usize,
    samples: IrqTicketLock<VecDeque<u64>>,
}

impl AimaMonitor {
    pub fn new(mode: MonitoringMode, sample_capacity: usize) -> Self {
        let cap = sample_capacity.max(16);
        Self {
            mode: AtomicU8::new(mode as u8),
            alloc_ops: AtomicU64::new(0),
            free_ops: AtomicU64::new(0),
            oom_events: AtomicU64::new(0),
            bytes_allocated: AtomicU64::new(0),
            bytes_freed: AtomicU64::new(0),
            active_bytes: AtomicU64::new(0),
            peak_active_bytes: AtomicU64::new(0),
            cow_faults: AtomicU64::new(0),
            tlb_shootdowns: AtomicU64::new(0),
            sample_cap: cap,
            samples: IrqTicketLock::new(VecDeque::with_capacity(cap)),
        }
    }

    #[inline]
    pub fn mode(&self) -> MonitoringMode {
        MonitoringMode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    pub fn set_mode(&self, mode: MonitoringMode) {
        self.mode.store(mode as u8, Ordering::Release);
    }

    #[inline]
    fn update_peak(&self, current_active: u64) {
        let mut prev = self.peak_active_bytes.load(Ordering::Relaxed);
        while current_active > prev {
            match self.peak_active_bytes.compare_exchange_weak(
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
    fn push_sample(&self, duration: u64) {
        let mut guard = self.samples.lock();
        if guard.len() >= self.sample_cap {
            let _ = guard.pop_front();
        }
        guard.push_back(duration);
    }

    #[inline]
    pub fn record_alloc(&self, bytes: u64, duration_ns: u64) {
        let m = self.mode();
        if m == MonitoringMode::Disabled {
            return;
        }
        self.alloc_ops.fetch_add(1, Ordering::Relaxed);
        self.bytes_allocated.fetch_add(bytes, Ordering::Relaxed);
        let new_active = self.active_bytes.fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.update_peak(new_active);
        if m == MonitoringMode::Detailed {
            self.push_sample(duration_ns);
        }
    }

    #[inline]
    pub fn record_free(&self, bytes: u64, duration_ns: u64) {
        let m = self.mode();
        if m == MonitoringMode::Disabled {
            return;
        }
        self.free_ops.fetch_add(1, Ordering::Relaxed);
        self.bytes_freed.fetch_add(bytes, Ordering::Relaxed);
        // Saturating atomic subtraction via CAS loop.
        let mut cur = self.active_bytes.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_sub(bytes);
            match self.active_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        if m == MonitoringMode::Detailed {
            self.push_sample(duration_ns);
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

    pub fn latency_percentiles(&self) -> LatencyPercentiles {
        let mut data: Vec<u64> = self.samples.lock().iter().copied().collect();
        compute_percentiles(&mut data)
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
        }
    }
}

/// Computes `min`, `avg`, `p50`, `p95`, `p99`, `max` from a mutable slice of durations.
pub fn compute_percentiles(samples: &mut [u64]) -> LatencyPercentiles {
    if samples.is_empty() {
        return LatencyPercentiles::default();
    }
    samples.sort_unstable();
    let n = samples.len();
    let sum: u128 = samples.iter().map(|&x| x as u128).sum();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mon_modes_cas_peak_pressure_and_percentiles() {
        let mon = AimaMonitor::new(MonitoringMode::Disabled, 64);
        mon.record_alloc(4096, 50);
        assert_eq!(mon.snapshot().alloc_ops, 0);

        mon.set_mode(MonitoringMode::Detailed);
        for d in 1..=100u64 {
            mon.record_alloc(100, d);
        }
        assert_eq!(mon.snapshot().peak_active_bytes, 10_000);
        assert_eq!(mon.pressure(11_500), MemoryPressure::Critical);
        mon.record_free(5_000, 10);
        assert_eq!(mon.snapshot().active_bytes, 5_000);
        assert_eq!(mon.snapshot().peak_active_bytes, 10_000);

        let pct = mon.latency_percentiles();
        assert_eq!(pct.samples, 64);
        assert!(pct.p99 >= pct.p95 && pct.p95 >= pct.p50);
    }
}
