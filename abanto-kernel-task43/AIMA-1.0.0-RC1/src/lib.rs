//! ABANTO Independent Memory Architecture (AIMA)
//! Standalone, Clean-Room Memory Management Engine & Coordinated Subsystem Stack.

#![forbid(unsafe_op_in_unsafe_fn)]

pub mod afpm;
pub mod anme;
pub mod aome;
pub mod common;
pub mod error;
pub mod ffi;
pub mod hal;
pub mod mon;
pub mod smm;
pub mod smp;
pub mod vmm;

use std::sync::Arc;

use afpm::{AfpmAllocFlags, AfpmExtent, MemoryZone};
use anme::{AnmeEngine, PlacementPolicy};
use aome::{AomeFragmentationReport, AomeObjectFlags, AomeObjectHandle, ShardedAomeEngine};
use common::{Asid, NumaNodeId, PAGE_SIZE};
use error::{AimaError, AimaResult};
use hal::AimaHal;
use mon::{AimaMonitor, MemoryPressure, MonitorSnapshot, MonitoringMode};
use smm::{SafetyDiagnosticLog, SafetyDiagnosticRecord, SafetyViolationKind, SmmCanaryEngine};
use smp::IrqTicketLock;
use vmm::{VmmAddressSpace, X86_64PageTable, X86_64PagingMode};

/// Unified AIMA Coordinator integrating AFPM, AOME, ANME, VMM, SMM, SMP, HAL, and MON.
pub struct AimaEngine<H: AimaHal> {
    hal: Arc<H>,
    anme: IrqTicketLock<AnmeEngine>,
    aome: ShardedAomeEngine,
    smm: SmmCanaryEngine,
    safety_log: IrqTicketLock<SafetyDiagnosticLog>,
    monitor: AimaMonitor,
    total_managed_bytes: u64,
}

impl<H: AimaHal> AimaEngine<H> {
    /// Initializes all standalone subsystems from HAL hardware discovery.
    pub fn new(
        hal: Arc<H>,
        monitoring_mode: MonitoringMode,
        quarantine_capacity: usize,
        boot_salt: u64,
    ) -> AimaResult<Self> {
        let anme = AnmeEngine::from_hal(hal.as_ref())?;
        let cpus = hal.discover_topology().cpu_count;
        let aome = ShardedAomeEngine::new(cpus, quarantine_capacity, boot_salt);
        let mut total_bytes = 0u64;
        for n in 0..anme.node_count() {
            total_bytes +=
                (anme.arena(NumaNodeId(n as u32))?.total_frames() as u64) * (PAGE_SIZE as u64);
        }

        Ok(Self {
            hal,
            anme: IrqTicketLock::new(anme),
            aome,
            smm: SmmCanaryEngine::new(boot_salt),
            safety_log: IrqTicketLock::new(SafetyDiagnosticLog::new(256)),
            monitor: AimaMonitor::new(monitoring_mode, 4096),
            total_managed_bytes: total_bytes,
        })
    }

    #[inline]
    pub fn hal(&self) -> &Arc<H> {
        &self.hal
    }

    #[inline]
    pub fn anme(&self) -> &IrqTicketLock<AnmeEngine> {
        &self.anme
    }

    #[inline]
    pub fn aome(&self) -> &ShardedAomeEngine {
        &self.aome
    }

    #[inline]
    pub fn smm(&self) -> &SmmCanaryEngine {
        &self.smm
    }

    #[inline]
    pub fn monitor(&self) -> &AimaMonitor {
        &self.monitor
    }

    #[inline]
    pub fn safety_log(&self) -> &IrqTicketLock<SafetyDiagnosticLog> {
        &self.safety_log
    }

    pub fn alloc_frames(
        &self,
        frame_count: usize,
        align_frames: usize,
        zone: Option<MemoryZone>,
        flags: AfpmAllocFlags,
        policy: PlacementPolicy,
    ) -> AimaResult<AfpmExtent> {
        let detailed = self.monitor.mode() == MonitoringMode::Detailed;
        let t0 = if detailed { self.hal.clock_ns() } else { 0 };
        let cpu = self.hal.current_cpu();

        let res = self.anme.lock().allocate_extent(
            self.hal.as_ref(),
            cpu,
            frame_count,
            align_frames,
            zone,
            flags,
            policy,
        );

        match res {
            Ok(ext) => {
                let dur = if detailed {
                    self.hal.clock_ns().saturating_sub(t0)
                } else {
                    0
                };
                self.monitor.record_alloc(ext.size_bytes() as u64, dur);
                Ok(ext)
            }
            Err(e) => {
                if e == AimaError::OutOfMemory {
                    self.monitor.record_oom();
                }
                Err(e)
            }
        }
    }

    pub fn free_frames(&self, extent: AfpmExtent) -> AimaResult<usize> {
        let detailed = self.monitor.mode() == MonitoringMode::Detailed;
        let t0 = if detailed { self.hal.clock_ns() } else { 0 };
        let res = self.anme.lock().deallocate_extent(extent);
        match res {
            Ok(freed) => {
                if freed > 0 {
                    let dur = if detailed {
                        self.hal.clock_ns().saturating_sub(t0)
                    } else {
                        0
                    };
                    self.monitor.record_free((freed * PAGE_SIZE) as u64, dur);
                }
                Ok(freed)
            }
            Err(e) => {
                self.record_fault_diagnostic(e, "afpm", extent.base_pfn.0);
                Err(e)
            }
        }
    }

