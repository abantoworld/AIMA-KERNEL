//! AIMA-VMM — Virtual Memory Management Engine
//! Manages non-overlapping virtual regions, W^X policy, guard pages,
//! TLB shootdown ordering, Copy-on-Write (COW), and fault resolution.

pub mod x86_64_paging;

use crate::afpm::{AfpmAllocFlags, AfpmArena};
use crate::common::{Asid, PAGE_SIZE, Pfn, PhysAddr, VirtAddr};
use crate::error::{AimaError, AimaResult};
use crate::hal::AimaHal;

pub use x86_64_paging::{
    ArchPageTableBackend, VmPermissions, X86_64PageTable, X86_64PagingMode,
};

/// Category of virtual address space region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmRegionKind {
    Anonymous,
    Shared,
    CowClone,
    Guard,
    DeviceMmio,
}

/// Fault operation type inspected by `handle_page_fault`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFaultAccess {
    Read,
    Write,
    Execute,
}

/// Virtual region descriptor maintained in sorted non-overlapping order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmRegion {
    pub start: VirtAddr,
    pub size_bytes: u64,
    pub perms: VmPermissions,
    pub kind: VmRegionKind,
}

impl VmRegion {
    #[inline]
    pub const fn end(self) -> u64 {
        self.start.0 + self.size_bytes
    }

