//! AIMA Hardware Abstraction Layer (AIMA-HAL)
//! Pure hardware mechanisms: physical memory descriptors, sparse host RAM,
//! atomic barriers, TLB shootdowns, clock, and CPU topology discovery.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{fence, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::RwLock;
use std::time::Instant;

use crate::common::{Asid, CpuId, NumaNodeId, PAGE_SHIFT, PAGE_SIZE, Pfn, PhysAddr, VirtAddr};
use crate::error::{AimaError, AimaResult};

static NEXT_HAL_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static THREAD_CPU_MAP: RefCell<HashMap<u64, u32>> = RefCell::new(HashMap::new());
}

/// Reported hardware capability vector (honestly probes host vs hardware flags).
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

/// Classification of physical memory segments returned by firmware discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PhysMemoryKind {
    Usable,
    AcpiReclaim,
    BootloaderReclaim,
    CxlMemory,
    PersistentMemory,
    AcpiNvs,
    Mmio,
    KernelImage,
    Reserved,
    BadMemory,
}

/// Raw physical region descriptor discovered from firmware/platform map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysMemoryDescriptor {
    pub base: PhysAddr,
    pub size: u64,
    pub kind: PhysMemoryKind,
    pub node_id: NumaNodeId,
}

/// CPU and NUMA hardware topology snapshot exposed by HAL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuTopologyInfo {
    pub cpu_count: usize,
    pub node_count: usize,
    pub cache_line_bytes: usize,
    pub cpu_to_node: Vec<NumaNodeId>,
    /// Optional symmetric/asymmetric node latency distance table (`node_count * node_count`).
    pub distance_matrix: Vec<u16>,
}

impl CpuTopologyInfo {
    pub fn uma_default(cpu_count: usize) -> Self {
        let cpus = cpu_count.max(1);
        Self {
            cpu_count: cpus,
            node_count: 1,
            cache_line_bytes: 64,
            cpu_to_node: vec![NumaNodeId(0); cpus],
            distance_matrix: vec![10],
        }
    }
}

/// Sparse physical RAM store supporting multi-terabyte physical address geometry
/// on a host system without allocating untouched backing memory.
#[derive(Debug)]
pub struct SparsePhysRam {
    pages: RwLock<BTreeMap<u64, Box<[AtomicU8; PAGE_SIZE]>>>,
}

impl Default for SparsePhysRam {
    fn default() -> Self {
        Self::new()
    }
}

impl SparsePhysRam {
    pub fn new() -> Self {
        Self {
            pages: RwLock::new(BTreeMap::new()),
        }
    }

    fn zero_box_page() -> Box<[AtomicU8; PAGE_SIZE]> {
        // Heap-allocated 4 KiB array of zero-initialized AtomicU8 cells.
        let mut v = Vec::with_capacity(PAGE_SIZE);
        for _ in 0..PAGE_SIZE {
            v.push(AtomicU8::new(0));
        }
        let boxed: Box<[AtomicU8]> = v.into_boxed_slice();
        boxed.try_into().ok().expect("exact PAGE_SIZE slice")
    }

    pub fn allocated_backing_frames(&self) -> usize {
        self.pages.read().map(|g| g.len()).unwrap_or(0)
    }

    pub fn read(&self, addr: PhysAddr, dst: &mut [u8]) -> AimaResult<()> {
        if dst.is_empty() {
            return Ok(());
        }
        let _end = addr.0.checked_add(dst.len() as u64).ok_or(AimaError::InvalidRange)?;
        let guard = self.pages.read().map_err(|_| AimaError::CorruptionDetected)?;
        let mut cursor = addr.0;
        let mut written = 0usize;
        while written < dst.len() {
            let pfn = cursor >> PAGE_SHIFT;
            let offset = (cursor as usize) & (PAGE_SIZE - 1);
            let chunk = (PAGE_SIZE - offset).min(dst.len() - written);
            if let Some(frame) = guard.get(&pfn) {
                for i in 0..chunk {
                    dst[written + i] = frame[offset + i].load(Ordering::Relaxed);
                }
            } else {
                dst[written..written + chunk].fill(0);
            }
            written += chunk;
            cursor += chunk as u64;
        }
        Ok(())
    }

