//! Clean-Room x86_64 4-Level (PML4) / 5-Level (PML5) Page Table Backend
//! Operates directly over AFPM physical frames via `AimaHal::phys_read_u64`/`phys_write_u64`.

use std::collections::BTreeSet;
use std::ops::BitOr;

use crate::afpm::{AfpmAllocFlags, AfpmArena};
use crate::common::{PAGE_SHIFT, PAGE_SIZE, Pfn, PhysAddr, VirtAddr};
use crate::error::{AimaError, AimaResult};
use crate::hal::AimaHal;

/// Virtual memory page & region permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VmPermissions(pub u16);

impl VmPermissions {
    pub const NONE: Self = Self(0);
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const EXEC: Self = Self(1 << 2);
    pub const USER: Self = Self(1 << 3);
    pub const COW: Self = Self(1 << 4);
    pub const GUARD: Self = Self(1 << 5);
    pub const SHARED: Self = Self(1 << 6);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    #[inline]
    pub const fn is_wx_violation(self) -> bool {
        self.contains(Self::WRITE) && self.contains(Self::EXEC)
    }
}

impl BitOr for VmPermissions {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

/// Hardware-independent architecture page-table contract consumed by `VmmAddressSpace`.
pub trait ArchPageTableBackend {
    fn root_pfn(&self) -> Pfn;
    fn table_frames_allocated(&self) -> usize;
    fn map_page(
        &mut self,
        hal: &dyn AimaHal,
        arena: &mut AfpmArena,
        vaddr: VirtAddr,
        pfn: Pfn,
        perms: VmPermissions,
    ) -> AimaResult<()>;
    fn unmap_page(&mut self, hal: &dyn AimaHal, vaddr: VirtAddr) -> AimaResult<Option<Pfn>>;
    fn protect_page(
        &mut self,
        hal: &dyn AimaHal,
        vaddr: VirtAddr,
        perms: VmPermissions,
    ) -> AimaResult<()>;
    fn translate(&self, hal: &dyn AimaHal, vaddr: VirtAddr) -> AimaResult<(Pfn, VmPermissions)>;
    fn release_all_tables(&mut self, arena: &mut AfpmArena) -> AimaResult<()>;

    /// Counts new intermediate page-table frames needed for `[start, start + pages*4KiB)`
    /// and verifies target leaf slots are canonical, aligned, and unmapped.
    fn preflight_map_range(
        &self,
        _hal: &dyn AimaHal,
        _start: VirtAddr,
        _pages: usize,
    ) -> AimaResult<usize> {
        Ok(0)
    }

    /// Rolls back newly allocated page-table frames above `saved_table_count`, clearing
    /// their parent links before returning frames to `arena`.
    fn rollback_tables_since(
        &mut self,
        _hal: &dyn AimaHal,
        _arena: &mut AfpmArena,
        _saved_table_count: usize,
    ) -> AimaResult<()> {
        Ok(())
    }
}

/// Paging hierarchy depth for x86_64.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X86_64PagingMode {
    Pml4,
    Pml5,
}

const PTE_PRESENT: u64 = 1 << 0;
const PTE_WRITABLE: u64 = 1 << 1;
const PTE_USER: u64 = 1 << 2;
const PTE_ACCESSED: u64 = 1 << 5;
const PTE_DIRTY: u64 = 1 << 6;
const PTE_SW_COW: u64 = 1 << 9;
const PTE_SW_SHARED: u64 = 1 << 10;
const PTE_NX: u64 = 1 << 63;
const PTE_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

/// Clean-room x86_64 multi-level page table implementation backed by real AFPM frames.
#[derive(Debug)]
pub struct X86_64PageTable {
    mode: X86_64PagingMode,
    root_pfn: Pfn,
    /// `(table_pfn, optional_parent_pte_phys_addr)` so transactional rollback can cleanly unlink
    /// and deallocate intermediate page-table frames in reverse order.
    allocated_tables: Vec<(Pfn, Option<PhysAddr>)>,
}

