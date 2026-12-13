use crate::common::{PhysAddr, PAGE_SIZE};
use crate::error::{AimaError, AimaResult};

pub const HAL_MAX_CPUS: usize = 16;
pub const HAL_MAX_SRAT_CPUS: usize = 16;
pub const HAL_MAX_SRAT_MEM_RANGES: usize = 32;
pub const HAL_MAX_SLIT_LOCALITIES: usize = 8;

/// Hardware capability vector matching AIMA `HalCapabilities` semantics with zero fabrication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HalCapabilities {
    pub hw_ctz_popcnt: bool,
    pub acpi_srat_slit: bool,
    pub acpi_hmat: bool,
    pub cxl_cedt_dvsec: bool,
    pub pmem_nfit: bool,
    pub x86_64_pml4: bool,
    pub x86_64_pml5: bool,
}

impl HalCapabilities {
    pub const fn zeroed() -> Self {
        Self {
            hw_ctz_popcnt: false,
            acpi_srat_slit: false,
            acpi_hmat: false,
            cxl_cedt_dvsec: false,
            pmem_nfit: false,
            x86_64_pml4: false,
            x86_64_pml5: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum KernelMemoryRegionKind {
    Usable = 0,
    KernelImage = 1,
    Reserved = 2,
    Mmio = 3,
    AcpiReclaim = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HalPhysMemDescriptor {
    pub base: PhysAddr,
    pub length: u64,
    pub kind: KernelMemoryRegionKind,
    pub node_id: u8,
    pub non_volatile: bool,
    pub hot_pluggable: bool,
}

impl HalPhysMemDescriptor {
    pub const ZEROED: Self = Self {
        base: PhysAddr(0),
        length: 0,
        kind: KernelMemoryRegionKind::Usable,
        node_id: 0,
        non_volatile: false,
        hot_pluggable: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HalSratCpuEntry {
    pub apic_id: u32,
    pub proximity_domain: u32,
    pub is_x2apic: bool,
}

impl HalSratCpuEntry {
    pub const EMPTY: Self = Self {
        apic_id: 0,
        proximity_domain: 0,
        is_x2apic: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HalSratMemEntry {
    pub proximity_domain: u32,
    pub base_addr: u64,
    pub length: u64,
    pub hot_pluggable: bool,
    pub non_volatile: bool,
}

impl HalSratMemEntry {
    pub const EMPTY: Self = Self {
        proximity_domain: 0,
        base_addr: 0,
        length: 0,
        hot_pluggable: false,
        non_volatile: false,
    };
}

/// Hardware-validated ACPI SRAT + SLIT + MADT descriptor snapshot passed from AIMA-HAL to ANME.
#[derive(Clone, Copy)]
pub struct HalAcpiNumaSnapshot {
    pub srat_present: bool,
    pub srat_valid: bool,
    pub srat_checksum_ok: bool,
    pub slit_present: bool,
    pub slit_valid: bool,
    pub slit_checksum_ok: bool,
    pub srat_cpu_count: usize,
    pub srat_mem_count: usize,
    pub slit_locality_count: usize,
    pub total_cpus: usize,
    pub managed_ram_bytes: u64,
    pub cpu_apic_ids: [u32; HAL_MAX_CPUS],
    pub srat_cpus: [HalSratCpuEntry; HAL_MAX_SRAT_CPUS],
    pub srat_mems: [HalSratMemEntry; HAL_MAX_SRAT_MEM_RANGES],
    pub slit_matrix: [[u8; HAL_MAX_SLIT_LOCALITIES]; HAL_MAX_SLIT_LOCALITIES],
}

impl HalAcpiNumaSnapshot {
    pub const fn empty(managed_ram_bytes: u64) -> Self {
        Self {
            srat_present: false,
            srat_valid: false,
            srat_checksum_ok: false,
            slit_present: false,
            slit_valid: false,
            slit_checksum_ok: false,
            srat_cpu_count: 0,
            srat_mem_count: 0,
            slit_locality_count: 0,
            total_cpus: 1,
            managed_ram_bytes,
            cpu_apic_ids: [0; HAL_MAX_CPUS],
            srat_cpus: [HalSratCpuEntry::EMPTY; HAL_MAX_SRAT_CPUS],
            srat_mems: [HalSratMemEntry::EMPTY; HAL_MAX_SRAT_MEM_RANGES],
            slit_matrix: [[20u8; HAL_MAX_SLIT_LOCALITIES]; HAL_MAX_SLIT_LOCALITIES],
        }
    }
}

pub struct AbantoKernelHalInfo;

impl AbantoKernelHalInfo {
    /// Returns factual hardware capabilities for ABANTO-KERNEL x86_64 Long Mode.
    /// Note: BIOS/no-ACPICA platform has no AML SCI hot-plug handler (`acpi_hmat`, `cxl_cedt_dvsec`, `pmem_nfit` are false).
    pub const fn kernel_caps(acpi_srat_slit: bool) -> HalCapabilities {
        HalCapabilities {
            hw_ctz_popcnt: false,
            acpi_srat_slit,
            acpi_hmat: false,
            cxl_cedt_dvsec: false,
            pmem_nfit: false,
            x86_64_pml4: true,
            x86_64_pml5: false,
        }
    }

    #[inline]
    pub const fn phys_is_4k_aligned(addr: PhysAddr) -> bool {
        addr.is_aligned(PAGE_SIZE as u64)
    }

    #[inline]
    pub const fn validate_phys_range(base: u64, length: u64) -> AimaResult<u64> {
        if length == 0 || (base & ((PAGE_SIZE as u64) - 1)) != 0 || (length & ((PAGE_SIZE as u64) - 1)) != 0 {
            return Err(AimaError::InvalidRange);
        }
        match base.checked_add(length) {
            Some(end) if end > base => Ok(end),
            _ => Err(AimaError::InvalidRange),
        }
    }

    #[inline]
    pub fn acpi_checksum_valid(table: &[u8]) -> bool {
        if table.is_empty() {
            return false;
        }
        let mut sum: u8 = 0;
        for &b in table {
            sum = sum.wrapping_add(b);
        }
        sum == 0
    }
}