    /// Allocates an object via per-CPU sharded AOME caches, falling back to `ANME` only on
    /// slab refill or large AFPM objects (eliminating global `anme` lock serialization on fast path).
    pub fn alloc_object(
        &self,
        bytes: usize,
        align: usize,
        flags: AomeObjectFlags,
    ) -> AimaResult<AomeObjectHandle> {
        let detailed = self.monitor.mode() == MonitoringMode::Detailed;
        let t0 = if detailed { self.hal.clock_ns() } else { 0 };
        let cpu = self.hal.current_cpu();

        let res = self
            .aome
            .alloc(&self.anme, self.hal.as_ref(), cpu, bytes, align, flags);

        match res {
            Ok(h) => {
                let dur = if detailed {
                    self.hal.clock_ns().saturating_sub(t0)
                } else {
                    0
                };
                self.monitor.record_alloc(h.allocated_bytes as u64, dur);
                Ok(h)
            }
            Err(e) => {
                if e == AimaError::OutOfMemory {
                    self.monitor.record_oom();
                }
                Err(e)
            }
        }
    }

    pub fn free_object(&self, handle: &AomeObjectHandle) -> AimaResult<()> {
        let detailed = self.monitor.mode() == MonitoringMode::Detailed;
        let t0 = if detailed { self.hal.clock_ns() } else { 0 };
        let cpu = self.hal.current_cpu();

        let res = self.aome.free(&self.anme, self.hal.as_ref(), cpu, handle);

        match res {
            Ok(()) => {
                let dur = if detailed {
                    self.hal.clock_ns().saturating_sub(t0)
                } else {
                    0
                };
                self.monitor.record_free(handle.allocated_bytes as u64, dur);
                Ok(())
            }
            Err(e) => {
                self.record_fault_diagnostic(e, "aome", handle.backing_phys.0);
                Err(e)
            }
        }
    }

    pub fn write_object(
        &self,
        handle: &AomeObjectHandle,
        offset: usize,
        data: &[u8],
    ) -> AimaResult<()> {
        let res = self
            .aome
            .write_payload(self.hal.as_ref(), handle, offset, data);
        if let Err(e) = res {
            self.record_fault_diagnostic(e, "aome", handle.backing_phys.0);
        }
        res
    }

    pub fn read_object(
        &self,
        handle: &AomeObjectHandle,
        offset: usize,
        dst: &mut [u8],
    ) -> AimaResult<()> {
        let res = self
            .aome
            .read_payload(self.hal.as_ref(), handle, offset, dst);
        if let Err(e) = res {
            self.record_fault_diagnostic(e, "aome", handle.backing_phys.0);
        }
        res
    }

    pub fn create_vmm_space(
        &self,
        asid: Asid,
        mode: X86_64PagingMode,
        enforce_wx: bool,
    ) -> AimaResult<VmmAddressSpace<X86_64PageTable>> {
        let mut anme = self.anme.lock();
        let arena = anme.arena_mut(NumaNodeId(0))?;
        let pt = X86_64PageTable::new(mode, self.hal.as_ref(), arena)?;
        Ok(VmmAddressSpace::new(asid, pt, enforce_wx))
    }

    pub fn audit_all(&self) -> AimaResult<usize> {
        let checked = {
            let mut anme = self.anme.lock();
            let mut count = 0usize;
            for n in 0..anme.node_count() {
                match anme.arena_mut(NumaNodeId(n as u32))?.audit() {
                    Ok(c) => count += c,
                    Err(e) => {
                        self.record_fault_diagnostic(e, "afpm_audit", n as u64);
                        return Err(e);
                    }
                }
            }
            count
        };
        if let Err(e) = self.aome.audit_canaries(self.hal.as_ref()) {
            self.record_fault_diagnostic(e, "aome_canary", 0);
            return Err(e);
        }
        Ok(checked)
    }

    pub fn fragmentation_report(&self) -> AomeFragmentationReport {
        self.aome.fragmentation_report()
    }

    /// Reclaims empty slabs back to each slab's true owning NUMA node arena in `ANME`.
    pub fn reclaim_empty_slabs(&self) -> AimaResult<usize> {
        self.aome.reclaim_empty_slabs(&self.anme)
    }

    pub fn monitor_snapshot(&self) -> MonitorSnapshot {
        self.monitor.snapshot()
    }

    pub fn memory_pressure(&self) -> MemoryPressure {
        self.monitor.pressure(self.total_managed_bytes)
    }

    pub fn safety_log_snapshot(&self) -> Vec<SafetyDiagnosticRecord> {
        self.safety_log.lock().snapshot()
    }

    fn record_fault_diagnostic(&self, err: AimaError, subsystem: &'static str, addr: u64) {
        let kind = match err {
            AimaError::DoubleFree => SafetyViolationKind::DoubleFree,
            AimaError::UseAfterFree => SafetyViolationKind::UseAfterFree,
            AimaError::CanaryMismatch => SafetyViolationKind::CanaryMismatch,
            AimaError::RefcountOverflow => SafetyViolationKind::RefcountOverflow,
            AimaError::RefcountUnderflow => SafetyViolationKind::RefcountUnderflow,
            AimaError::CorruptionDetected => SafetyViolationKind::MetadataCorruption,
            AimaError::Quarantined => SafetyViolationKind::QuarantineViolation,
            AimaError::GuardViolation => SafetyViolationKind::GuardViolation,
            AimaError::WxViolation => SafetyViolationKind::WxViolation,
            _ => SafetyViolationKind::BoundsViolation,
        };
        let ts = self.hal.clock_ns();
        self.safety_log.lock().record(kind, subsystem, addr, ts);
    }
}