    pub fn write(&self, addr: PhysAddr, src: &[u8]) -> AimaResult<()> {
        if src.is_empty() {
            return Ok(());
        }
        let _end = addr.0.checked_add(src.len() as u64).ok_or(AimaError::InvalidRange)?;
        // Fast concurrent path: if all destination frames already exist, mutate cells under RwLock::read().
        {
            let guard = self.pages.read().map_err(|_| AimaError::CorruptionDetected)?;
            let mut all_present = true;
            let mut scan = addr.0;
            let mut rem = src.len();
            while rem > 0 {
                let pfn = scan >> PAGE_SHIFT;
                if !guard.contains_key(&pfn) {
                    all_present = false;
                    break;
                }
                let offset = (scan as usize) & (PAGE_SIZE - 1);
                let chunk = (PAGE_SIZE - offset).min(rem);
                rem -= chunk;
                scan += chunk as u64;
            }
            if all_present {
                let mut cursor = addr.0;
                let mut read = 0usize;
                while read < src.len() {
                    let pfn = cursor >> PAGE_SHIFT;
                    let offset = (cursor as usize) & (PAGE_SIZE - 1);
                    let chunk = (PAGE_SIZE - offset).min(src.len() - read);
                    let frame = &guard[&pfn];
                    for i in 0..chunk {
                        frame[offset + i].store(src[read + i], Ordering::Relaxed);
                    }
                    read += chunk;
                    cursor += chunk as u64;
                }
                return Ok(());
            }
        }

        let mut guard = self.pages.write().map_err(|_| AimaError::CorruptionDetected)?;
        let mut cursor = addr.0;
        let mut read = 0usize;
        while read < src.len() {
            let pfn = cursor >> PAGE_SHIFT;
            let offset = (cursor as usize) & (PAGE_SIZE - 1);
            let chunk = (PAGE_SIZE - offset).min(src.len() - read);
            let frame = guard.entry(pfn).or_insert_with(Self::zero_box_page);
            for i in 0..chunk {
                frame[offset + i].store(src[read + i], Ordering::Relaxed);
            }
            read += chunk;
            cursor += chunk as u64;
        }
        Ok(())
    }

