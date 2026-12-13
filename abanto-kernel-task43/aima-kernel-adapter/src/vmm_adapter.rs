use crate::anme_adapter::{order_remote_candidates, MAX_NUMA_NODES};
use crate::common::PAGE_SIZE;
use crate::error::{AimaError, AimaResult};

pub const CANONICAL_LOW_END: u64 = 0x0000_7FFF_FFFF_FFFF;
pub const CANONICAL_HIGH_START: u64 = 0xFFFF_8000_0000_0000;
/// Shared kernel MMIO hole mapped via PDPT[3] (3 GiB .. 4 GiB) must never be user-mapped or mutated.
pub const MMIO_GUARD_START: u64 = 0xC000_0000;
pub const MMIO_GUARD_END: u64 = 0x1_0000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VmmNodePolicy {
    LocalPreferred = 0,
    BindNode = 1,
    Interleave = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmmNodePlacement {
    pub selected_node: u8,
    pub policy: VmmNodePolicy,
    pub used_fallback: bool,
}

#[inline]
pub const fn is_canonical(vaddr: u64) -> bool {
    vaddr <= CANONICAL_LOW_END || vaddr >= CANONICAL_HIGH_START
}

/// Returns `true` if `vaddr` falls in kernel low memory, the PDPT[3] MMIO window, or kernel high-half.
#[inline]
pub const fn is_kernel_or_mmio_region(vaddr: u64, user_space_base: u64) -> bool {
    vaddr < user_space_base
        || (vaddr >= MMIO_GUARD_START && vaddr < MMIO_GUARD_END)
        || vaddr >= CANONICAL_HIGH_START
}

/// Returns `true` if `[base, base + size)` would overflow u64.
#[inline]
pub const fn user_range_overflows(base: u64, size: u64) -> bool {
    base.checked_add(size).is_none()
}

/// Validates that user heap `[0..heap_end)` and stack `[stack_base..)` do not collide
/// and preserve an unmapped guard page immediately below `stack_base`.
#[inline]
pub const fn validate_user_layout_disjoint(
    heap_end: u64,
    stack_base: u64,
    require_guard_page: bool,
) -> bool {
    if require_guard_page {
        match guard_page_below(stack_base) {
            Some(guard_va) => heap_end <= guard_va,
            None => false,
        }
    } else {
        heap_end <= stack_base
    }
}

/// Enforces AIMA-VMM policy alignment (`canonical`, page alignment, kernel/MMIO-range protection, W^X)
/// without displacing ABANTO-KERNEL's native 4-level CR3 + shared PDPT[0]/PDPT[3] engine.
#[inline]
pub const fn validate_user_mapping(
    vaddr: u64,
    user_space_base: u64,
    writable: bool,
    executable: bool,
) -> bool {
    if !is_canonical(vaddr) {
        return false;
    }
    if (vaddr & ((PAGE_SIZE as u64) - 1)) != 0 {
        return false;
    }
    if is_kernel_or_mmio_region(vaddr, user_space_base) {
        return false;
    }
    if writable && executable {
        return false;
    }
    true
}

#[inline]
pub const fn validate_user_mapping_result(
    vaddr: u64,
    user_space_base: u64,
    writable: bool,
    executable: bool,
) -> AimaResult<()> {
    if writable && executable {
        return Err(AimaError::WxViolation);
    }
    if !is_canonical(vaddr) || (vaddr & ((PAGE_SIZE as u64) - 1)) != 0 {
        return Err(AimaError::InvalidAddress);
    }
    if is_kernel_or_mmio_region(vaddr, user_space_base) {
        return Err(AimaError::PermissionDenied);
    }
    Ok(())
}

/// Selects the target NUMA node for a VMM page table or 4K data frame allocation
/// using ANME's SLIT-ordered fallback when the preferred node is exhausted.
pub fn select_vmm_frame_node(
    preferred_node: usize,
    policy: VmmNodePolicy,
    page_vaddr: u64,
    node_count: usize,
    node_free_frames: &[usize; MAX_NUMA_NODES],
    distances: &[[u8; MAX_NUMA_NODES]; MAX_NUMA_NODES],
) -> VmmNodePlacement {
    let n_cnt = node_count.clamp(1, MAX_NUMA_NODES);
    let pref = preferred_node.min(n_cnt - 1);

    match policy {
        VmmNodePolicy::BindNode => VmmNodePlacement {
            selected_node: pref as u8,
            policy,
            used_fallback: false,
        },
        VmmNodePolicy::Interleave => {
            let vpn = (page_vaddr >> 12) as usize;
            let target = vpn % n_cnt;
            if node_free_frames[target] > 0 {
                return VmmNodePlacement {
                    selected_node: target as u8,
                    policy,
                    used_fallback: target != pref,
                };
            }
            for off in 1..n_cnt {
                let cand = (target + off) % n_cnt;
                if node_free_frames[cand] > 0 {
                    return VmmNodePlacement {
                        selected_node: cand as u8,
                        policy,
                        used_fallback: cand != pref,
                    };
                }
            }
            VmmNodePlacement {
                selected_node: target as u8,
                policy,
                used_fallback: target != pref,
            }
        }
        VmmNodePolicy::LocalPreferred => {
            if node_free_frames[pref] > 0 || n_cnt <= 1 {
                return VmmNodePlacement {
                    selected_node: pref as u8,
                    policy,
                    used_fallback: false,
                };
            }
            let mut cands = [0u8; MAX_NUMA_NODES];
            let cnt = order_remote_candidates(pref, n_cnt, distances, &mut cands);
            for i in 0..cnt {
                let cand = cands[i] as usize;
                if node_free_frames[cand] > 0 {
                    return VmmNodePlacement {
                        selected_node: cand as u8,
                        policy,
                        used_fallback: true,
                    };
                }
            }
            VmmNodePlacement {
                selected_node: pref as u8,
                policy,
                used_fallback: false,
            }
        }
    }
}

#[inline]
pub const fn guard_page_below(stack_base: u64) -> Option<u64> {
    stack_base.checked_sub(PAGE_SIZE as u64)
}

#[inline]
pub const fn should_trigger_cow(flags: u64, cow_bit: u64, write_fault: bool) -> bool {
    write_fault && (flags & cow_bit) != 0
}
