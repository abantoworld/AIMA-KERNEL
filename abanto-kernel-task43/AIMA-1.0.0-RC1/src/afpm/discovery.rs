//! AFPM Physical Memory Discovery Sweep & Reservation Precedence Engine

use crate::common::{align_down_u64, align_up_u64, NumaNodeId, PAGE_SHIFT, PAGE_SIZE, Pfn};
use crate::hal::{PhysMemoryDescriptor, PhysMemoryKind};

/// Cleaned, non-overlapping, page-aligned physical memory region produced by discovery sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanedPhysRegion {
    pub base_pfn: Pfn,
    pub frame_count: u64,
    pub kind: PhysMemoryKind,
    pub node_id: NumaNodeId,
}

impl CleanedPhysRegion {
    #[inline]
    pub fn end_pfn(self) -> u64 {
        self.base_pfn.0 + self.frame_count
    }

    #[inline]
    pub fn is_usable(self) -> bool {
        matches!(
            self.kind,
            PhysMemoryKind::Usable | PhysMemoryKind::CxlMemory | PhysMemoryKind::PersistentMemory
        )
    }
}

/// Nine-level precedence ordering (higher rank overrides lower rank on overlap).
#[inline]
const fn precedence_rank(kind: PhysMemoryKind) -> u8 {
    match kind {
        PhysMemoryKind::Usable => 1,
        PhysMemoryKind::AcpiReclaim => 2,
        PhysMemoryKind::BootloaderReclaim => 3,
        PhysMemoryKind::CxlMemory => 4,
        PhysMemoryKind::PersistentMemory => 5,
        PhysMemoryKind::AcpiNvs => 6,
        PhysMemoryKind::Mmio => 7,
        PhysMemoryKind::KernelImage => 8,
        PhysMemoryKind::Reserved => 9,
        PhysMemoryKind::BadMemory => 10,
    }
}

#[derive(Debug, Clone, Copy)]
struct SpanInterval {
    start_pfn: u64,
    end_pfn: u64,
    kind: PhysMemoryKind,
    node_id: NumaNodeId,
}

/// Clean-room firmware region normalization and overlap precedence resolver.
pub struct PhysicalRegionSweep;

impl PhysicalRegionSweep {
    /// Normalizes firmware memory descriptors with overflow checks, asymmetric
    /// alignment (inward for usable pools, outward for reserved/MMIO/bad frames),
    /// overlap precedence, and adjacent coalescing.
    pub fn sweep(descriptors: &[PhysMemoryDescriptor]) -> Vec<CleanedPhysRegion> {
        let mut intervals = Vec::new();
        let page = PAGE_SIZE as u64;

        for desc in descriptors {
            if desc.size == 0 {
                continue;
            }
            // Checked end calculation prevents u64 wrap-around bugs near physical top.
            let raw_end = desc.base.0.saturating_add(desc.size);
            if raw_end <= desc.base.0 {
                continue;
            }

            let is_usable_pool = matches!(
                desc.kind,
                PhysMemoryKind::Usable
                    | PhysMemoryKind::AcpiReclaim
                    | PhysMemoryKind::BootloaderReclaim
                    | PhysMemoryKind::CxlMemory
                    | PhysMemoryKind::PersistentMemory
            );

            let (aligned_start, aligned_end) = if is_usable_pool {
                // Shrink inward so partial firmware pages are never treated as allocatable.
                let s = match align_up_u64(desc.base.0, page) {
                    Some(v) => v,
                    None => continue,
                };
                let e = align_down_u64(raw_end, page).unwrap_or(0);
                (s, e)
            } else {
                // Expand outward so every touched partial page is strongly protected.
                let s = align_down_u64(desc.base.0, page).unwrap_or(0);
                let e = align_up_u64(raw_end, page).unwrap_or(raw_end & !(page - 1));
                (s, e)
            };

            if aligned_end <= aligned_start {
                continue;
            }

            intervals.push(SpanInterval {
                start_pfn: aligned_start >> PAGE_SHIFT,
                end_pfn: aligned_end >> PAGE_SHIFT,
                kind: desc.kind,
                node_id: desc.node_id,
            });
        }

        if intervals.is_empty() {
            return Vec::new();
        }

        // Collect all unique boundary points (sweep-line event coordinates).
        let mut bounds = Vec::with_capacity(intervals.len() * 2);
        for iv in &intervals {
            bounds.push(iv.start_pfn);
            bounds.push(iv.end_pfn);
        }
        bounds.sort_unstable();
        bounds.dedup();

        let mut cleaned: Vec<CleanedPhysRegion> = Vec::new();

        for win in bounds.windows(2) {
            let s = win[0];
            let e = win[1];
            if e <= s {
                continue;
            }
            let mut winner: Option<&SpanInterval> = None;
            for iv in &intervals {
                if iv.start_pfn <= s && iv.end_pfn >= e {
                    match winner {
                        None => winner = Some(iv),
                        Some(prev) => {
                            if precedence_rank(iv.kind) > precedence_rank(prev.kind) {
                                winner = Some(iv);
                            }
                        }
                    }
                }
            }

            if let Some(w) = winner {
                if let Some(last) = cleaned.last_mut() {
                    if last.end_pfn() == s && last.kind == w.kind && last.node_id == w.node_id {
                        last.frame_count += e - s;
                        continue;
                    }
                }
                cleaned.push(CleanedPhysRegion {
                    base_pfn: Pfn(s),
                    frame_count: e - s,
                    kind: w.kind,
                    node_id: w.node_id,
                });
            }
        }

        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::PhysAddr;

    #[test]
    fn test_sweep_precedence_and_asymmetric_alignment() {
        let descriptors = [
            // Unaligned usable region [100 .. 16384 + 100]: inward -> [4096 .. 16384] = PFN 1..4
            PhysMemoryDescriptor {
                base: PhysAddr(100),
                size: 16384,
                kind: PhysMemoryKind::Usable,
                node_id: NumaNodeId(0),
            },
            // Overlapping unaligned MMIO at byte 8192 + 512 (len 128): outward -> [8192 .. 12288] = PFN 2..3
            PhysMemoryDescriptor {
                base: PhysAddr(8704),
                size: 128,
                kind: PhysMemoryKind::Mmio,
                node_id: NumaNodeId(0),
            },
            // Near u64::MAX overflow guard
            PhysMemoryDescriptor {
                base: PhysAddr(u64::MAX - 256),
                size: 8192,
                kind: PhysMemoryKind::Usable,
                node_id: NumaNodeId(0),
            },
        ];

        let res = PhysicalRegionSweep::sweep(&descriptors);
        assert_eq!(res.len(), 3);
        assert_eq!(res[0].base_pfn, Pfn(1));
        assert_eq!(res[0].frame_count, 1);
        assert_eq!(res[0].kind, PhysMemoryKind::Usable);

        assert_eq!(res[1].base_pfn, Pfn(2));
        assert_eq!(res[1].frame_count, 1);
        assert_eq!(res[1].kind, PhysMemoryKind::Mmio);

        assert_eq!(res[2].base_pfn, Pfn(3));
        assert_eq!(res[2].frame_count, 1);
        assert_eq!(res[2].kind, PhysMemoryKind::Usable);
    }
}
