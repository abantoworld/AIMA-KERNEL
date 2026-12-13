//! AFPM Packed 8-Byte Physical Frame Descriptor (`AfpmFrameEntry`)

use crate::common::splitmix64;

/// Physical frame lifecycle state (3 bits: 0..=7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameState {
    Unusable = 0,
    FreeHead = 1,
    FreeBody = 2,
    AllocatedHead = 3,
    AllocatedBody = 4,
    Quarantined = 5,
    Reserved = 6,
    Corrupted = 7,
}

impl FrameState {
    #[inline]
    pub const fn from_bits(bits: u64) -> Self {
        match bits & 0x7 {
            0 => Self::Unusable,
            1 => Self::FreeHead,
            2 => Self::FreeBody,
            3 => Self::AllocatedHead,
            4 => Self::AllocatedBody,
            5 => Self::Quarantined,
            6 => Self::Reserved,
            _ => Self::Corrupted,
        }
    }
}

/// Physical memory tier/zone classification (3 bits: 0..=7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MemoryZone {
    Standard = 0,
    LowDma = 1,
    HighMem = 2,
    Persistent = 3,
    CxlPool = 4,
    DeviceReserved = 5,
}

impl MemoryZone {
    #[inline]
    pub const fn from_bits(bits: u64) -> Self {
        match bits & 0x7 {
            0 => Self::Standard,
            1 => Self::LowDma,
            2 => Self::HighMem,
            3 => Self::Persistent,
            4 => Self::CxlPool,
            _ => Self::DeviceReserved,
        }
    }
}

/// Bitmask of flags stored inside bits `48..52` of `AfpmFrameEntry`.
pub const FRAME_FLAG_ZEROED: u8 = 1 << 0;
pub const FRAME_FLAG_PINNED: u8 = 1 << 1;
pub const FRAME_FLAG_COALESCED: u8 = 1 << 2;
pub const FRAME_FLAG_COW_SHARED: u8 = 1 << 3;

/// Maximum span stored inline in the 20-bit `span_or_offset` field.
/// Value `0xF_FFFF` acts as sentinel for extents exceeding 1,048,574 frames (>4 GiB).
pub const MAX_INLINE_SPAN: u32 = 0xF_FFFE;
pub const OVERFLOW_SPAN_SENTINEL: u32 = 0xF_FFFF;

/// Maximum reference count stored inline in the 16-bit field before side-table spillover.
pub const MAX_INLINE_REFCOUNT: u16 = 0xFFFE;
pub const OVERFLOW_REFCOUNT_SENTINEL: u16 = 0xFFFF;

/// Packed 8-byte (64-bit) metadata descriptor for a single 4 KiB physical frame.
///
/// Layout:
/// - `[0..3)`   state (`FrameState`)
/// - `[3..6)`   zone (`MemoryZone`)
/// - `[6..12)`  NUMA node ID (`0..63`)
/// - `[12..32)` extent span or body offset (`0..=0xFFFFF`)
/// - `[32..48)` inline refcount (`0..=0xFFFF`)
/// - `[48..52)` frame flags
/// - `[52..64)` 12-bit integrity tag derived over `(pfn, payload[0..52))`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct AfpmFrameEntry(pub u64);

const _: () = assert!(core::mem::size_of::<AfpmFrameEntry>() == 8);

impl AfpmFrameEntry {
    const PAYLOAD_MASK: u64 = (1u64 << 52) - 1;

    #[inline]
    pub const fn compute_tag(pfn: u64, payload_52: u64) -> u16 {
        let h = splitmix64(payload_52 ^ pfn.wrapping_mul(0x517C_C1B7_2722_0A95));
        ((h ^ (h >> 24)) & 0x0FFF) as u16
    }

    #[inline]
    pub const fn encode(
        pfn: u64,
        state: FrameState,
        zone: MemoryZone,
        node_id: u8,
        span_or_offset: u32,
        inline_refcount: u16,
        flags: u8,
    ) -> Self {
        let payload = (state as u64 & 0x7)
            | (((zone as u64) & 0x7) << 3)
            | (((node_id as u64) & 0x3F) << 6)
            | (((span_or_offset as u64) & 0xF_FFFF) << 12)
            | ((inline_refcount as u64) << 32)
            | (((flags as u64) & 0xF) << 48);
        let tag = Self::compute_tag(pfn, payload) as u64;
        Self(payload | (tag << 52))
    }

    #[inline]
    pub const fn state(self) -> FrameState {
        FrameState::from_bits(self.0)
    }

    #[inline]
    pub const fn zone(self) -> MemoryZone {
        MemoryZone::from_bits(self.0 >> 3)
    }

    #[inline]
    pub const fn node_id(self) -> u8 {
        ((self.0 >> 6) & 0x3F) as u8
    }

    #[inline]
    pub const fn span_or_offset(self) -> u32 {
        ((self.0 >> 12) & 0xF_FFFF) as u32
    }

    #[inline]
    pub const fn inline_refcount(self) -> u16 {
        ((self.0 >> 32) & 0xFFFF) as u16
    }

    #[inline]
    pub const fn flags(self) -> u8 {
        ((self.0 >> 48) & 0xF) as u8
    }

    #[inline]
    pub const fn integrity_tag(self) -> u16 {
        ((self.0 >> 52) & 0x0FFF) as u16
    }

    #[inline]
    pub const fn verify_tag(self, pfn: u64) -> bool {
        let payload = self.0 & Self::PAYLOAD_MASK;
        self.integrity_tag() == Self::compute_tag(pfn, payload)
    }

    #[inline]
    pub const fn raw_bits(self) -> u64 {
        self.0
    }

    /// Re-encodes with a mutated raw word ONLY for fault-injection corruption testing.
    #[inline]
    pub const fn corrupt_bits_for_test(self, mask: u64) -> Self {
        Self(self.0 ^ mask)
    }
}
