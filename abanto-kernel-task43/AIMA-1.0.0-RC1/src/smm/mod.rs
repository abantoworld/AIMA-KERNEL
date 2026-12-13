//! AIMA-SMM — Safety, Validation & Integrity Subsystem
//! Provides salted boundary canary engine, checked refcount guards,
//! bounded safety diagnostic ring log, and honest threat-model boundary docs.

use std::collections::VecDeque;

use crate::common::splitmix64;
use crate::error::{AimaError, AimaResult};

/// Classifies detected memory-safety or metadata anomalies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyViolationKind {
    CanaryMismatch,
    DoubleFree,
    UseAfterFree,
    RefcountOverflow,
    RefcountUnderflow,
    MetadataCorruption,
    BoundsViolation,
    QuarantineViolation,
    GuardViolation,
    WxViolation,
}

/// Bounded safety diagnostic event emitted by SMM or engine hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafetyDiagnosticRecord {
    pub sequence: u64,
    pub kind: SafetyViolationKind,
    pub subsystem: &'static str,
    pub address_or_pfn: u64,
    pub timestamp_ns: u64,
}

/// Fixed-capacity diagnostic ring buffer preventing heap exhaustion during fault cascades.
#[derive(Debug)]
pub struct SafetyDiagnosticLog {
    capacity: usize,
    records: VecDeque<SafetyDiagnosticRecord>,
    total_events: u64,
}

impl SafetyDiagnosticLog {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            records: VecDeque::with_capacity(cap),
            total_events: 0,
        }
    }

    pub fn record(
        &mut self,
        kind: SafetyViolationKind,
        subsystem: &'static str,
        address_or_pfn: u64,
        timestamp_ns: u64,
    ) {
        self.total_events += 1;
        if self.records.len() >= self.capacity {
            let _ = self.records.pop_front();
        }
        self.records.push_back(SafetyDiagnosticRecord {
            sequence: self.total_events,
            kind,
            subsystem,
            address_or_pfn,
            timestamp_ns,
        });
    }

    pub fn total_events(&self) -> u64 {
        self.total_events
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn snapshot(&self) -> Vec<SafetyDiagnosticRecord> {
        self.records.iter().copied().collect()
    }
}

/// Salted 64-bit canary & refcount safety engine.
#[derive(Debug, Clone)]
pub struct SmmCanaryEngine {
    boot_salt: u64,
}

impl SmmCanaryEngine {
    /// Explicit engineering scope disclosure:
    /// A 64-bit software canary yields 2^-64 accidental collision odds against non-adversarial
    /// linear overwrites. It does NOT replace hardware MTE/CHERI, cannot stop arbitrary-write
    /// gadgets if boot_salt is leaked, and detects overwrites asynchronously at audit/free time
    /// unless paired with VMM guard pages.
    pub const SECURITY_BOUNDARY_SUMMARY: &'static str =
        "64-bit salted canary (1/2^64 non-adversarial collision); async detection at free/audit; bounded quarantine.";

    pub const fn new(boot_salt: u64) -> Self {
        Self { boot_salt }
    }

    #[inline]
    pub const fn compute_canary(&self, addr: u64, class_tag: u64, epoch: u64) -> u64 {
        let mixed = addr ^ (class_tag.wrapping_shl(40)) ^ epoch.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        splitmix64(self.boot_salt ^ mixed)
    }

    #[inline]
    pub fn verify_canary(
        &self,
        observed: u64,
        addr: u64,
        class_tag: u64,
        epoch: u64,
    ) -> AimaResult<()> {
        let expected = self.compute_canary(addr, class_tag, epoch);
        if observed == expected {
            Ok(())
        } else {
            Err(AimaError::CanaryMismatch)
        }
    }

    #[inline]
    pub const fn checked_inc_ref(current: u64, max_allowed: u64) -> AimaResult<u64> {
        match current.checked_add(1) {
            Some(v) if v <= max_allowed => Ok(v),
            _ => Err(AimaError::RefcountOverflow),
        }
    }

    #[inline]
    pub const fn checked_dec_ref(current: u64) -> AimaResult<u64> {
        if current == 0 {
            Err(AimaError::RefcountUnderflow)
        } else {
            Ok(current - 1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_smm_canary_refcount_and_bounded_log() {
        let smm = SmmCanaryEngine::new(0x1234_5678_9ABC_DEF0);
        let c = smm.compute_canary(0x4000, 3, 77);
        assert!(smm.verify_canary(c, 0x4000, 3, 77).is_ok());
        assert_eq!(smm.verify_canary(c ^ 1, 0x4000, 3, 77), Err(AimaError::CanaryMismatch));

        assert_eq!(SmmCanaryEngine::checked_inc_ref(10, 10), Err(AimaError::RefcountOverflow));
        assert_eq!(SmmCanaryEngine::checked_dec_ref(0), Err(AimaError::RefcountUnderflow));

        let mut log = SafetyDiagnosticLog::new(2);
        log.record(SafetyViolationKind::DoubleFree, "aome", 0x100, 1);
        log.record(SafetyViolationKind::CanaryMismatch, "smm", 0x200, 2);
        log.record(SafetyViolationKind::GuardViolation, "vmm", 0x300, 3);
        assert_eq!(log.len(), 2);
        assert_eq!(log.total_events(), 3);
        assert_eq!(log.snapshot()[0].address_or_pfn, 0x200);
    }
}
