//! AIMA Common Error & Result Definitions

use core::fmt;

/// Canonical error enumeration across all independent AIMA subsystems.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum AimaError {
    OutOfMemory = 1,
    InvalidAlignment = 2,
    InvalidSize = 3,
    InvalidRange = 4,
    InvalidAddress = 5,
    DoubleFree = 6,
    UseAfterFree = 7,
    CorruptionDetected = 8,
    CanaryMismatch = 9,
    RefcountOverflow = 10,
    RefcountUnderflow = 11,
    Quarantined = 12,
    UnsupportedNode = 13,
    UnsupportedZone = 14,
    UnsupportedPlatformFeature = 15,
    AlreadyMapped = 16,
    NotMapped = 17,
    PermissionDenied = 18,
    GuardViolation = 19,
    WxViolation = 20,
    InvalidPageTable = 21,
    RegionOverlap = 22,
    CapacityExceeded = 23,
    Uninitialized = 24,
}

impl fmt::Display for AimaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::OutOfMemory => "out of memory",
            Self::InvalidAlignment => "invalid alignment",
            Self::InvalidSize => "invalid size",
            Self::InvalidRange => "invalid address or frame range",
            Self::InvalidAddress => "invalid physical or virtual address",
            Self::DoubleFree => "double free detected",
            Self::UseAfterFree => "use-after-free detected",
            Self::CorruptionDetected => "metadata corruption detected",
            Self::CanaryMismatch => "boundary canary mismatch",
            Self::RefcountOverflow => "reference count overflow",
            Self::RefcountUnderflow => "reference count underflow",
            Self::Quarantined => "target memory is quarantined",
            Self::UnsupportedNode => "unsupported or offline NUMA node",
            Self::UnsupportedZone => "unsupported memory zone or tier",
            Self::UnsupportedPlatformFeature => "unsupported hardware platform capability",
            Self::AlreadyMapped => "virtual page already mapped",
            Self::NotMapped => "virtual page not mapped",
            Self::PermissionDenied => "page permission denied",
            Self::GuardViolation => "guard page access violation",
            Self::WxViolation => "write-xor-execute policy violation",
            Self::InvalidPageTable => "invalid architecture page table state",
            Self::RegionOverlap => "virtual memory region overlap",
            Self::CapacityExceeded => "subsystem capacity exceeded",
            Self::Uninitialized => "subsystem not initialized",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for AimaError {}

/// Standard Result alias returned by all AIMA subsystems.
pub type AimaResult<T> = Result<T, AimaError>;