    pub fn zero_frame(&self, pfn: Pfn) -> AimaResult<()> {
        let guard = self.pages.read().map_err(|_| AimaError::CorruptionDetected)?;
        if let Some(frame) = guard.get(&pfn.0) {
            for cell in frame.iter() {
                cell.store(0, Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

/// Hardware Abstraction Layer contract required by AFPM, ANME, VMM, and MON.
pub trait AimaHal: Send + Sync {
    fn capabilities(&self) -> HalCapabilities;
    fn discover_memory(&self) -> &[PhysMemoryDescriptor];
    fn discover_topology(&self) -> &CpuTopologyInfo;
    fn current_cpu(&self) -> CpuId;
    fn clock_ns(&self) -> u64;
    fn memory_fence(&self);
    fn tlb_invalidate_page(&self, asid: Asid, vaddr: VirtAddr);
    fn tlb_shootdown_range(&self, asid: Asid, start: VirtAddr, len: u64);
    fn tlb_shootdown_count(&self) -> u64;
    fn phys_read(&self, paddr: PhysAddr, dst: &mut [u8]) -> AimaResult<()>;
    fn phys_write(&self, paddr: PhysAddr, src: &[u8]) -> AimaResult<()>;
    fn phys_zero_frame(&self, pfn: Pfn) -> AimaResult<()>;

    fn phys_read_u64(&self, paddr: PhysAddr) -> AimaResult<u64> {
        let mut buf = [0u8; 8];
        self.phys_read(paddr, &mut buf)?;
        Ok(u64::from_le_bytes(buf))
    }

    fn phys_write_u64(&self, paddr: PhysAddr, val: u64) -> AimaResult<()> {
        self.phys_write(paddr, &val.to_le_bytes())
    }

    fn disable_faults(&self) {}
}

/// Host-simulated HAL backed by `SparsePhysRam`, monotonic `Instant`, and atomic shootdowns.
#[derive(Debug)]
pub struct HostSimulatedHal {
    instance_id: u64,
    caps: HalCapabilities,
    descriptors: Vec<PhysMemoryDescriptor>,
    topology: CpuTopologyInfo,
    ram: SparsePhysRam,
    start_instant: Instant,
    tlb_shootdowns: AtomicU64,
    next_thread_cpu: AtomicU32,
}

impl HostSimulatedHal {
    pub fn new_uma(total_bytes: u64, cpu_count: usize) -> Self {
        Self {
            instance_id: NEXT_HAL_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            caps: HalCapabilities {
                hw_ctz_popcnt: false,
                acpi_srat_slit: false,
                acpi_hmat: false,
                cxl_cedt_dvsec: false,
                pmem_nfit: false,
                x86_64_pml4: true,
                x86_64_pml5: true,
            },
            descriptors: vec![PhysMemoryDescriptor {
                base: PhysAddr(0),
                size: total_bytes,
                kind: PhysMemoryKind::Usable,
                node_id: NumaNodeId(0),
            }],
            topology: CpuTopologyInfo::uma_default(cpu_count),
            ram: SparsePhysRam::new(),
            start_instant: Instant::now(),
            tlb_shootdowns: AtomicU64::new(0),
            next_thread_cpu: AtomicU32::new(0),
        }
    }

    pub fn new_numa(
        node_count: usize,
        bytes_per_node: u64,
        cpus_per_node: usize,
        caps: HalCapabilities,
    ) -> Self {
        let n = node_count.max(1);
        let cpn = cpus_per_node.max(1);
        let total_cpus = n * cpn;
        let mut descriptors = Vec::with_capacity(n);
        let mut cpu_to_node = Vec::with_capacity(total_cpus);

        for node in 0..n {
            descriptors.push(PhysMemoryDescriptor {
                base: PhysAddr((node as u64) * bytes_per_node),
                size: bytes_per_node,
                kind: PhysMemoryKind::Usable,
                node_id: NumaNodeId(node as u32),
            });
            for _ in 0..cpn {
                cpu_to_node.push(NumaNodeId(node as u32));
            }
        }

        let mut distance_matrix = vec![20u16; n * n];
        for i in 0..n {
            for j in 0..n {
                distance_matrix[i * n + j] = if i == j {
                    10
                } else {
                    let diff = i.abs_diff(j) as u16;
                    20 + diff * 10
                };
            }
        }

        Self {
            instance_id: NEXT_HAL_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            caps,
            descriptors,
            topology: CpuTopologyInfo {
                cpu_count: total_cpus,
                node_count: n,
                cache_line_bytes: 64,
                cpu_to_node,
                distance_matrix,
            },
            ram: SparsePhysRam::new(),
            start_instant: Instant::now(),
            tlb_shootdowns: AtomicU64::new(0),
            next_thread_cpu: AtomicU32::new(0),
        }
    }

    pub fn new_custom(
        caps: HalCapabilities,
        descriptors: Vec<PhysMemoryDescriptor>,
        topology: CpuTopologyInfo,
    ) -> Self {
        Self {
            instance_id: NEXT_HAL_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            caps,
            descriptors,
            topology,
            ram: SparsePhysRam::new(),
            start_instant: Instant::now(),
            tlb_shootdowns: AtomicU64::new(0),
            next_thread_cpu: AtomicU32::new(0),
        }
    }

    pub fn set_current_cpu_for_test(&self, cpu: CpuId) {
        let bounded = if self.topology.cpu_count == 0 {
            0
        } else {
            cpu.0 % (self.topology.cpu_count as u32)
        };
        THREAD_CPU_MAP.with(|m| {
            m.borrow_mut().insert(self.instance_id, bounded);
        });
    }

    pub fn backing_frames_allocated(&self) -> usize {
        self.ram.allocated_backing_frames()
    }
}

impl AimaHal for HostSimulatedHal {
    fn capabilities(&self) -> HalCapabilities {
        self.caps
    }

    fn discover_memory(&self) -> &[PhysMemoryDescriptor] {
        &self.descriptors
    }

    fn discover_topology(&self) -> &CpuTopologyInfo {
        &self.topology
    }

    fn current_cpu(&self) -> CpuId {
        let count = self.topology.cpu_count.max(1) as u32;
        let id = THREAD_CPU_MAP.with(|m| {
            let mut map = m.borrow_mut();
            if let Some(&existing) = map.get(&self.instance_id) {
                existing
            } else {
                let assigned = self.next_thread_cpu.fetch_add(1, Ordering::Relaxed) % count;
                map.insert(self.instance_id, assigned);
                assigned
            }
        });
        CpuId(id)
    }

    fn clock_ns(&self) -> u64 {
        self.start_instant.elapsed().as_nanos() as u64
    }

    fn memory_fence(&self) {
        fence(Ordering::SeqCst);
    }

    fn tlb_invalidate_page(&self, _asid: Asid, _vaddr: VirtAddr) {
        self.tlb_shootdowns.fetch_add(1, Ordering::AcqRel);
    }

    fn tlb_shootdown_range(&self, _asid: Asid, _start: VirtAddr, len: u64) {
        let pages = (len.saturating_add((PAGE_SIZE as u64) - 1) / (PAGE_SIZE as u64)).max(1);
        self.tlb_shootdowns.fetch_add(pages, Ordering::AcqRel);
    }

    fn tlb_shootdown_count(&self) -> u64 {
        self.tlb_shootdowns.load(Ordering::Acquire)
    }

    fn phys_read(&self, paddr: PhysAddr, dst: &mut [u8]) -> AimaResult<()> {
        self.ram.read(paddr, dst)
    }

    fn phys_write(&self, paddr: PhysAddr, src: &[u8]) -> AimaResult<()> {
        self.ram.write(paddr, src)
    }

    fn phys_zero_frame(&self, pfn: Pfn) -> AimaResult<()> {
        self.ram.zero_frame(pfn)
    }
}
