//! AIMA Common Types, Address Newtypes, and Portable Bitwise Fallbacks

/// Canonical physical/virtual base page size (4 KiB).
pub const PAGE_SIZE: usize = 4096;
/// Shift bits corresponding to `PAGE_SIZE`.
pub const PAGE_SHIFT: u32 = 12;
/// Offset mask within a 4 KiB page.
pub const PAGE_MASK: u64 = (PAGE_SIZE as u64) - 1;

/// Physical Frame Number (4 KiB granularity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Pfn(pub u64);

impl Pfn {
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn to_phys(self) -> PhysAddr {
        PhysAddr(self.0 << PAGE_SHIFT)
    }
}

/// Physical byte address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct PhysAddr(pub u64);

impl PhysAddr {
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn from_pfn(pfn: Pfn) -> Self {
        Self(pfn.0 << PAGE_SHIFT)
    }

    #[inline]
    pub const fn to_pfn(self) -> Pfn {
        Pfn(self.0 >> PAGE_SHIFT)
    }

    #[inline]
    pub const fn page_offset(self) -> usize {
        (self.0 & PAGE_MASK) as usize
    }

    #[inline]
    pub const fn is_aligned(self, align: u64) -> bool {
        align.is_power_of_two() && (self.0 & (align - 1)) == 0
    }
}

/// Virtual byte address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct VirtAddr(pub u64);

impl VirtAddr {
    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn page_offset(self) -> usize {
        (self.0 & PAGE_MASK) as usize
    }

    #[inline]
    pub const fn is_aligned(self, align: u64) -> bool {
        align.is_power_of_two() && (self.0 & (align - 1)) == 0
    }

    #[inline]
    pub const fn align_down(self, align: u64) -> Self {
        Self(self.0 & !(align - 1))
    }

    #[inline]
    pub const fn align_up(self, align: u64) -> Self {
        Self((self.0 + (align - 1)) & !(align - 1))
    }
}

/// Logical NUMA node identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct NumaNodeId(pub u32);

/// Logical CPU identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct CpuId(pub u32);

/// Address Space Identifier / PCID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Asid(pub u32);

// -----------------------------------------------------------------------------
// Portable Hardware-Independent Bitwise Operations (Clean-Room De Bruijn + SWAR)
// -----------------------------------------------------------------------------

const DE_BRUIJN_SEQ64: u64 = 0x03F7_9D71_B4CB_0A89;

const fn make_debruijn_table64() -> [u32; 64] {
    let mut table = [0u32; 64];
    let mut bit = 0u32;
    while bit < 64 {
        let lsb = 1u64 << bit;
        let idx = ((lsb.wrapping_mul(DE_BRUIJN_SEQ64)) >> 58) as usize;
        table[idx] = bit;
        bit += 1;
    }
    table
}

const DE_BRUIJN_TABLE64: [u32; 64] = make_debruijn_table64();

/// Portable count trailing zeros (`ctz64`), returning 64 for input 0.
#[inline]
pub const fn portable_ctz64(x: u64) -> u32 {
    if x == 0 {
        return 64;
    }
    let lsb = x & x.wrapping_neg();
    let idx = ((lsb.wrapping_mul(DE_BRUIJN_SEQ64)) >> 58) as usize;
    DE_BRUIJN_TABLE64[idx]
}

/// Portable count trailing ones (`cto64`).
#[inline]
pub const fn portable_cto64(x: u64) -> u32 {
    portable_ctz64(!x)
}

/// Portable count leading zeros (`clz64`), returning 64 for input 0.
#[inline]
pub const fn portable_clz64(mut x: u64) -> u32 {
    if x == 0 {
        return 64;
    }
    // Smear highest set bit rightwards, then convert to population/trailing complement.
    x |= x >> 1;
    x |= x >> 2;
    x |= x >> 4;
    x |= x >> 8;
    x |= x >> 16;
    x |= x >> 32;
    64 - portable_popcnt64(x)
}

/// Portable count leading ones (`clo64`).
#[inline]
pub const fn portable_clo64(x: u64) -> u32 {
    portable_clz64(!x)
}

/// Portable 64-bit SWAR population count (`popcnt64`).
#[inline]
pub const fn portable_popcnt64(mut x: u64) -> u32 {
    x = x - ((x >> 1) & 0x5555_5555_5555_5555);
    x = (x & 0x3333_3333_3333_3333) + ((x >> 2) & 0x3333_3333_3333_3333);
    x = (x + (x >> 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    ((x.wrapping_mul(0x0101_0101_0101_0101)) >> 56) as u32
}

#[inline]
pub const fn is_power_of_two_u64(v: u64) -> bool {
    v != 0 && (v & (v - 1)) == 0
}

#[inline]
pub const fn align_up_u64(val: u64, align: u64) -> Option<u64> {
    if !is_power_of_two_u64(align) {
        return None;
    }
    let mask = align - 1;
    match val.checked_add(mask) {
        Some(v) => Some(v & !mask),
        None => None,
    }
}

#[inline]
pub const fn align_down_u64(val: u64, align: u64) -> Option<u64> {
    if !is_power_of_two_u64(align) {
        return None;
    }
    Some(val & !(align - 1))
}

#[inline]
pub const fn align_up_usize(val: usize, align: usize) -> Option<usize> {
    if align == 0 || !align.is_power_of_two() {
        return None;
    }
    let mask = align - 1;
    match val.checked_add(mask) {
        Some(v) => Some(v & !mask),
        None => None,
    }
}

/// Deterministic splitmix64 mixer (public domain hash mixing step).
#[inline]
pub const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_portable_bitops_exhaustive_edges() {
        assert_eq!(portable_ctz64(0), 64);
        assert_eq!(portable_clz64(0), 64);
        assert_eq!(portable_cto64(u64::MAX), 64);
        assert_eq!(portable_clo64(u64::MAX), 64);
        assert_eq!(portable_popcnt64(0), 0);
        assert_eq!(portable_popcnt64(u64::MAX), 64);

        for shift in 0..64 {
            let v = 1u64 << shift;
            assert_eq!(portable_ctz64(v), v.trailing_zeros());
            assert_eq!(portable_clz64(v), v.leading_zeros());
            assert_eq!(portable_popcnt64(v), v.count_ones());

            let pat = v | (v.wrapping_sub(1));
            assert_eq!(portable_cto64(pat), pat.trailing_ones());
            assert_eq!(portable_popcnt64(pat), pat.count_ones());
        }

        let samples = [
            0xDEAD_BEEF_CAFE_BABEu64,
            0x0000_0000_8000_0001u64,
            0xF000_0000_0000_000Fu64,
            0x0123_4567_89AB_CDEFu64,
        ];
        for s in samples {
            assert_eq!(portable_ctz64(s), s.trailing_zeros());
            assert_eq!(portable_clz64(s), s.leading_zeros());
            assert_eq!(portable_cto64(s), s.trailing_ones());
            assert_eq!(portable_clo64(s), s.leading_ones());
            assert_eq!(portable_popcnt64(s), s.count_ones());
        }
    }
}