    #[inline]
    pub const fn contains(self, vaddr: VirtAddr) -> bool {
        vaddr.0 >= self.start.0 && vaddr.0 < self.end()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrackedRegion {
    region: VmRegion,
    /// When `Some(owner_start)`, this `Guard` region is owned by the payload region at
    /// `owner_start` and must be reclaimed atomically when `owner_start` is unmapped.
    guard_owner: Option<VirtAddr>,
}

/// Virtual Address Space controller parameterized over any `ArchPageTableBackend`.
#[derive(Debug)]
pub struct VmmAddressSpace<B: ArchPageTableBackend> {
    asid: Asid,
    regions: Vec<TrackedRegion>,
    backend: B,
    enforce_wx: bool,
    cow_faults_resolved: u64,
    guard_faults_blocked: u64,
}

impl<B: ArchPageTableBackend> VmmAddressSpace<B> {
    pub fn new(asid: Asid, backend: B, enforce_wx: bool) -> Self {
        Self {
            asid,
            regions: Vec::new(),
            backend,
            enforce_wx,
            cow_faults_resolved: 0,
            guard_faults_blocked: 0,
        }
    }

    #[inline]
    pub fn asid(&self) -> Asid {
        self.asid
    }

    #[inline]
    pub fn backend(&self) -> &B {
        &self.backend
    }

    #[inline]
    pub fn region_count(&self) -> usize {
        self.regions.len()
    }

    #[inline]
    pub fn cow_faults_resolved(&self) -> u64 {
        self.cow_faults_resolved
    }

    #[inline]
    pub fn guard_faults_blocked(&self) -> u64 {
        self.guard_faults_blocked
    }

    fn check_non_overlapping(&self, start: u64, end: u64) -> AimaResult<()> {
        for tr in &self.regions {
            let r_end = tr.region.end();
            if start < r_end && end > tr.region.start.0 {
                return Err(AimaError::RegionOverlap);
            }
        }
        Ok(())
    }

    fn find_region(&self, vaddr: VirtAddr) -> Option<&VmRegion> {
        self.regions
            .iter()
            .find(|tr| tr.region.contains(vaddr))
            .map(|tr| &tr.region)
    }

    /// Maps a virtual region `[start, start + size_bytes)` with optional leading & trailing 4 KiB guard pages.
    pub fn map_region(
        &mut self,
        hal: &dyn AimaHal,
        arena: &mut AfpmArena,
        start: VirtAddr,
        size_bytes: u64,
        perms: VmPermissions,
        kind: VmRegionKind,
        guard_edges: bool,
    ) -> AimaResult<()> {
        let page = PAGE_SIZE as u64;
        if size_bytes == 0 || !start.is_aligned(page) || (size_bytes % page) != 0 {
            return Err(AimaError::InvalidAlignment);
        }
        if self.enforce_wx && perms.is_wx_violation() {
            return Err(AimaError::WxViolation);
        }
        if guard_edges && (kind == VmRegionKind::Guard || perms.contains(VmPermissions::GUARD)) {
            return Err(AimaError::InvalidRange);
        }

        let end = start.0.checked_add(size_bytes).ok_or(AimaError::InvalidRange)?;
        if guard_edges {
            if start.0 < page {
                return Err(AimaError::InvalidRange);
            }
            let guard_lo = start.0 - page;
            let guard_hi = end.checked_add(page).ok_or(AimaError::InvalidRange)?;
            self.check_non_overlapping(guard_lo, guard_hi)?;
        } else {
            self.check_non_overlapping(start.0, end)?;
        }

        let pages = (size_bytes / page) as usize;
        let is_backing_region = kind != VmRegionKind::Guard && !perms.contains(VmPermissions::GUARD);

        if is_backing_region {
            let needed_tables = self.backend.preflight_map_range(hal, start, pages)?;
            let needed_total = pages
                .checked_add(needed_tables)
                .ok_or(AimaError::OutOfMemory)?;
            if arena.free_frames() < needed_total {
                return Err(AimaError::OutOfMemory);
            }
        }

        let saved_tables = self.backend.table_frames_allocated();
        let mut mapped_pages: Vec<(VirtAddr, Pfn)> = Vec::with_capacity(pages);

        if is_backing_region {
            for i in 0..pages {
                let va = VirtAddr(start.0 + (i as u64) * page);
                let frame = match arena.allocate(1, 1, None, AfpmAllocFlags::ZEROED, Some(hal)) {
                    Ok(ext) => ext.base_pfn,
                    Err(e) => {
                        for (m_va, m_pfn) in mapped_pages.into_iter().rev() {
                            let _ = self.backend.unmap_page(hal, m_va);
                            let _ = arena.deallocate(m_pfn);
                        }
                        let _ = self
                            .backend
                            .rollback_tables_since(hal, arena, saved_tables);
                        return Err(e);
                    }
                };
                if let Err(e) = self.backend.map_page(hal, arena, va, frame, perms) {
                    let _ = arena.deallocate(frame);
                    for (m_va, m_pfn) in mapped_pages.into_iter().rev() {
                        let _ = self.backend.unmap_page(hal, m_va);
                        let _ = arena.deallocate(m_pfn);
                    }
                    let _ = self
                        .backend
                        .rollback_tables_since(hal, arena, saved_tables);
                    return Err(e);
                }
                mapped_pages.push((va, frame));
            }
        }

        if guard_edges {
            self.regions.push(TrackedRegion {
                region: VmRegion {
                    start: VirtAddr(start.0 - page),
                    size_bytes: page,
                    perms: VmPermissions::GUARD,
                    kind: VmRegionKind::Guard,
                },
                guard_owner: Some(start),
            });
        }
        self.regions.push(TrackedRegion {
            region: VmRegion {
                start,
                size_bytes,
                perms,
                kind,
            },
            guard_owner: None,
        });
        if guard_edges {
            self.regions.push(TrackedRegion {
                region: VmRegion {
                    start: VirtAddr(end),
                    size_bytes: page,
                    perms: VmPermissions::GUARD,
                    kind: VmRegionKind::Guard,
                },
                guard_owner: Some(start),
            });
        }
        self.regions.sort_by_key(|tr| tr.region.start.0);
        Ok(())
    }

    /// Unmaps a virtual region starting at `start`, enforcing:
    /// clear PTE -> HAL TLB shootdown -> release AFPM frame reference,
    /// and atomically removing any `Guard` edges owned by `start`.
    pub fn unmap_region(
        &mut self,
        hal: &dyn AimaHal,
        arena: &mut AfpmArena,
        start: VirtAddr,
    ) -> AimaResult<usize> {
        let pos = self
            .regions
            .iter()
            .position(|tr| tr.region.start == start)
            .ok_or(AimaError::NotMapped)?;
        let entry = self.regions[pos];
        if entry.region.kind == VmRegionKind::Guard {
            if entry.guard_owner.is_some() {
                // Edge guards belong to the enclosing payload region and cannot be detached singly.
                return Err(AimaError::GuardViolation);
            }
            self.regions.remove(pos);
            return Ok(0);
        }

        let reg = entry.region;
        let page = PAGE_SIZE as u64;
        let pages = (reg.size_bytes / page) as usize;
        let mut unmapped: Vec<(VirtAddr, Pfn)> = Vec::with_capacity(pages);

        for i in 0..pages {
            let va = VirtAddr(reg.start.0 + (i as u64) * page);
            match self.backend.unmap_page(hal, va) {
                Ok(Some(pfn)) => unmapped.push((va, pfn)),
                Ok(None) => {}
                Err(e) => {
                    // Best-effort rollback of pages unmapped so far on HAL I/O error
                    for (r_va, r_pfn) in unmapped.into_iter().rev() {
                        let _ = self.backend.map_page(hal, arena, r_va, r_pfn, reg.perms);
                    }
                    return Err(e);
                }
            }
        }

        // Strict ordering: TLB shootdown BEFORE freeing physical frames!
        hal.tlb_shootdown_range(self.asid, reg.start, reg.size_bytes);

        for (_, pfn) in &unmapped {
            let _ = arena.deallocate(*pfn)?;
        }

        // Atomically remove payload region AND its owned leading/trailing guard regions.
        self.regions
            .retain(|tr| tr.region.start != start && tr.guard_owner != Some(start));

        Ok(unmapped.len())
    }

    pub fn protect_region(
        &mut self,
        hal: &dyn AimaHal,
        start: VirtAddr,
        new_perms: VmPermissions,
    ) -> AimaResult<()> {
        if self.enforce_wx && new_perms.is_wx_violation() {
            return Err(AimaError::WxViolation);
        }
        let pos = self
            .regions
            .iter()
            .position(|tr| tr.region.start == start)
            .ok_or(AimaError::NotMapped)?;
        if self.regions[pos].region.kind == VmRegionKind::Guard {
            return Err(AimaError::GuardViolation);
        }
        let size_bytes = self.regions[pos].region.size_bytes;
        let old_perms = self.regions[pos].region.perms;
        let page = PAGE_SIZE as u64;
        let pages = (size_bytes / page) as usize;
        let mut updated: Vec<(VirtAddr, VmPermissions)> = Vec::with_capacity(pages);
        for i in 0..pages {
            let va = VirtAddr(start.0 + (i as u64) * page);
            let prev_perms = self
                .backend
                .translate(hal, va)
                .map(|(_, p)| p)
                .unwrap_or(old_perms);
            if let Err(e) = self.backend.protect_page(hal, va, new_perms) {
                for (r_va, r_perms) in updated.into_iter().rev() {
                    let _ = self.backend.protect_page(hal, r_va, r_perms);
                }
                return Err(e);
            }
            updated.push((va, prev_perms));
        }
        self.regions[pos].region.perms = new_perms;
        hal.tlb_shootdown_range(self.asid, start, size_bytes);
        Ok(())
    }

    /// Translates any virtual address inside a mapped page to its backing physical address.
    pub fn translate(&self, hal: &dyn AimaHal, vaddr: VirtAddr) -> AimaResult<(PhysAddr, VmPermissions)> {
        if let Some(reg) = self.find_region(vaddr) {
            if reg.kind == VmRegionKind::Guard || reg.perms.contains(VmPermissions::GUARD) {
                return Err(AimaError::GuardViolation);
            }
        }
        let aligned = vaddr.align_down(PAGE_SIZE as u64);
        let (pfn, perms) = self.backend.translate(hal, aligned)?;
        Ok((PhysAddr(pfn.to_phys().0 + (vaddr.page_offset() as u64)), perms))
    }

    /// Transactionally shares an existing mapped region into `dst` address space via
    /// Copy-on-Write semantics. Either every page succeeds atomically or all parent PTEs,
    /// child PTEs/tables, and AFPM physical refcounts remain completely unmodified.
    pub fn share_region_cow(
        &mut self,
        dst: &mut Self,
        hal: &dyn AimaHal,
        arena: &mut AfpmArena,
        src_start: VirtAddr,
        dst_start: VirtAddr,
    ) -> AimaResult<()> {
        let pos = self
            .regions
            .iter()
            .position(|tr| tr.region.start == src_start)
            .ok_or(AimaError::NotMapped)?;
        let src_reg = self.regions[pos].region;
        if src_reg.kind == VmRegionKind::Guard {
            return Err(AimaError::GuardViolation);
        }
        if src_reg.kind == VmRegionKind::DeviceMmio || src_reg.kind == VmRegionKind::Shared {
            return Err(AimaError::PermissionDenied);
        }
        if !dst_start.is_aligned(PAGE_SIZE as u64) {
            return Err(AimaError::InvalidAlignment);
        }
        let dst_end = dst_start
            .0
            .checked_add(src_reg.size_bytes)
            .ok_or(AimaError::InvalidRange)?;
        dst.check_non_overlapping(dst_start.0, dst_end)?;

        let cow_perms = src_reg.perms.without(VmPermissions::WRITE) | VmPermissions::COW;
        if self.enforce_wx && cow_perms.is_wx_violation() {
            return Err(AimaError::WxViolation);
        }
        let page = PAGE_SIZE as u64;
        let pages = (src_reg.size_bytes / page) as usize;

        // Phase 1: Preflight all source translations, destination unmapped checks, and page tables.
        let mut plan: Vec<(VirtAddr, VirtAddr, Pfn, VmPermissions)> = Vec::with_capacity(pages);
        for i in 0..pages {
            let s_va = VirtAddr(src_reg.start.0 + (i as u64) * page);
            let d_va = VirtAddr(dst_start.0 + (i as u64) * page);
            let (pfn, orig_perms) = self.backend.translate(hal, s_va)?;
            let _ = arena.refcount(pfn)?;
            plan.push((s_va, d_va, pfn, orig_perms));
        }

        let needed_dst_tables = dst.backend.preflight_map_range(hal, dst_start, pages)?;
        if arena.free_frames() < needed_dst_tables {
            return Err(AimaError::OutOfMemory);
        }

        // Phase 2: Staged commit with deterministic rollback on any fault/error.
        let saved_dst_tables = dst.backend.table_frames_allocated();
        let mut committed_dst_vas: Vec<VirtAddr> = Vec::with_capacity(pages);
        let mut committed_refs: Vec<Pfn> = Vec::with_capacity(pages);
        let mut committed_parent_vas: Vec<(VirtAddr, VmPermissions)> = Vec::with_capacity(pages);

        for &(s_va, d_va, pfn, orig_perms) in &plan {
            if let Err(e) = arena.inc_ref(pfn) {
                Self::rollback_cow_transaction(
                    self,
                    dst,
                    hal,
                    arena,
                    saved_dst_tables,
                    &committed_dst_vas,
                    &committed_parent_vas,
                    &committed_refs,
                );
                return Err(e);
            }
            committed_refs.push(pfn);

            if let Err(e) = dst.backend.map_page(hal, arena, d_va, pfn, cow_perms) {
                Self::rollback_cow_transaction(
                    self,
                    dst,
                    hal,
                    arena,
                    saved_dst_tables,
                    &committed_dst_vas,
                    &committed_parent_vas,
                    &committed_refs,
                );
                return Err(e);
            }
            committed_dst_vas.push(d_va);

            if let Err(e) = self.backend.protect_page(hal, s_va, cow_perms) {
                Self::rollback_cow_transaction(
                    self,
                    dst,
                    hal,
                    arena,
                    saved_dst_tables,
                    &committed_dst_vas,
                    &committed_parent_vas,
                    &committed_refs,
                );
                return Err(e);
            }
            committed_parent_vas.push((s_va, orig_perms));
        }

        self.regions[pos].region.perms = cow_perms;
        dst.regions.push(TrackedRegion {
            region: VmRegion {
                start: dst_start,
                size_bytes: src_reg.size_bytes,
                perms: cow_perms,
                kind: VmRegionKind::CowClone,
            },
            guard_owner: None,
        });
        dst.regions.sort_by_key(|tr| tr.region.start.0);

        hal.tlb_shootdown_range(self.asid, src_reg.start, src_reg.size_bytes);
        hal.tlb_shootdown_range(dst.asid, dst_start, src_reg.size_bytes);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn rollback_cow_transaction(
        parent: &mut Self,
        dst: &mut Self,
        hal: &dyn AimaHal,
        arena: &mut AfpmArena,
        saved_dst_tables: usize,
        committed_dst_vas: &[VirtAddr],
        committed_parent_vas: &[(VirtAddr, VmPermissions)],
        committed_refs: &[Pfn],
    ) {
        hal.disable_faults();
        for &(s_va, orig_perms) in committed_parent_vas.iter().rev() {
            let _ = parent.backend.protect_page(hal, s_va, orig_perms);
        }
        for &d_va in committed_dst_vas.iter().rev() {
            let _ = dst.backend.unmap_page(hal, d_va);
        }
        let _ = dst
            .backend
            .rollback_tables_since(hal, arena, saved_dst_tables);
        for &pfn in committed_refs.iter().rev() {
            let _ = arena.dec_ref(pfn);
        }
    }

    /// Resolves read/write/execute page faults including guard detection, W^X, and COW split.
    pub fn handle_page_fault(
        &mut self,
        hal: &dyn AimaHal,
        arena: &mut AfpmArena,
        fault_vaddr: VirtAddr,
        access: PageFaultAccess,
    ) -> AimaResult<PhysAddr> {
        let reg = self
            .find_region(fault_vaddr)
            .copied()
            .ok_or(AimaError::NotMapped)?;

        if reg.kind == VmRegionKind::Guard || reg.perms.contains(VmPermissions::GUARD) {
            self.guard_faults_blocked += 1;
            return Err(AimaError::GuardViolation);
        }

        let aligned = fault_vaddr.align_down(PAGE_SIZE as u64);
        let (old_pfn, page_perms) = self.backend.translate(hal, aligned)?;

        match access {
            PageFaultAccess::Read => {
                if !page_perms.contains(VmPermissions::READ) {
                    return Err(AimaError::PermissionDenied);
                }
                Ok(PhysAddr(old_pfn.to_phys().0 + (fault_vaddr.page_offset() as u64)))
            }
            PageFaultAccess::Execute => {
                if !page_perms.contains(VmPermissions::EXEC) {
                    return Err(AimaError::WxViolation);
                }
                Ok(PhysAddr(old_pfn.to_phys().0 + (fault_vaddr.page_offset() as u64)))
            }
            PageFaultAccess::Write => {
                if page_perms.contains(VmPermissions::WRITE) && !page_perms.contains(VmPermissions::COW) {
                    return Ok(PhysAddr(old_pfn.to_phys().0 + (fault_vaddr.page_offset() as u64)));
                }
                if !page_perms.contains(VmPermissions::COW) {
                    return Err(AimaError::PermissionDenied);
                }

                // Resolve Copy-on-Write fault deterministically.
                let upgraded_perms = page_perms.without(VmPermissions::COW) | VmPermissions::WRITE;
                if self.enforce_wx && upgraded_perms.is_wx_violation() {
                    return Err(AimaError::WxViolation);
                }

                let rc = arena.refcount(old_pfn)?;
                if rc <= 1 {
                    self.backend.protect_page(hal, aligned, upgraded_perms)?;
                    hal.tlb_invalidate_page(self.asid, aligned);
                    self.cow_faults_resolved += 1;
                    return Ok(PhysAddr(old_pfn.to_phys().0 + (fault_vaddr.page_offset() as u64)));
                }

                let new_ext = arena.allocate(1, 1, None, AfpmAllocFlags::NONE, Some(hal))?;
                let mut page_buf = [0u8; PAGE_SIZE];
                if let Err(e) = hal
                    .phys_read(old_pfn.to_phys(), &mut page_buf)
                    .and_then(|_| hal.phys_write(new_ext.base_pfn.to_phys(), &page_buf))
                {
                    let _ = arena.deallocate(new_ext.base_pfn);
                    return Err(e);
                }

                let saved_tables = self.backend.table_frames_allocated();
                let _ = self.backend.unmap_page(hal, aligned)?;
                if let Err(e) =
                    self.backend
                        .map_page(hal, arena, aligned, new_ext.base_pfn, upgraded_perms)
                {
                    let _ = self.backend.rollback_tables_since(hal, arena, saved_tables);
                    let _ = self
                        .backend
                        .map_page(hal, arena, aligned, old_pfn, page_perms);
                    let _ = arena.deallocate(new_ext.base_pfn);
                    return Err(e);
                }
                hal.tlb_invalidate_page(self.asid, aligned);
                let _ = arena.dec_ref(old_pfn)?;
                self.cow_faults_resolved += 1;
                Ok(PhysAddr(
                    new_ext.base_pfn.to_phys().0 + (fault_vaddr.page_offset() as u64),
                ))
            }
        }
    }

    pub fn teardown(mut self, hal: &dyn AimaHal, arena: &mut AfpmArena) -> AimaResult<()> {
        let starts: Vec<VirtAddr> = self
            .regions
            .iter()
            .filter(|tr| tr.guard_owner.is_none())
            .map(|tr| tr.region.start)
            .collect();
        for s in starts {
            if self.regions.iter().any(|tr| tr.region.start == s) {
                let _ = self.unmap_region(hal, arena, s)?;
            }
        }
        self.backend.release_all_tables(arena)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::afpm::MemoryZone;
    use crate::common::NumaNodeId;
    use crate::hal::HostSimulatedHal;

    #[test]
    fn test_vmm_wx_guard_tlb_and_cow_split() {
        let hal = HostSimulatedHal::new_uma(8 * 1024 * 1024, 2);
        let mut arena =
            AfpmArena::new_contiguous(Pfn(0), 1024, NumaNodeId(0), MemoryZone::Standard).unwrap();

        let pt1 = X86_64PageTable::new(X86_64PagingMode::Pml4, &hal, &mut arena).unwrap();
        let pt2 = X86_64PageTable::new(X86_64PagingMode::Pml5, &hal, &mut arena).unwrap();
        let mut as1 = VmmAddressSpace::new(Asid(1), pt1, true);
        let mut as2 = VmmAddressSpace::new(Asid(2), pt2, true);

        // W^X rejection
        assert_eq!(
            as1.map_region(
                &hal,
                &mut arena,
                VirtAddr(0x1000_0000),
                4096,
                VmPermissions::READ | VmPermissions::WRITE | VmPermissions::EXEC,
                VmRegionKind::Anonymous,
                false
            ),
            Err(AimaError::WxViolation)
        );

        // Guard sandwiching
        as1.map_region(
            &hal,
            &mut arena,
            VirtAddr(0x2000_0000),
            8192,
            VmPermissions::READ | VmPermissions::WRITE | VmPermissions::USER,
            VmRegionKind::Anonymous,
            true,
        )
        .unwrap();

        assert_eq!(
            as1.handle_page_fault(&hal, &mut arena, VirtAddr(0x1FFF_F010), PageFaultAccess::Read),
            Err(AimaError::GuardViolation)
        );

        let (p1, _) = as1.translate(&hal, VirtAddr(0x2000_0000)).unwrap();
        hal.phys_write_u64(p1, 0xAAAA_BBBB_CCCC_DDDD).unwrap();

        // COW share with as2
        as1.share_region_cow(&mut as2, &hal, &mut arena, VirtAddr(0x2000_0000), VirtAddr(0x4000_0000))
            .unwrap();
        let (p2_shared, _) = as2.translate(&hal, VirtAddr(0x4000_0000)).unwrap();
        assert_eq!(p2_shared, p1);

        // Write fault in as2 breaks COW into private frame retaining copied contents
        let p2_private = as2
            .handle_page_fault(&hal, &mut arena, VirtAddr(0x4000_0000), PageFaultAccess::Write)
            .unwrap();
        assert_ne!(p2_private, p1);
        assert_eq!(hal.phys_read_u64(p2_private).unwrap(), 0xAAAA_BBBB_CCCC_DDDD);
        assert!(hal.tlb_shootdown_count() >= 4);

        as2.teardown(&hal, &mut arena).unwrap();
        as1.teardown(&hal, &mut arena).unwrap();
        assert_eq!(arena.free_frames(), 1024);
    }
}