impl X86_64PageTable {
    pub fn new(
        mode: X86_64PagingMode,
        hal: &dyn AimaHal,
        arena: &mut AfpmArena,
    ) -> AimaResult<Self> {
        let caps = hal.capabilities();
        match mode {
            X86_64PagingMode::Pml4 if !caps.x86_64_pml4 => {
                return Err(AimaError::UnsupportedPlatformFeature)
            }
            X86_64PagingMode::Pml5 if !caps.x86_64_pml5 => {
                return Err(AimaError::UnsupportedPlatformFeature)
            }
            _ => {}
        }
        let root = arena.allocate(1, 1, None, AfpmAllocFlags::ZEROED, Some(hal))?;
        Ok(Self {
            mode,
            root_pfn: root.base_pfn,
            allocated_tables: vec![(root.base_pfn, None)],
        })
    }

    #[inline]
    pub fn mode(&self) -> X86_64PagingMode {
        self.mode
    }

    #[inline]
    fn levels(&self) -> usize {
        match self.mode {
            X86_64PagingMode::Pml4 => 4,
            X86_64PagingMode::Pml5 => 5,
        }
    }

    #[inline]
    fn is_canonical(&self, vaddr: VirtAddr) -> bool {
        let top_bit = match self.mode {
            X86_64PagingMode::Pml4 => 47,
            X86_64PagingMode::Pml5 => 56,
        };
        let sign = (vaddr.0 >> top_bit) & 1;
        let upper = vaddr.0 >> (top_bit + 1);
        if sign == 0 {
            upper == 0
        } else {
            let expected = (1u64 << (63 - top_bit)) - 1;
            upper == expected
        }
    }

    #[inline]
    fn level_index(vaddr: VirtAddr, level: usize) -> usize {
        // level 1 = PT [12..21), level 2 = PD [21..30), level 3 = PDPT [30..39),
        // level 4 = PML4 [39..48), level 5 = PML5 [48..57)
        let shift = 12 + (level - 1) * 9;
        ((vaddr.0 >> shift) & 0x1FF) as usize
    }

    #[inline]
    fn encode_leaf_pte(pfn: Pfn, perms: VmPermissions) -> u64 {
        let mut pte = (pfn.0 << PAGE_SHIFT) & PTE_ADDR_MASK;
        if perms.contains(VmPermissions::READ)
            || perms.contains(VmPermissions::WRITE)
            || perms.contains(VmPermissions::EXEC)
            || perms.contains(VmPermissions::COW)
        {
            pte |= PTE_PRESENT | PTE_ACCESSED;
        }
        if perms.contains(VmPermissions::WRITE) && !perms.contains(VmPermissions::COW) {
            pte |= PTE_WRITABLE | PTE_DIRTY;
        }
        if perms.contains(VmPermissions::USER) {
            pte |= PTE_USER;
        }
        if perms.contains(VmPermissions::COW) {
            pte |= PTE_SW_COW;
        }
        if perms.contains(VmPermissions::SHARED) {
            pte |= PTE_SW_SHARED;
        }
        if !perms.contains(VmPermissions::EXEC) {
            pte |= PTE_NX;
        }
        pte
    }

    #[inline]
    fn decode_leaf_pte(pte: u64) -> (Pfn, VmPermissions) {
        let pfn = Pfn((pte & PTE_ADDR_MASK) >> PAGE_SHIFT);
        let mut perms = VmPermissions::READ;
        if (pte & PTE_WRITABLE) != 0 {
            perms = perms | VmPermissions::WRITE;
        }
        if (pte & PTE_USER) != 0 {
            perms = perms | VmPermissions::USER;
        }
        if (pte & PTE_SW_COW) != 0 {
            perms = perms | VmPermissions::COW;
        }
        if (pte & PTE_SW_SHARED) != 0 {
            perms = perms | VmPermissions::SHARED;
        }
        if (pte & PTE_NX) == 0 {
            perms = perms | VmPermissions::EXEC;
        }
        (pfn, perms)
    }

    fn walk_to_leaf_slot(
        &self,
        hal: &dyn AimaHal,
        vaddr: VirtAddr,
    ) -> AimaResult<Option<PhysAddr>> {
        if !self.is_canonical(vaddr) || !vaddr.is_aligned(4096) {
            return Err(AimaError::InvalidAddress);
        }
        let mut table_pfn = self.root_pfn;
        for lvl in (2..=self.levels()).rev() {
            let idx = Self::level_index(vaddr, lvl);
            let entry_addr = PhysAddr(table_pfn.to_phys().0 + (idx as u64) * 8);
            let pte = hal.phys_read_u64(entry_addr)?;
            if (pte & PTE_PRESENT) == 0 {
                return Ok(None);
            }
            table_pfn = Pfn((pte & PTE_ADDR_MASK) >> PAGE_SHIFT);
        }
        let leaf_idx = Self::level_index(vaddr, 1);
        Ok(Some(PhysAddr(table_pfn.to_phys().0 + (leaf_idx as u64) * 8)))
    }
}

