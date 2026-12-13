//! AOME Size-Class Geometry (31 spaced classes from 16 B to 4096 B)

use crate::common::PAGE_SIZE;
use crate::error::{AimaError, AimaResult};

/// 31 clean-room spaced size classes ensuring <20% internal waste above 32 bytes.
pub const SIZE_CLASSES: [usize; 31] = [
    16, 24, 32, 40, 48, 56, 64,
    80, 96, 112, 128,
    160, 192, 224, 256,
    320, 384, 448, 512,
    640, 768, 896, 1024,
    1280, 1536, 1792, 2048,
    2560, 3072, 3584, 4096,
];

/// Maximum slots tracked per out-of-band slab (`[u64; 4]` = 256 bits).
pub const MAX_SLOTS_PER_SLAB: usize = 256;

/// Computes the slab extent frames and slot capacity for a given size-class index.
#[inline]
pub const fn slab_geometry_for_class(class_idx: usize) -> (usize, usize) {
    let obj_size = SIZE_CLASSES[class_idx];
    let mut frames = 1usize;
    if obj_size >= 1024 {
        // Multi-frame slab reduces external allocation churn for large small-class objects.
        frames = (obj_size * 8 + PAGE_SIZE - 1) / PAGE_SIZE;
    }
    let raw_slots = (frames * PAGE_SIZE) / obj_size;
    let slots = if raw_slots > MAX_SLOTS_PER_SLAB {
        MAX_SLOTS_PER_SLAB
    } else {
        raw_slots
    };
    (frames, slots)
}

/// Size in bytes of the physical trailing boundary canary written when `CANARY_GUARD` is enabled.
pub const PHYSICAL_CANARY_BYTES: usize = 8;

/// Maps requested `(bytes, align)` to a size class index `0..31`, or `None` if `> 4096 B`.
#[inline]
pub fn select_size_class(bytes: usize, align: usize) -> AimaResult<Option<usize>> {
    select_size_class_with_canary(bytes, align, false)
}

/// Maps requested `(bytes, align, with_canary)` to a size class index `0..31`, or `None` if large.
///
/// Guarantees:
/// - Checked `bytes + PHYSICAL_CANARY_BYTES` overflow detection (`InvalidSize`).
/// - Power-of-two `align` validation (`InvalidAlignment`).
/// - Selected class satisfies both `cls >= required_bytes` and `cls % eff_align == 0`
///   so every consecutive slot inside a page-aligned slab satisfies `align`.
#[inline]
pub fn select_size_class_with_canary(
    bytes: usize,
    align: usize,
    with_canary: bool,
) -> AimaResult<Option<usize>> {
    if bytes == 0 {
        return Err(AimaError::InvalidSize);
    }
    let eff_align = align.max(1);
    if !eff_align.is_power_of_two() {
        return Err(AimaError::InvalidAlignment);
    }
    let total_needed = if with_canary {
        bytes
            .checked_add(PHYSICAL_CANARY_BYTES)
            .ok_or(AimaError::InvalidSize)?
    } else {
        bytes
    };
    let effective = total_needed.max(eff_align);
    if effective > SIZE_CLASSES[SIZE_CLASSES.len() - 1] {
        return Ok(None);
    }
    for (idx, &cls) in SIZE_CLASSES.iter().enumerate() {
        if cls >= effective && (cls % eff_align) == 0 {
            return Ok(Some(idx));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_size_classes_bounded_internal_fragmentation() {
        for bytes in 1..=4096 {
            let idx = select_size_class(bytes, 1).unwrap().unwrap();
            let slot = SIZE_CLASSES[idx];
            assert!(slot >= bytes);
            if bytes > 32 {
                let waste_ratio = ((slot - bytes) as f64) / (slot as f64);
                assert!(
                    waste_ratio < 0.25,
                    "bytes={} slot={} waste={}",
                    bytes,
                    slot,
                    waste_ratio
                );
            }
        }
        assert_eq!(select_size_class(4097, 1).unwrap(), None);
        assert_eq!(select_size_class(0, 1), Err(AimaError::InvalidSize));
        assert_eq!(select_size_class(32, 3), Err(AimaError::InvalidAlignment));

        // Canary reservation pushes 4089..=4096 into large-object AFPM tier.
        assert_eq!(select_size_class_with_canary(4088, 1, true).unwrap(), Some(30));
        assert_eq!(select_size_class_with_canary(4089, 1, true).unwrap(), None);
        assert_eq!(
            select_size_class_with_canary(usize::MAX, 1, true),
            Err(AimaError::InvalidSize)
        );
        // Alignment divisibility: 20 B @ align 16 skips 24 B and selects 32 B.
        let aligned_idx = select_size_class_with_canary(20, 16, false).unwrap().unwrap();
        assert_eq!(SIZE_CLASSES[aligned_idx], 32);
    }
}
