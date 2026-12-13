use crate::common::splitmix64;
use crate::error::{AimaError, AimaResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SafetyViolationKind {
    CanaryMismatch = 0,
    DoubleFree = 1,
    UseAfterFree = 2,
    RefcountOverflow = 3,
    RefcountUnderflow = 4,
    MetadataCorruption = 5,
    BoundsViolation = 6,
    QuarantineViolation = 7,
    GuardViolation = 8,
    WxViolation = 9,
    TopologyUpdateRejected = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SubsystemTag {
    Afpm = 0,
    Aome = 1,
    Anme = 2,
    Vmm = 3,
    Smm = 4,
    Mon = 5,
    Hal = 6,
    Smp = 7,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafetyDiagnosticRecord {
    pub sequence: u64,
    pub kind: SafetyViolationKind,
    pub subsystem: SubsystemTag,
    pub address_or_pfn: u64,
    pub tick: u64,
}

impl SafetyDiagnosticRecord {
    pub const ZEROED: Self = Self {
        sequence: 0,
        kind: SafetyViolationKind::CanaryMismatch,
        subsystem: SubsystemTag::Afpm,
        address_or_pfn: 0,
        tick: 0,
    };
}

/// Fixed-capacity static circular diagnostic ring log matching AIMA-SMM.
/// Zero-initialized so static instances stay in `.bss`.
pub struct SafetyDiagnosticRing<const CAP: usize> {
    records: [SafetyDiagnosticRecord; CAP],
    head: usize,
    len: usize,
    total_events: u64,
}

impl<const CAP: usize> SafetyDiagnosticRing<CAP> {
    pub const fn new() -> Self {
        Self {
            records: [SafetyDiagnosticRecord::ZEROED; CAP],
            head: 0,
            len: 0,
            total_events: 0,
        }
    }

    pub fn record(
        &mut self,
        kind: SafetyViolationKind,
        subsystem: SubsystemTag,
        address_or_pfn: u64,
        tick: u64,
    ) {
        self.total_events = self.total_events.wrapping_add(1);
        if CAP == 0 {
            return;
        }
        let write_idx = (self.head + self.len) % CAP;
        self.records[write_idx] = SafetyDiagnosticRecord {
            sequence: self.total_events,
            kind,
            subsystem,
            address_or_pfn,
            tick,
        };
        if self.len == CAP {
            self.head = (self.head + 1) % CAP;
        } else {
            self.len += 1;
        }
    }

    #[inline]
    pub fn total_events(&self) -> u64 {
        self.total_events
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn copy_recent(&self, out: &mut [SafetyDiagnosticRecord]) -> usize {
        let n = self.len.min(out.len());
        for i in 0..n {
            out[i] = self.records[(self.head + i) % CAP];
        }
        n
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SmmCanaryEngine {
    boot_salt: u64,
}

impl SmmCanaryEngine {
    pub const SECURITY_BOUNDARY_SUMMARY: &'static str =
        "64-bit salted canary (1/2^64 non-adversarial collision); async detection at free/audit; bounded quarantine.";

    pub const fn new(boot_salt: u64) -> Self {
        Self { boot_salt }
    }

    #[inline]
    pub const fn compute_canary(&self, addr: u64, class_tag: u64, epoch: u64) -> u64 {
        let mixed =
            addr ^ (class_tag.wrapping_shl(40)) ^ epoch.wrapping_mul(0x9E37_79B9_7F4A_7C15);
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