impl ArchPageTableBackend for X86_64PageTable {
    fn root_pfn(&self) -> Pfn {
        self.root_pfn
    }

    fn table_frames_allocated(&self) -> usize {
        self.allocated_tables.len()
    }

    fn preflight_map_range(
        &self,
        hal: &dyn AimaHal,
        start: VirtAddr,
        pages: usize,
    ) -> AimaResult<usize> {
        let mut planned_tables: BTreeSet<(usize, u64)> = BTreeSet::new();
        let page_bytes = PAGE_SIZE as u64;
        for i in 0..pages {
            let off = (i as u64)
                .checked_mul(page_bytes)
                .ok_or(AimaError::InvalidRange)?;
            let va = VirtAddr(start.0.checked_add(off).ok_or(AimaError::InvalidRange)?);
            if !self.is_canonical(va) || !va.is_aligned(page_bytes) {
                return Err(AimaError::InvalidAddress);
            }
            if let Some(leaf_addr) = self.walk_to_leaf_slot(hal, va)? {
                let old = hal.phys_read_u64(leaf_addr)?;
                if (old & PTE_PRESENT) != 0 {
                    return Err(AimaError::AlreadyMapped);
                }
            }

            let mut table_pfn_opt = Some(self.root_pfn);
            for lvl in (2..=self.levels()).rev() {
                let shift = 12 + (lvl - 1) * 9;
                let prefix = va.0 >> shift;
                if let Some(table_pfn) = table_pfn_opt {
                    let idx = Self::level_index(va, lvl);
                    let entry_addr = PhysAddr(table_pfn.to_phys().0 + (idx as u64) * 8);
                    let pte = hal.phys_read_u64(entry_addr)?;
                    if (pte & PTE_PRESENT) == 0 {
                        planned_tables.insert((lvl, prefix));
                        table_pfn_opt = None;
                    } else {
                        table_pfn_opt = Some(Pfn((pte & PTE_ADDR_MASK) >> PAGE_SHIFT));
                    }
                } else {
                    planned_tables.insert((lvl, prefix));
                }
            }
        }
        Ok(planned_tables.len())
    }

    fn rollback_tables_since(
        &mut self,
        hal: &dyn AimaHal,
        arena: &mut AfpmArena,
        saved_table_count: usize,
    ) -> AimaResult<()> {
        let keep = saved_table_count.max(1);
        while self.allocated_tables.len() > keep {
            if let Some((table_pfn, parent_entry_opt)) = self.allocated_tables.pop() {
                if let Some(parent_entry_addr) = parent_entry_opt {
                    let _ = hal.phys_write_u64(parent_entry_addr, 0);
                }
                let _ = arena.deallocate(table_pfn);
            }
        }
        Ok(())
    }

