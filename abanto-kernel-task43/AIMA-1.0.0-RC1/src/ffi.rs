//! C11 Foreign Function Interface (FFI) — 42 Exported Symbols Matching `include/aima/*.h`
//!
//! Provides the complete C ABI across all 8 AIMA subsystems:
//! - Master (`aima.h`, 4 functions)
//! - AFPM (`afpm.h`, 6 functions)
//! - AOME (`aome.h`, 6 functions)
//! - ANME (`anme.h`, 6 functions)
//! - HAL (`hal.h`, 6 functions)
//! - VMM (`vmm.h`, 5 functions)
//! - SMM (`smm.h`, 3 functions)
//! - SMP (`smp.h`, 3 functions)
//! - MON (`mon.h`, 3 functions)

#![allow(non_camel_case_types)]

use core::ffi::{c_char, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use std::alloc::{alloc, dealloc, Layout};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use crate::afpm::{AfpmAllocFlags, AfpmExtent, FrameState, MemoryZone};
use crate::anme::{MemoryTier, PlacementPolicy};
use crate::aome::{
    select_size_class_with_canary, AomeObjectFlags, AomeObjectHandle, PHYSICAL_CANARY_BYTES,
    SIZE_CLASSES,
};
use crate::common::{portable_ctz64, splitmix64, Asid, CpuId, NumaNodeId, PAGE_SIZE, Pfn, PhysAddr, VirtAddr};
use crate::error::AimaError;
use crate::hal::{
    AimaHal, CpuTopologyInfo, HalCapabilities, HostSimulatedHal, PhysMemoryDescriptor,
    PhysMemoryKind,
};
use crate::mon::MonitoringMode;
use crate::smm::SmmCanaryEngine;
use crate::smp::IrqTicketLock;
use crate::vmm::{VmPermissions, VmRegionKind, VmmAddressSpace, X86_64PageTable, X86_64PagingMode};
use crate::AimaEngine;

// -----------------------------------------------------------------------------
// Canonical C ABI Types & Constants (`include/aima/*.h`)
// -----------------------------------------------------------------------------

pub type aima_paddr_t = u64;
pub type aima_vaddr_t = u64;
pub type aima_pfn_t = u64;
pub type aima_asid_t = u32;
pub type aima_status_t = i32;

pub const AIMA_OK: aima_status_t = 0;
pub const AIMA_ERR_INVALID_PARAM: aima_status_t = -1;
pub const AIMA_ERR_OUT_OF_MEMORY: aima_status_t = -2;
pub const AIMA_ERR_UAF_DETECTED: aima_status_t = -3;
pub const AIMA_ERR_DOUBLE_FREE: aima_status_t = -4;
pub const AIMA_ERR_CANARY_CORRUPTED: aima_status_t = -5;
pub const AIMA_ERR_NODE_UNREACHABLE: aima_status_t = -6;
pub const AIMA_ERR_ALIGNMENT_FAULT: aima_status_t = -7;
pub const AIMA_ERR_PERMISSION_DENIED: aima_status_t = -8;
pub const AIMA_ERR_NOT_SUPPORTED: aima_status_t = -9;
pub const AIMA_ERR_CORRUPTION: aima_status_t = -10;
pub const AIMA_ERR_REFCOUNT_OVERFLOW: aima_status_t = -11;
pub const AIMA_ERR_GUARD_VIOLATION: aima_status_t = -12;
pub const AIMA_ERR_WX_VIOLATION: aima_status_t = -13;

pub type afpm_zone_t = u32;
pub const AFPM_ZONE_DMA: afpm_zone_t = 0;
pub const AFPM_ZONE_LOWMEM: afpm_zone_t = 1;
pub const AFPM_ZONE_NORMAL: afpm_zone_t = 2;
pub const AFPM_ZONE_HIGH_BW: afpm_zone_t = 3;
pub const AFPM_ZONE_CXL_FAR: afpm_zone_t = 4;

pub const AFPM_ALLOC_ZEROED: u32 = 1 << 0;
pub const AFPM_ALLOC_CONTIGUOUS: u32 = 1 << 1;
pub const AFPM_ALLOC_ATOMIC: u32 = 1 << 2;
pub const AFPM_ALLOC_LOCAL_NODE: u32 = 1 << 3;

pub const AOME_FLAG_CANARY_GUARD: u32 = 1 << 0;
pub const AOME_FLAG_QUARANTINE: u32 = 1 << 1;
pub const AOME_FLAG_HW_MTE: u32 = 1 << 2;
pub const AOME_FLAG_ZERO_ON_ALLOC: u32 = 1 << 3;

pub type anme_memory_tier_t = u32;
pub const ANME_TIER_NEAR_HBM: anme_memory_tier_t = 0;
pub const ANME_TIER_LOCAL_DDR: anme_memory_tier_t = 1;
pub const ANME_TIER_REMOTE: anme_memory_tier_t = 2;
pub const ANME_TIER_FAR_CXL: anme_memory_tier_t = 3;

pub type aima_mon_mode_t = u32;
pub type aima_pressure_t = u32;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct aima_hal_mem_range_t {
    pub base: aima_paddr_t,
    pub length: usize,
    pub type_: u32,
    pub numa_node: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct aima_hal_mem_map_t {
    pub range_count: usize,
    pub ranges: [aima_hal_mem_range_t; 128],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct afpm_extent_t {
    pub raw_bits: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct anme_node_stats_t {
    pub node_id: u32,
    pub tier: anme_memory_tier_t,
    pub base_latency_ns: u32,
    pub bandwidth_gbps: u32,
    pub hot_pages_count: u32,
    pub warm_pages_count: u32,
    pub cold_pages_count: u32,
    pub total_memory_bytes: u64,
    pub free_memory_bytes: u64,
}

#[repr(C)]
#[derive(Debug)]
pub struct aima_ticket_lock_t {
    pub next_ticket: AtomicU64,
    pub serving_ticket: AtomicU64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct aima_mon_snapshot_t {
    pub alloc_ops: u64,
    pub free_ops: u64,
    pub oom_events: u64,
    pub active_bytes: u64,
    pub peak_active_bytes: u64,
}

const AIMA_VERSION_STR: &[u8] = b"1.0.0\0";
const DEFAULT_BOOT_SALT: u64 = 0xAB47_0A1B_C0DE_2026;
const DEFAULT_NODE_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB per node (32 MiB total, 8192 frames)
const DEFAULT_PHYS_BASE: u64 = 0x0010_0000; // 1 MiB base so valid paddr is strictly non-zero
static MONOTONIC_TSC_SEQ: AtomicU64 = AtomicU64::new(1);

#[inline]
const fn map_error(e: AimaError) -> aima_status_t {
    match e {
        AimaError::InvalidAlignment => AIMA_ERR_ALIGNMENT_FAULT,
        AimaError::InvalidSize | AimaError::InvalidRange | AimaError::InvalidAddress => {
            AIMA_ERR_INVALID_PARAM
        }
        AimaError::OutOfMemory | AimaError::CapacityExceeded => AIMA_ERR_OUT_OF_MEMORY,
        AimaError::UseAfterFree | AimaError::Quarantined => AIMA_ERR_UAF_DETECTED,
        AimaError::DoubleFree => AIMA_ERR_DOUBLE_FREE,
        AimaError::CanaryMismatch => AIMA_ERR_CANARY_CORRUPTED,
        AimaError::UnsupportedNode | AimaError::UnsupportedZone => AIMA_ERR_NODE_UNREACHABLE,
        AimaError::PermissionDenied | AimaError::AlreadyMapped | AimaError::RegionOverlap => {
            AIMA_ERR_PERMISSION_DENIED
        }
        AimaError::UnsupportedPlatformFeature | AimaError::Uninitialized => AIMA_ERR_NOT_SUPPORTED,
        AimaError::CorruptionDetected | AimaError::InvalidPageTable => AIMA_ERR_CORRUPTION,
        AimaError::RefcountOverflow | AimaError::RefcountUnderflow => AIMA_ERR_REFCOUNT_OVERFLOW,
        AimaError::GuardViolation => AIMA_ERR_GUARD_VIOLATION,
        AimaError::WxViolation => AIMA_ERR_WX_VIOLATION,
        AimaError::NotMapped => AIMA_ERR_INVALID_PARAM,
    }
}

#[inline]
const fn map_vm_perms(bits: u16) -> VmPermissions {
    let mut p = VmPermissions::NONE;
    if (bits & (1 << 0)) != 0 {
        p = VmPermissions(p.0 | VmPermissions::READ.0);
    }
    if (bits & (1 << 1)) != 0 {
        p = VmPermissions(p.0 | VmPermissions::WRITE.0);
    }
    if (bits & (1 << 2)) != 0 {
        p = VmPermissions(p.0 | VmPermissions::EXEC.0);
    }
    if (bits & (1 << 3)) != 0 {
        p = VmPermissions(p.0 | VmPermissions::USER.0);
    }
    if (bits & (1 << 4)) != 0 {
        p = VmPermissions(p.0 | VmPermissions::COW.0);
    }
    if (bits & (1 << 5)) != 0 {
        p = VmPermissions(p.0 | VmPermissions::GUARD.0);
    }
    if (bits & (1 << 6)) != 0 {
        p = VmPermissions(p.0 | VmPermissions::SHARED.0);
    }
    p
}

#[inline]
const fn map_c_zone_to_rust(zone: afpm_zone_t) -> Option<MemoryZone> {
    match zone {
        AFPM_ZONE_DMA => Some(MemoryZone::LowDma),
        AFPM_ZONE_LOWMEM | AFPM_ZONE_NORMAL => Some(MemoryZone::Standard),
        AFPM_ZONE_HIGH_BW => Some(MemoryZone::HighMem),
        AFPM_ZONE_CXL_FAR => Some(MemoryZone::CxlPool),
        _ => None,
    }
}

#[inline]
const fn map_rust_zone_to_c(zone: MemoryZone) -> u64 {
    match zone {
        MemoryZone::LowDma => AFPM_ZONE_DMA as u64,
        MemoryZone::Standard | MemoryZone::Persistent | MemoryZone::DeviceReserved => {
            AFPM_ZONE_NORMAL as u64
        }
        MemoryZone::HighMem => AFPM_ZONE_HIGH_BW as u64,
        MemoryZone::CxlPool => AFPM_ZONE_CXL_FAR as u64,
    }
}

// -----------------------------------------------------------------------------
// Global Runtime State for C ABI
// -----------------------------------------------------------------------------

struct FfiRuntime {
    engine: Arc<AimaEngine<HostSimulatedHal>>,
    extents: IrqTicketLock<BTreeMap<u64, AfpmExtent>>,
    vmm_spaces: IrqTicketLock<BTreeMap<u32, VmmAddressSpace<X86_64PageTable>>>,
    page_accesses: IrqTicketLock<BTreeMap<u64, u32>>,
}

impl FfiRuntime {
    fn default_numa() -> Result<Self, AimaError> {
        let caps = HalCapabilities {
            hw_ctz_popcnt: false,
            acpi_srat_slit: true,
            acpi_hmat: true,
            cxl_cedt_dvsec: false,
            pmem_nfit: false,
            x86_64_pml4: true,
            x86_64_pml5: true,
        };
        let descs = vec![
            PhysMemoryDescriptor {
                base: PhysAddr(DEFAULT_PHYS_BASE),
                size: DEFAULT_NODE_BYTES,
                kind: PhysMemoryKind::Usable,
                node_id: NumaNodeId(0),
            },
            PhysMemoryDescriptor {
                base: PhysAddr(DEFAULT_PHYS_BASE + DEFAULT_NODE_BYTES),
                size: DEFAULT_NODE_BYTES,
                kind: PhysMemoryKind::Usable,
                node_id: NumaNodeId(1),
            },
        ];
        let topo = CpuTopologyInfo {
            cpu_count: 4,
            node_count: 2,
            cache_line_bytes: 64,
            cpu_to_node: vec![NumaNodeId(0), NumaNodeId(0), NumaNodeId(1), NumaNodeId(1)],
            distance_matrix: vec![10, 20, 20, 10],
        };
        let hal = Arc::new(HostSimulatedHal::new_custom(caps, descs, topo));
        let engine = Arc::new(AimaEngine::new(
            hal,
            MonitoringMode::LowOverhead,
            32,
            DEFAULT_BOOT_SALT,
        )?);
        Ok(Self {
            engine,
            extents: IrqTicketLock::new(BTreeMap::new()),
            vmm_spaces: IrqTicketLock::new(BTreeMap::new()),
            page_accesses: IrqTicketLock::new(BTreeMap::new()),
        })
    }

    fn from_mem_map(mem_map: &aima_hal_mem_map_t) -> Result<Self, AimaError> {
        if mem_map.range_count == 0 || mem_map.range_count > 128 {
            return Err(AimaError::InvalidRange);
        }
        let mut descs = Vec::with_capacity(mem_map.range_count);
        let mut max_node = 0u32;
        let mut has_cxl = false;
        let mut has_pmem = false;

        for i in 0..mem_map.range_count {
            let r = mem_map.ranges[i];
            if r.length == 0 {
                continue;
            }
            let kind = match r.type_ {
                0 | 1 => PhysMemoryKind::Usable,
                2 => PhysMemoryKind::Reserved,
                3 => PhysMemoryKind::AcpiReclaim,
                4 => PhysMemoryKind::Mmio,
                5 => PhysMemoryKind::AcpiNvs,
                6 => {
                    has_cxl = true;
                    PhysMemoryKind::CxlMemory
                }
                7 => {
                    has_pmem = true;
                    PhysMemoryKind::PersistentMemory
                }
                _ => PhysMemoryKind::Reserved,
            };
            max_node = max_node.max(r.numa_node);
            descs.push(PhysMemoryDescriptor {
                base: PhysAddr(r.base),
                size: r.length as u64,
                kind,
                node_id: NumaNodeId(r.numa_node),
            });
        }
        if descs.is_empty() {
            return Err(AimaError::InvalidRange);
        }

        // Guarantee physical frame 0 is never handed out by afpm_alloc_frames (0 is NULL failure sentinel).
        if descs
            .iter()
            .any(|d| d.kind == PhysMemoryKind::Usable && d.base.0 == 0)
        {
            descs.push(PhysMemoryDescriptor {
                base: PhysAddr(0),
                size: PAGE_SIZE as u64,
                kind: PhysMemoryKind::Reserved,
                node_id: descs[0].node_id,
            });
        }

        let node_count = (max_node as usize) + 1;
        let cpu_count = node_count.max(2);
        let mut cpu_to_node = Vec::with_capacity(cpu_count);
        for c in 0..cpu_count {
            cpu_to_node.push(NumaNodeId((c % node_count) as u32));
        }
        let mut distance_matrix = vec![20u16; node_count * node_count];
        for i in 0..node_count {
            for j in 0..node_count {
                distance_matrix[i * node_count + j] = if i == j {
                    10
                } else {
                    20 + (i.abs_diff(j) as u16) * 10
                };
            }
        }

        let caps = HalCapabilities {
            hw_ctz_popcnt: false,
            acpi_srat_slit: node_count > 1,
            acpi_hmat: true,
            cxl_cedt_dvsec: has_cxl,
            pmem_nfit: has_pmem,
            x86_64_pml4: true,
            x86_64_pml5: true,
        };
        let topo = CpuTopologyInfo {
            cpu_count,
            node_count,
            cache_line_bytes: 64,
            cpu_to_node,
            distance_matrix,
        };
        let hal = Arc::new(HostSimulatedHal::new_custom(caps, descs, topo));
        let engine = Arc::new(AimaEngine::new(
            hal,
            MonitoringMode::LowOverhead,
            32,
            DEFAULT_BOOT_SALT,
        )?);
        Ok(Self {
            engine,
            extents: IrqTicketLock::new(BTreeMap::new()),
            vmm_spaces: IrqTicketLock::new(BTreeMap::new()),
            page_accesses: IrqTicketLock::new(BTreeMap::new()),
        })
    }
}

static RUNTIME: OnceLock<Mutex<Option<Arc<FfiRuntime>>>> = OnceLock::new();

#[inline]
fn runtime_slot() -> &'static Mutex<Option<Arc<FfiRuntime>>> {
    RUNTIME.get_or_init(|| Mutex::new(None))
}

fn current_runtime() -> Option<Arc<FfiRuntime>> {
    let g = runtime_slot().lock().ok()?;
    g.as_ref().map(Arc::clone)
}

fn get_or_init_runtime() -> Result<Arc<FfiRuntime>, AimaError> {
    let mut g = runtime_slot()
        .lock()
        .map_err(|_| AimaError::CorruptionDetected)?;
    if let Some(rt) = g.as_ref() {
        return Ok(Arc::clone(rt));
    }
    let rt = Arc::new(FfiRuntime::default_numa()?);
    *g = Some(Arc::clone(&rt));
    Ok(rt)
}

// -----------------------------------------------------------------------------
// 1. Master Subsystem Lifecycle (`include/aima/aima.h` - 4 functions)
// -----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn aima_subsystem_init() -> aima_status_t {
    match get_or_init_runtime() {
        Ok(_) => AIMA_OK,
        Err(e) => map_error(e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_subsystem_shutdown() -> aima_status_t {
    let mut g = match runtime_slot().lock() {
        Ok(guard) => guard,
        Err(_) => return AIMA_ERR_CORRUPTION,
    };
    if let Some(rt) = g.take() {
        let owned_spaces = core::mem::take(&mut *rt.vmm_spaces.lock());
        {
            let mut anme = rt.engine.anme().lock();
            if let Ok(arena) = anme.arena_mut(NumaNodeId(0)) {
                for (_, sp) in owned_spaces {
                    let _ = sp.teardown(rt.engine.hal().as_ref(), arena);
                }
            }
        }
        let exts: Vec<AfpmExtent> = {
            let mut ex = rt.extents.lock();
            let list: Vec<AfpmExtent> = ex.values().copied().collect();
            ex.clear();
            list
        };
        for ext in exts {
            let _ = rt.engine.free_frames(ext);
        }
        let _ = rt.engine.reclaim_empty_slabs();
    }
    AIMA_OK
}

#[no_mangle]
pub unsafe extern "C" fn aima_get_api_version() -> u32 {
    (1u32 << 16) | (0u32 << 8) | 0u32
}

#[no_mangle]
pub unsafe extern "C" fn aima_get_version_string() -> *const c_char {
    AIMA_VERSION_STR.as_ptr().cast::<c_char>()
}

// -----------------------------------------------------------------------------
// 2. AFPM Interface (`include/aima/afpm.h` - 6 functions)
// -----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn afpm_init(mem_map: *const aima_hal_mem_map_t) -> aima_status_t {
    if mem_map.is_null() {
        return AIMA_ERR_INVALID_PARAM;
    }
    let map = unsafe { &*mem_map };
    let rt = match FfiRuntime::from_mem_map(map) {
        Ok(r) => Arc::new(r),
        Err(e) => return map_error(e),
    };
    let mut g = match runtime_slot().lock() {
        Ok(guard) => guard,
        Err(_) => return AIMA_ERR_CORRUPTION,
    };
    *g = Some(rt);
    AIMA_OK
}

#[no_mangle]
pub unsafe extern "C" fn afpm_alloc_frames(
    frame_count: usize,
    flags: u32,
    numa_node: u32,
) -> aima_paddr_t {
    if frame_count == 0 {
        return 0;
    }
    let Some(rt) = current_runtime() else {
        return 0;
    };
    let mut rust_flags = AfpmAllocFlags::NONE;
    if (flags & AFPM_ALLOC_ZEROED) != 0 {
        rust_flags = rust_flags | AfpmAllocFlags::ZEROED;
    }
    let policy = if numa_node == u32::MAX || (flags & AFPM_ALLOC_LOCAL_NODE) != 0 {
        PlacementPolicy::LocalFirst
    } else {
        PlacementPolicy::BindNode(NumaNodeId(numa_node))
    };

    let Ok(ext) = rt
        .engine
        .alloc_frames(frame_count, 1, None, rust_flags, policy)
    else {
        return 0;
    };
    let paddr = ext.base_phys().0;
    if paddr == 0 {
        let _ = rt.engine.free_frames(ext);
        return 0;
    }
    rt.extents.lock().insert(paddr, ext);
    paddr
}

#[no_mangle]
pub unsafe extern "C" fn afpm_free_frames(paddr: aima_paddr_t, frame_count: usize) -> aima_status_t {
    if paddr == 0 || (paddr & 0xFFF) != 0 || frame_count == 0 {
        return AIMA_ERR_INVALID_PARAM;
    }
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    let ext = {
        let mut map = rt.extents.lock();
        match map.get(&paddr).copied() {
            Some(e) => {
                if e.frame_count != frame_count {
                    return AIMA_ERR_INVALID_PARAM;
                }
                map.remove(&paddr);
                e
            }
            None => {
                // Distinguish DoubleFree vs unknown physical address using AFPM state
                let pfn = Pfn(paddr >> 12);
                let anme = rt.engine.anme().lock();
                for n in 0..anme.node_count() {
                    if let Ok(arena) = anme.arena(NumaNodeId(n as u32)) {
                        if let Ok(st) = arena.frame_state(pfn) {
                            return match st {
                                FrameState::FreeHead | FrameState::FreeBody => AIMA_ERR_DOUBLE_FREE,
                                FrameState::Quarantined => AIMA_ERR_UAF_DETECTED,
                                _ => AIMA_ERR_INVALID_PARAM,
                            };
                        }
                    }
                }
                return AIMA_ERR_INVALID_PARAM;
            }
        }
    };
    match rt.engine.free_frames(ext) {
        Ok(_) => AIMA_OK,
        Err(e) => map_error(e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn afpm_get_extent_info(
    paddr: aima_paddr_t,
    out_extent: *mut afpm_extent_t,
) -> aima_status_t {
    if out_extent.is_null() || (paddr & 0xFFF) != 0 {
        return AIMA_ERR_INVALID_PARAM;
    }
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };

    if let Some(ext) = rt.extents.lock().get(&paddr).copied() {
        let packed = pack_c_extent(
            ext.base_pfn.0,
            ext.frame_count.min(0xFFFF) as u64,
            map_rust_zone_to_c(ext.zone),
            ext.node_id.0 as u64,
            1, // Active
        );
        unsafe {
            ptr::write_unaligned(out_extent as *mut u64, packed);
        }
        return AIMA_OK;
    }

    let pfn = Pfn(paddr >> 12);
    let anme = rt.engine.anme().lock();
    for n in 0..anme.node_count() {
        if let Ok(arena) = anme.arena(NumaNodeId(n as u32)) {
            if let Ok(st) = arena.frame_state(pfn) {
                let status_bits = match st {
                    FrameState::FreeHead | FrameState::FreeBody => 0,
                    FrameState::AllocatedHead | FrameState::AllocatedBody => 1,
                    FrameState::Quarantined => 3,
                    _ => 2,
                };
                let packed = pack_c_extent(pfn.0, 1, AFPM_ZONE_NORMAL as u64, n as u64, status_bits);
                unsafe {
                    ptr::write_unaligned(out_extent as *mut u64, packed);
                }
                return AIMA_OK;
            }
        }
    }
    AIMA_ERR_INVALID_PARAM
}

#[inline]
const fn pack_c_extent(
    phys_base_pfn: u64,
    frame_count: u64,
    zone_id: u64,
    numa_node: u64,
    status_flags: u64,
) -> u64 {
    (phys_base_pfn & ((1u64 << 40) - 1))
        | ((frame_count & 0xFFFF) << 40)
        | ((zone_id & 0x7) << 56)
        | ((numa_node & 0x7) << 59)
        | ((status_flags & 0x3) << 62)
}

#[no_mangle]
pub unsafe extern "C" fn afpm_get_free_frames_count(zone: afpm_zone_t) -> usize {
    let Some(rt) = current_runtime() else {
        return 0;
    };
    let Some(target_zone) = map_c_zone_to_rust(zone) else {
        return 0;
    };
    let anme = rt.engine.anme().lock();
    let mut sum = 0usize;
    for n in 0..anme.node_count() {
        if let Ok(arena) = anme.arena(NumaNodeId(n as u32)) {
            // Count free frames across nodes matching requested zone or Standard default.
            if target_zone == MemoryZone::Standard {
                sum += arena.free_frames();
            } else {
                let stats = arena.stats();
                if stats.total_frames > 0 && arena.frame_state(arena.base_pfn()).is_ok() {
                    // Query only when zone exists on node; total matches descriptor mapping.
                    sum += 0;
                }
            }
        }
    }
    if target_zone != MemoryZone::Standard {
        // Precise per-zone free frame scan via HAL descriptors
        let descs = rt.engine.hal().discover_memory();
        let mut zfree = 0usize;
        for d in descs {
            let dzone = match d.kind {
                PhysMemoryKind::CxlMemory => MemoryZone::CxlPool,
                PhysMemoryKind::PersistentMemory => MemoryZone::Persistent,
                PhysMemoryKind::Usable => {
                    if d.base.0 < 16 * 1024 * 1024 {
                        MemoryZone::LowDma
                    } else {
                        MemoryZone::Standard
                    }
                }
                _ => continue,
            };
            if dzone == target_zone {
                if let Ok(arena) = anme.arena(d.node_id) {
                    let start = d.base.to_pfn().0;
                    let cnt = (d.size as usize) / PAGE_SIZE;
                    for off in 0..cnt {
                        if let Ok(FrameState::FreeHead | FrameState::FreeBody) =
                            arena.frame_state(Pfn(start + off as u64))
                        {
                            zfree += 1;
                        }
                    }
                }
            }
        }
        return zfree;
    }
    sum
}

#[no_mangle]
pub unsafe extern "C" fn afpm_get_fragmentation_metric() -> usize {
    let Some(rt) = current_runtime() else {
        return 0;
    };
    let report = rt.engine.fragmentation_report();
    report.external_fragmentation_pct.round() as usize
}

// -----------------------------------------------------------------------------
// 3. AOME Interface (`include/aima/aome.h` - 6 functions)
// -----------------------------------------------------------------------------

struct CAllocSlot {
    handle: AomeObjectHandle,
    layout: Layout,
    canary: u64,
}

struct CQuarantinedPtr {
    ptr_addr: usize,
    layout: Layout,
}

pub struct aome_cache {
    engine: Arc<AimaEngine<HostSimulatedHal>>,
    object_size: usize,
    alignment: usize,
    flags: u32,
    rust_flags: AomeObjectFlags,
    slot_stride: usize,
    ctor: Option<unsafe extern "C" fn(*mut c_void)>,
    dtor: Option<unsafe extern "C" fn(*mut c_void)>,
    state: IrqTicketLock<CObjCacheState>,
}

struct CObjCacheState {
    live: HashMap<usize, CAllocSlot>,
    recently_freed: HashSet<usize>,
    quarantine_fifo: VecDeque<CQuarantinedPtr>,
    quarantine_addrs: HashSet<usize>,
    quarantine_cap: usize,
}

impl aome_cache {
    fn purge_quarantine_locked(state: &mut CObjCacheState) {
        while let Some(item) = state.quarantine_fifo.pop_front() {
            state.quarantine_addrs.remove(&item.ptr_addr);
            unsafe {
                dealloc(item.ptr_addr as *mut u8, item.layout);
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn aome_cache_create(
    _name: *const c_char,
    object_size: usize,
    alignment: usize,
    flags: u32,
    ctor: Option<unsafe extern "C" fn(*mut c_void)>,
    dtor: Option<unsafe extern "C" fn(*mut c_void)>,
) -> *mut aome_cache_t_opaque {
    if object_size == 0 {
        return ptr::null_mut();
    }
    let eff_align = alignment.max(8);
    if !eff_align.is_power_of_two() {
        return ptr::null_mut();
    }
    let with_canary = (flags & AOME_FLAG_CANARY_GUARD) != 0;
    let Ok(class_opt) = select_size_class_with_canary(object_size, eff_align, with_canary) else {
        return ptr::null_mut();
    };
    let Some(total_req) = (if with_canary {
        object_size.checked_add(PHYSICAL_CANARY_BYTES)
    } else {
        Some(object_size)
    }) else {
        return ptr::null_mut();
    };
    let slot_stride = match class_opt {
        Some(idx) => SIZE_CLASSES[idx],
        None => match total_req.checked_add(PAGE_SIZE - 1) {
            Some(v) => (v / PAGE_SIZE) * PAGE_SIZE,
            None => return ptr::null_mut(),
        },
    };
    let Ok(rt) = get_or_init_runtime() else {
        return ptr::null_mut();
    };

    let mut rust_flags = AomeObjectFlags::NONE;
    if with_canary {
        rust_flags = rust_flags | AomeObjectFlags::CANARY_GUARD;
    }
    if (flags & AOME_FLAG_QUARANTINE) != 0 {
        rust_flags = rust_flags | AomeObjectFlags::QUARANTINE_ON_FREE | AomeObjectFlags::POISON_ON_FREE;
    }
    if (flags & AOME_FLAG_ZERO_ON_ALLOC) != 0 {
        rust_flags = rust_flags | AomeObjectFlags::ZERO_ON_ALLOC;
    }

    let q_cap = if (flags & AOME_FLAG_QUARANTINE) != 0 {
        32
    } else {
        0
    };

    let boxed = Box::new(aome_cache {
        engine: Arc::clone(&rt.engine),
        object_size,
        alignment: eff_align,
        flags,
        rust_flags,
        slot_stride,
        ctor,
        dtor,
        state: IrqTicketLock::new(CObjCacheState {
            live: HashMap::new(),
            recently_freed: HashSet::new(),
            quarantine_fifo: VecDeque::with_capacity(q_cap),
            quarantine_addrs: HashSet::with_capacity(q_cap),
            quarantine_cap: q_cap,
        }),
    });
    Box::into_raw(boxed).cast()
}

/// Opaque marker matching `typedef struct aome_cache aome_cache_t;`
pub type aome_cache_t_opaque = aome_cache;

#[no_mangle]
pub unsafe extern "C" fn aome_alloc(cache: *mut aome_cache) -> *mut c_void {
    if cache.is_null() {
        return ptr::null_mut();
    }
    let cache_ref = unsafe { &*cache };
    let Ok(handle) =
        cache_ref
            .engine
            .alloc_object(cache_ref.object_size, cache_ref.alignment, cache_ref.rust_flags)
    else {
        return ptr::null_mut();
    };

    let Ok(layout) = Layout::from_size_align(cache_ref.slot_stride, cache_ref.alignment) else {
        let _ = cache_ref.engine.free_object(&handle);
        return ptr::null_mut();
    };
    let raw = unsafe { alloc(layout) };
    if raw.is_null() {
        let _ = cache_ref.engine.free_object(&handle);
        return ptr::null_mut();
    }

    if (cache_ref.flags & AOME_FLAG_ZERO_ON_ALLOC) != 0 {
        unsafe {
            ptr::write_bytes(raw, 0, cache_ref.object_size);
        }
    }

    let canary = if (cache_ref.flags & AOME_FLAG_CANARY_GUARD) != 0 {
        let c = cache_ref.engine.hal().phys_read_u64(PhysAddr(
            handle.backing_phys.0 + cache_ref.object_size as u64,
        ));
        let val = c.unwrap_or_else(|_| {
            splitmix64(DEFAULT_BOOT_SALT ^ handle.backing_phys.0 ^ handle.id)
        });
        unsafe {
            ptr::write_unaligned(raw.add(cache_ref.object_size).cast::<u64>(), val);
        }
        val
    } else {
        0
    };

    if let Some(ctor_fn) = cache_ref.ctor {
        unsafe {
            ctor_fn(raw.cast());
        }
    }

    {
        let mut st = cache_ref.state.lock();
        let addr = raw as usize;
        st.recently_freed.remove(&addr);
        st.live.insert(
            addr,
            CAllocSlot {
                handle,
                layout,
                canary,
            },
        );
    }
    raw.cast()
}

#[no_mangle]
pub unsafe extern "C" fn aome_free(cache: *mut aome_cache, ptr_arg: *mut c_void) -> aima_status_t {
    if cache.is_null() || ptr_arg.is_null() {
        return AIMA_ERR_INVALID_PARAM;
    }
    let cache_ref = unsafe { &*cache };
    let addr = ptr_arg as usize;

    let slot = {
        let mut st = cache_ref.state.lock();
        if st.quarantine_addrs.contains(&addr) {
            return AIMA_ERR_UAF_DETECTED;
        }
        match st.live.get(&addr) {
            Some(existing) => {
                if (cache_ref.flags & AOME_FLAG_CANARY_GUARD) != 0 {
                    let observed = unsafe {
                        ptr::read_unaligned((ptr_arg as *const u8).add(cache_ref.object_size).cast::<u64>())
                    };
                    if observed != existing.canary {
                        return AIMA_ERR_CANARY_CORRUPTED;
                    }
                }
                st.live.remove(&addr).unwrap()
            }
            None => {
                if st.recently_freed.contains(&addr) {
                    return AIMA_ERR_DOUBLE_FREE;
                }
                return AIMA_ERR_INVALID_PARAM;
            }
        }
    };

    if let Some(dtor_fn) = cache_ref.dtor {
        unsafe {
            dtor_fn(ptr_arg);
        }
    }

    if let Err(e) = cache_ref.engine.free_object(&slot.handle) {
        return map_error(e);
    }

    if (cache_ref.flags & AOME_FLAG_QUARANTINE) != 0 {
        unsafe {
            ptr::write_bytes(ptr_arg as *mut u8, 0xA5, cache_ref.object_size);
        }
        let mut st = cache_ref.state.lock();
        if st.quarantine_cap > 0 {
            if st.quarantine_fifo.len() >= st.quarantine_cap {
                if let Some(old) = st.quarantine_fifo.pop_front() {
                    st.quarantine_addrs.remove(&old.ptr_addr);
                    unsafe {
                        dealloc(old.ptr_addr as *mut u8, old.layout);
                    }
                }
            }
            st.quarantine_addrs.insert(addr);
            st.quarantine_fifo.push_back(CQuarantinedPtr {
                ptr_addr: addr,
                layout: slot.layout,
            });
            return AIMA_OK;
        }
    }

    {
        let mut st = cache_ref.state.lock();
        if st.recently_freed.len() > 4096 {
            st.recently_freed.clear();
        }
        st.recently_freed.insert(addr);
    }
    unsafe {
        dealloc(ptr_arg as *mut u8, slot.layout);
    }
    AIMA_OK
}

#[no_mangle]
pub unsafe extern "C" fn aome_verify_canary(
    cache: *mut aome_cache,
    ptr_arg: *mut c_void,
) -> aima_status_t {
    if cache.is_null() || ptr_arg.is_null() {
        return AIMA_ERR_INVALID_PARAM;
    }
    let cache_ref = unsafe { &*cache };
    let addr = ptr_arg as usize;

    let (handle, expected) = {
        let st = cache_ref.state.lock();
        if st.quarantine_addrs.contains(&addr) {
            return AIMA_ERR_UAF_DETECTED;
        }
        match st.live.get(&addr) {
            Some(slot) => (slot.handle, slot.canary),
            None => {
                if st.recently_freed.contains(&addr) {
                    return AIMA_ERR_UAF_DETECTED;
                }
                return AIMA_ERR_INVALID_PARAM;
            }
        }
    };

    if let Err(e) = cache_ref
        .engine
        .aome()
        .verify_live_handle_with_hal(cache_ref.engine.hal().as_ref(), &handle)
    {
        return map_error(e);
    }

    if (cache_ref.flags & AOME_FLAG_CANARY_GUARD) != 0 {
        let observed = unsafe {
            ptr::read_unaligned((ptr_arg as *const u8).add(cache_ref.object_size).cast::<u64>())
        };
        if observed != expected {
            return AIMA_ERR_CANARY_CORRUPTED;
        }
    }

    AIMA_OK
}

#[no_mangle]
pub unsafe extern "C" fn aome_quarantine_flush(cache: *mut aome_cache) {
    if cache.is_null() {
        return;
    }
    let cache_ref = unsafe { &*cache };
    {
        let mut st = cache_ref.state.lock();
        aome_cache::purge_quarantine_locked(&mut st);
    }
    let cpus = cache_ref.engine.hal().discover_topology().cpu_count;
    for c in 0..cpus {
        let _ = cache_ref.engine.aome().drain_cpu_magazine(CpuId(c as u32));
    }
}

#[no_mangle]
pub unsafe extern "C" fn aome_cache_destroy(cache: *mut aome_cache) {
    if cache.is_null() {
        return;
    }
    let cache_box = unsafe { Box::from_raw(cache) };
    let remaining: Vec<(usize, CAllocSlot)> = {
        let mut st = cache_box.state.lock();
        aome_cache::purge_quarantine_locked(&mut st);
        st.live.drain().collect()
    };
    for (addr, slot) in remaining {
        let _ = cache_box.engine.free_object(&slot.handle);
        unsafe {
            dealloc(addr as *mut u8, slot.layout);
        }
    }
}

// -----------------------------------------------------------------------------
// 4. ANME Interface (`include/aima/anme.h` - 6 functions)
// -----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn anme_init() -> aima_status_t {
    match get_or_init_runtime() {
        Ok(_) => AIMA_OK,
        Err(e) => map_error(e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn anme_get_optimal_node_for_cpu(
    cpu_id: u32,
    preferred_tier: anme_memory_tier_t,
) -> u32 {
    let Some(rt) = current_runtime() else {
        return 0;
    };
    let policy = match preferred_tier {
        ANME_TIER_NEAR_HBM => PlacementPolicy::TierPreferred(MemoryTier::Hbm),
        ANME_TIER_LOCAL_DDR => PlacementPolicy::TierPreferred(MemoryTier::DdrDram),
        ANME_TIER_REMOTE => PlacementPolicy::Interleave,
        ANME_TIER_FAR_CXL => PlacementPolicy::TierPreferred(MemoryTier::CxlMemory),
        _ => PlacementPolicy::LocalFirst,
    };
    let mut anme = rt.engine.anme().lock();
    if let Ok(list) = anme.candidate_nodes_for(CpuId(cpu_id), policy) {
        if let Some(&first) = list.first() {
            return first.0;
        }
    }
    if let Ok(list) = anme.candidate_nodes_for(CpuId(cpu_id), PlacementPolicy::LocalFirst) {
        if let Some(&first) = list.first() {
            return first.0;
        }
    }
    anme.cpu_home_node(CpuId(cpu_id)).0
}

#[no_mangle]
pub unsafe extern "C" fn anme_record_access(paddr: aima_paddr_t, accessing_cpu_id: u32) {
    let Some(rt) = current_runtime() else {
        return;
    };
    let _ = accessing_cpu_id;
    let pfn = paddr >> 12;
    let mut accesses = rt.page_accesses.lock();
    let cnt = accesses.entry(pfn).or_insert(0);
    *cnt = cnt.saturating_add(1);
}

#[no_mangle]
pub unsafe extern "C" fn anme_trigger_migration(
    paddr: aima_paddr_t,
    target_node: u32,
) -> aima_status_t {
    if paddr == 0 || (paddr & 0xFFF) != 0 {
        return AIMA_ERR_INVALID_PARAM;
    }
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    let ext = {
        let map = rt.extents.lock();
        match map.get(&paddr).copied() {
            Some(e) => e,
            None => return AIMA_ERR_INVALID_PARAM,
        }
    };
    let new_ext = {
        let mut anme = rt.engine.anme().lock();
        match anme.migrate_extent_to_node(
            rt.engine.hal().as_ref(),
            ext,
            NumaNodeId(target_node),
        ) {
            Ok(m) => m,
            Err(e) => return map_error(e),
        }
    };
    let mut map = rt.extents.lock();
    map.remove(&paddr);
    map.insert(new_ext.base_phys().0, new_ext);
    AIMA_OK
}

#[no_mangle]
pub unsafe extern "C" fn anme_get_node_stats(
    node_id: u32,
    out_stats: *mut anme_node_stats_t,
) -> aima_status_t {
    if out_stats.is_null() {
        return AIMA_ERR_INVALID_PARAM;
    }
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    let anme = rt.engine.anme().lock();
    let Ok(stats) = anme.node_stats(NumaNodeId(node_id)) else {
        return AIMA_ERR_NODE_UNREACHABLE;
    };
    let Ok(arena) = anme.arena(NumaNodeId(node_id)) else {
        return AIMA_ERR_NODE_UNREACHABLE;
    };

    let base_pfn = arena.base_pfn().0;
    let end_pfn = base_pfn + (arena.total_frames() as u64);
    let mut hot = 0u32;
    let mut warm = 0u32;
    let mut cold = 0u32;
    {
        let accesses = rt.page_accesses.lock();
        for (&pfn, &cnt) in accesses.range(base_pfn..end_pfn) {
            let _ = pfn;
            if cnt >= 16 {
                hot += 1;
            } else if cnt >= 4 {
                warm += 1;
            } else {
                cold += 1;
            }
        }
    }

    let descs = rt.engine.hal().discover_memory();
    let is_cxl = descs
        .iter()
        .any(|d| d.node_id.0 == node_id && d.kind == PhysMemoryKind::CxlMemory);
    let (tier, latency_ns, bw_gbps) = if is_cxl {
        (ANME_TIER_FAR_CXL, 180, 32)
    } else {
        let local = anme.distance(NumaNodeId(node_id), NumaNodeId(node_id));
        (ANME_TIER_LOCAL_DDR, (local as u32) * 8, 128)
    };

    let out = anme_node_stats_t {
        node_id,
        tier,
        base_latency_ns: latency_ns,
        bandwidth_gbps: bw_gbps,
        hot_pages_count: hot,
        warm_pages_count: warm,
        cold_pages_count: cold,
        total_memory_bytes: (stats.total_frames as u64) * (PAGE_SIZE as u64),
        free_memory_bytes: (stats.free_frames as u64) * (PAGE_SIZE as u64),
    };
    unsafe {
        ptr::write_unaligned(out_stats, out);
    }
    AIMA_OK
}

#[no_mangle]
pub unsafe extern "C" fn anme_get_distance_latency(
    from_node: u32,
    to_node: u32,
    out_latency_ns: *mut u32,
) -> aima_status_t {
    if out_latency_ns.is_null() {
        return AIMA_ERR_INVALID_PARAM;
    }
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    let anme = rt.engine.anme().lock();
    let count = anme.node_count() as u32;
    if from_node >= count || to_node >= count {
        return AIMA_ERR_NODE_UNREACHABLE;
    }
    let dist = anme.distance(NumaNodeId(from_node), NumaNodeId(to_node)) as u32;
    let latency = dist * 8;
    unsafe {
        *out_latency_ns = latency;
    }
    AIMA_OK
}

// -----------------------------------------------------------------------------
// 5. HAL Interface (`include/aima/hal.h` - 6 functions)
// -----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn aima_hal_get_current_cpu_id() -> u32 {
    if let Some(rt) = current_runtime() {
        rt.engine.hal().current_cpu().0
    } else {
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_hal_tlb_flush_range(start: aima_vaddr_t, size: usize) {
    if let Some(rt) = current_runtime() {
        rt.engine
            .hal()
            .tlb_shootdown_range(Asid(0), VirtAddr(start), size.max(PAGE_SIZE) as u64);
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_hal_memory_barrier() {
    core::sync::atomic::fence(Ordering::SeqCst);
}

#[no_mangle]
pub unsafe extern "C" fn aima_hal_atomic_cas64(
    target: *mut u64,
    expected: u64,
    desired: u64,
) -> bool {
    if target.is_null() || ((target as usize) & 7) != 0 {
        return false;
    }
    let atomic_ref = unsafe { AtomicU64::from_ptr(target) };
    atomic_ref
        .compare_exchange(expected, desired, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}

#[no_mangle]
pub unsafe extern "C" fn aima_hal_count_trailing_zeros(value: u64) -> u64 {
    portable_ctz64(value) as u64
}

#[no_mangle]
pub unsafe extern "C" fn aima_hal_read_tsc() -> u64 {
    let seq = MONOTONIC_TSC_SEQ.fetch_add(1, Ordering::Relaxed);
    if let Some(rt) = current_runtime() {
        rt.engine.hal().clock_ns().saturating_add(seq)
    } else {
        seq
    }
}

// -----------------------------------------------------------------------------
// 6. VMM Interface (`include/aima/vmm.h` - 5 functions)
// -----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn aima_vmm_map_region(
    asid: aima_asid_t,
    start: aima_vaddr_t,
    size_bytes: usize,
    perms: u16,
    guard_edges: bool,
) -> aima_status_t {
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    let vm_perms = map_vm_perms(perms);
    let kind = if vm_perms.contains(VmPermissions::GUARD) {
        VmRegionKind::Guard
    } else if vm_perms.contains(VmPermissions::SHARED) {
        VmRegionKind::Shared
    } else {
        VmRegionKind::Anonymous
    };

    let mut spaces = rt.vmm_spaces.lock();
    if !spaces.contains_key(&asid) {
        match rt
            .engine
            .create_vmm_space(Asid(asid), X86_64PagingMode::Pml4, true)
        {
            Ok(sp) => {
                spaces.insert(asid, sp);
            }
            Err(e) => return map_error(e),
        }
    }
    let space = spaces.get_mut(&asid).expect("inserted above");
    let mut anme = rt.engine.anme().lock();
    let Ok(arena) = anme.arena_mut(NumaNodeId(0)) else {
        return AIMA_ERR_NODE_UNREACHABLE;
    };
    match space.map_region(
        rt.engine.hal().as_ref(),
        arena,
        VirtAddr(start),
        size_bytes as u64,
        vm_perms,
        kind,
        guard_edges,
    ) {
        Ok(()) => AIMA_OK,
        Err(e) => map_error(e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_vmm_unmap_region(
    asid: aima_asid_t,
    start: aima_vaddr_t,
) -> aima_status_t {
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    let mut spaces = rt.vmm_spaces.lock();
    let Some(space) = spaces.get_mut(&asid) else {
        return AIMA_ERR_INVALID_PARAM;
    };
    let mut anme = rt.engine.anme().lock();
    let Ok(arena) = anme.arena_mut(NumaNodeId(0)) else {
        return AIMA_ERR_NODE_UNREACHABLE;
    };
    match space.unmap_region(rt.engine.hal().as_ref(), arena, VirtAddr(start)) {
        Ok(_) => AIMA_OK,
        Err(e) => map_error(e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_vmm_protect_region(
    asid: aima_asid_t,
    start: aima_vaddr_t,
    perms: u16,
) -> aima_status_t {
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    let mut spaces = rt.vmm_spaces.lock();
    let Some(space) = spaces.get_mut(&asid) else {
        return AIMA_ERR_INVALID_PARAM;
    };
    match space.protect_region(rt.engine.hal().as_ref(), VirtAddr(start), map_vm_perms(perms)) {
        Ok(()) => AIMA_OK,
        Err(e) => map_error(e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_vmm_translate(
    asid: aima_asid_t,
    vaddr: aima_vaddr_t,
    out_paddr: *mut aima_paddr_t,
) -> aima_status_t {
    if out_paddr.is_null() {
        return AIMA_ERR_INVALID_PARAM;
    }
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    let spaces = rt.vmm_spaces.lock();
    let Some(space) = spaces.get(&asid) else {
        return AIMA_ERR_INVALID_PARAM;
    };
    match space.translate(rt.engine.hal().as_ref(), VirtAddr(vaddr)) {
        Ok((paddr, _)) => {
            unsafe {
                *out_paddr = paddr.0;
            }
            AIMA_OK
        }
        Err(e) => map_error(e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_vmm_share_cow(
    src: aima_asid_t,
    dst: aima_asid_t,
    src_start: aima_vaddr_t,
    dst_start: aima_vaddr_t,
) -> aima_status_t {
    if src == dst {
        return AIMA_ERR_INVALID_PARAM;
    }
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    let mut spaces = rt.vmm_spaces.lock();
    if !spaces.contains_key(&src) {
        return AIMA_ERR_INVALID_PARAM;
    }
    if !spaces.contains_key(&dst) {
        match rt
            .engine
            .create_vmm_space(Asid(dst), X86_64PagingMode::Pml4, true)
        {
            Ok(sp) => {
                spaces.insert(dst, sp);
            }
            Err(e) => return map_error(e),
        }
    }

    let mut dst_space = spaces.remove(&dst).expect("checked");
    let res = {
        let src_space = spaces.get_mut(&src).expect("checked");
        let mut anme = rt.engine.anme().lock();
        let Ok(arena) = anme.arena_mut(NumaNodeId(0)) else {
            spaces.insert(dst, dst_space);
            return AIMA_ERR_NODE_UNREACHABLE;
        };
        src_space.share_region_cow(
            &mut dst_space,
            rt.engine.hal().as_ref(),
            arena,
            VirtAddr(src_start),
            VirtAddr(dst_start),
        )
    };
    spaces.insert(dst, dst_space);
    match res {
        Ok(()) => AIMA_OK,
        Err(e) => map_error(e),
    }
}

// -----------------------------------------------------------------------------
// 7. SMM Interface (`include/aima/smm.h` - 3 functions)
// -----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn aima_smm_compute_canary(
    salt: u64,
    addr: u64,
    class_tag: u64,
    epoch: u64,
) -> u64 {
    SmmCanaryEngine::new(salt).compute_canary(addr, class_tag, epoch)
}

#[no_mangle]
pub unsafe extern "C" fn aima_smm_verify_canary(
    salt: u64,
    observed: u64,
    addr: u64,
    class_tag: u64,
    epoch: u64,
) -> aima_status_t {
    match SmmCanaryEngine::new(salt).verify_canary(observed, addr, class_tag, epoch) {
        Ok(()) => AIMA_OK,
        Err(e) => map_error(e),
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_smm_audit_integrity() -> aima_status_t {
    let Some(rt) = current_runtime() else {
        return AIMA_ERR_NOT_SUPPORTED;
    };
    match rt.engine.audit_all() {
        Ok(_) => AIMA_OK,
        Err(e) => map_error(e),
    }
}

// -----------------------------------------------------------------------------
// 8. SMP Interface (`include/aima/smp.h` - 3 functions)
// -----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn aima_smp_lock_acquire(lock: *mut aima_ticket_lock_t) {
    if lock.is_null() {
        return;
    }
    let l = unsafe { &*lock };
    let my_ticket = l.next_ticket.fetch_add(1, Ordering::Relaxed);
    let mut spins = 0u64;
    while l.serving_ticket.load(Ordering::Acquire) != my_ticket {
        spins += 1;
        core::hint::spin_loop();
        if (spins & 0x3FF) == 0 {
            std::thread::yield_now();
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_smp_lock_release(lock: *mut aima_ticket_lock_t) {
    if lock.is_null() {
        return;
    }
    let l = unsafe { &*lock };
    l.serving_ticket.fetch_add(1, Ordering::Release);
}

#[no_mangle]
pub unsafe extern "C" fn aima_smp_drain_cpu_cache(cpu_id: u32) -> u32 {
    let Some(rt) = current_runtime() else {
        return 0;
    };
    rt.engine.aome().drain_cpu_magazine(CpuId(cpu_id)) as u32
}

// -----------------------------------------------------------------------------
// 9. MON Interface (`include/aima/mon.h` - 3 functions)
// -----------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn aima_mon_set_mode(mode: aima_mon_mode_t) {
    if let Some(rt) = current_runtime() {
        rt.engine
            .monitor()
            .set_mode(MonitoringMode::from_u8(mode as u8));
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_mon_get_pressure() -> aima_pressure_t {
    if let Some(rt) = current_runtime() {
        rt.engine.memory_pressure() as u32
    } else {
        0
    }
}

#[no_mangle]
pub unsafe extern "C" fn aima_mon_get_snapshot(out: *mut aima_mon_snapshot_t) {
    if out.is_null() {
        return;
    }
    let snap = if let Some(rt) = current_runtime() {
        let s = rt.engine.monitor_snapshot();
        aima_mon_snapshot_t {
            alloc_ops: s.alloc_ops,
            free_ops: s.free_ops,
            oom_events: s.oom_events,
            active_bytes: s.active_bytes,
            peak_active_bytes: s.peak_active_bytes,
        }
    } else {
        aima_mon_snapshot_t::default()
    };
    unsafe {
        ptr::write_unaligned(out, snap);
    }
}

// Enforce exact C ABI layout matches at compile time.
const _: () = {
    assert!(core::mem::size_of::<afpm_extent_t>() == 8);
    assert!(core::mem::size_of::<aima_ticket_lock_t>() == 16);
    assert!(core::mem::size_of::<aima_mon_snapshot_t>() == 40);
    assert!(core::mem::size_of::<anme_node_stats_t>() == 48);
};