    fn map_page(
        &mut self,
        hal: &dyn AimaHal,
        arena: &mut AfpmArena,
        vaddr: VirtAddr,
        pfn: Pfn,
        perms: VmPermissions,
    ) -> AimaResult<()> {
        if !self.is_canonical(vaddr) || !vaddr.is_aligned(4096) {
            return Err(AimaError::InvalidAddress);
        }
        if perms.is_wx_violation() {
            return Err(AimaError::WxViolation);
        }
        if perms.contains(VmPermissions::GUARD) {
            return Err(AimaError::GuardViolation);
        }

        let saved_tables = self.allocated_tables.len();
        let mut table_pfn = self.root_pfn;
        for lvl in (2..=self.levels()).rev() {
            let idx = Self::level_index(vaddr, lvl);
            let entry_addr = PhysAddr(table_pfn.to_phys().0 + (idx as u64) * 8);
            let mut pte = match hal.phys_read_u64(entry_addr) {
                Ok(v) => v,
                Err(e) => {
                    let _ = self.rollback_tables_since(hal, arena, saved_tables);
                    return Err(e);
                }
            };
            if (pte & PTE_PRESENT) == 0 {
                let next_tbl = match arena.allocate(1, 1, None, AfpmAllocFlags::ZEROED, Some(hal)) {
                    Ok(ext) => ext,
                    Err(e) => {
                        let _ = self.rollback_tables_since(hal, arena, saved_tables);
                        return Err(e);
                    }
                };
                self.allocated_tables
                    .push((next_tbl.base_pfn, Some(entry_addr)));
                pte = ((next_tbl.base_pfn.0 << PAGE_SHIFT) & PTE_ADDR_MASK)
                    | PTE_PRESENT
                    | PTE_WRITABLE
                    | PTE_USER;
                if let Err(e) = hal.phys_write_u64(entry_addr, pte) {
                    let _ = self.rollback_tables_since(hal, arena, saved_tables);
                    return Err(e);
                }
            } else if perms.contains(VmPermissions::USER) && (pte & PTE_USER) == 0 {
                if let Err(e) = hal.phys_write_u64(entry_addr, pte | PTE_USER) {
                    let _ = self.rollback_tables_since(hal, arena, saved_tables);
                    return Err(e);
                }
            }
            table_pfn = Pfn((pte & PTE_ADDR_MASK) >> PAGE_SHIFT);
        }

        let leaf_idx = Self::level_index(vaddr, 1);
        let leaf_addr = PhysAddr(table_pfn.to_phys().0 + (leaf_idx as u64) * 8);
        let old = match hal.phys_read_u64(leaf_addr) {
            Ok(v) => v,
            Err(e) => {
                let _ = self.rollback_tables_since(hal, arena, saved_tables);
                return Err(e);
            }
        };
        if (old & PTE_PRESENT) != 0 {
            let _ = self.rollback_tables_since(hal, arena, saved_tables);
            return Err(AimaError::AlreadyMapped);
        }

        let new_pte = Self::encode_leaf_pte(pfn, perms);
        if let Err(e) = hal.phys_write_u64(leaf_addr, new_pte) {
            let _ = self.rollback_tables_since(hal, arena, saved_tables);
            return Err(e);
        }
        Ok(())
    }

    fn unmap_page(&mut self, hal: &dyn AimaHal, vaddr: VirtAddr) -> AimaResult<Option<Pfn>> {
        let Some(leaf_addr) = self.walk_to_leaf_slot(hal, vaddr)? else {
            return Ok(None);
        };
        let pte = hal.phys_read_u64(leaf_addr)?;
        if (pte & PTE_PRESENT) == 0 {
            return Ok(None);
        }
        let pfn = Pfn((pte & PTE_ADDR_MASK) >> PAGE_SHIFT);
        hal.phys_write_u64(leaf_addr, 0)?;
        Ok(Some(pfn))
    }

    fn protect_page(
        &mut self,
        hal: &dyn AimaHal,
        vaddr: VirtAddr,
        perms: VmPermissions,
    ) -> AimaResult<()> {
        if perms.is_wx_violation() {
            return Err(AimaError::WxViolation);
        }
        let leaf_addr = self
            .walk_to_leaf_slot(hal, vaddr)?
            .ok_or(AimaError::NotMapped)?;
        let old = hal.phys_read_u64(leaf_addr)?;
        if (old & PTE_PRESENT) == 0 {
            return Err(AimaError::NotMapped);
        }
        let pfn = Pfn((old & PTE_ADDR_MASK) >> PAGE_SHIFT);
        let new_pte = Self::encode_leaf_pte(pfn, perms);
        hal.phys_write_u64(leaf_addr, new_pte)
    }

    fn translate(&self, hal: &dyn AimaHal, vaddr: VirtAddr) -> AimaResult<(Pfn, VmPermissions)> {
        let leaf_addr = self
            .walk_to_leaf_slot(hal, vaddr)?
            .ok_or(AimaError::NotMapped)?;
        let pte = hal.phys_read_u64(leaf_addr)?;
        if (pte & PTE_PRESENT) == 0 {
            return Err(AimaError::NotMapped);
        }
        Ok(Self::decode_leaf_pte(pte))
    }

    fn release_all_tables(&mut self, arena: &mut AfpmArena) -> AimaResult<()> {
        while let Some((pfn, _)) = self.allocated_tables.pop() {
            let _ = arena.deallocate(pfn)?;
        }
        Ok(())
    }
}
