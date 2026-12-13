use crate::afpm_adapter::MemoryZone;
use crate::error::{AimaError, AimaResult};
use crate::hal_adapter::{AbantoKernelHalInfo, HalAcpiNumaSnapshot, HalCapabilities, HAL_MAX_CPUS};
use crate::smp_adapter::AimaSmpRegistry;

pub const MAX_NUMA_NODES: usize = 8;
pub const MAX_NUMA_RANGES: usize = 32;
pub const LOCAL_DISTANCE: u8 = 10;
pub const DEFAULT_REMOTE_DISTANCE: u8 = 20;
pub const UNREACHABLE_DISTANCE: u8 = 255;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AnmePolicy {
    LocalFirst = 0,
    StrictLocal = 1,
    Interleave = 2,
    BindNode = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AnmeNodeState {
    Online = 0,
    Degraded = 1,
    Offline = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NumaNodeAllocationMetrics {
    pub local_hits: u64,
    pub remote_fallbacks: u64,
    pub frees: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnmeMemRange {
    pub node_id: u8,
    pub domain_id: u32,
    pub base: u64,
    pub end: u64,
    pub hot_pluggable: bool,
    pub non_volatile: bool,
    pub valid: bool,
}

impl AnmeMemRange {
    pub const EMPTY: Self = Self {
        node_id: 0,
        domain_id: 0,
        base: 0,
        end: 0,
        hot_pluggable: false,
        non_volatile: false,
        valid: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnmeNodeDescriptor {
    pub node_id: u8,
    pub domain_id: u32,
    pub present: bool,
    pub state: AnmeNodeState,
    pub policy: AnmePolicy,
    pub cpu_mask: u64,
    pub cpu_count: u8,
    pub mem_base: u64,
    pub mem_end: u64,
    pub total_bytes: u64,
}

impl AnmeNodeDescriptor {
    pub const EMPTY: Self = Self {
        node_id: 0,
        domain_id: 0,
        present: false,
        state: AnmeNodeState::Offline,
        policy: AnmePolicy::LocalFirst,
        cpu_mask: 0,
        cpu_count: 0,
        mem_base: 0,
        mem_end: 0,
        total_bytes: 0,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnmeDiscoverySummary {
    pub node_count: usize,
    pub fallback_single_node: bool,
    pub srat_found: bool,
    pub srat_valid: bool,
    pub slit_found: bool,
    pub slit_valid: bool,
    pub overlap_count: usize,
    pub unmapped_cpus: usize,
    pub ignored_domains: usize,
    pub ignored_ranges: usize,
    pub generation: u64,
}

/// Primary ANME NUMA topology, discovery, policy, and transactional runtime coordinator.
/// Zero-initialized in `const fn new()` so static kernel state resides in `.bss`.
#[derive(Clone, Copy)]
pub struct AnmeTopologyCoordinator {
    pub initialized: bool,
    pub node_count: usize,
    pub fallback_single_node: bool,
    pub srat_valid: bool,
    pub slit_valid: bool,
    pub overlap_count: usize,
    pub ignored_domains: usize,
    pub ignored_ranges: usize,
    pub unmapped_cpus: usize,
    pub cpu_count: usize,
    pub topology_generation: u64,
    pub nodes: [AnmeNodeDescriptor; MAX_NUMA_NODES],
    pub distances: [[u8; MAX_NUMA_NODES]; MAX_NUMA_NODES],
    pub fallback_order: [[u8; MAX_NUMA_NODES]; MAX_NUMA_NODES],
    pub fallback_counts: [u8; MAX_NUMA_NODES],
    pub ranges: [AnmeMemRange; MAX_NUMA_RANGES],
    pub range_count: usize,
    pub cpu_to_node_map: [u8; HAL_MAX_CPUS],
}

impl AnmeTopologyCoordinator {
    pub const fn new() -> Self {
        Self {
            initialized: false,
            node_count: 1,
            fallback_single_node: true,
            srat_valid: false,
            slit_valid: false,
            overlap_count: 0,
            ignored_domains: 0,
            ignored_ranges: 0,
            unmapped_cpus: 0,
            cpu_count: 1,
            topology_generation: 0,
            nodes: [AnmeNodeDescriptor::EMPTY; MAX_NUMA_NODES],
            distances: [[DEFAULT_REMOTE_DISTANCE; MAX_NUMA_NODES]; MAX_NUMA_NODES],
            fallback_order: [[0u8; MAX_NUMA_NODES]; MAX_NUMA_NODES],
            fallback_counts: [0u8; MAX_NUMA_NODES],
            ranges: [AnmeMemRange::EMPTY; MAX_NUMA_RANGES],
            range_count: 0,
            cpu_to_node_map: [0; HAL_MAX_CPUS],
        }
    }

    fn reset_single_node_fallback(
        &mut self,
        cpus: usize,
        managed_ram_bytes: u64,
        smp: Option<&AimaSmpRegistry>,
    ) {
        let gen = self.topology_generation;
        *self = Self::new();
        self.initialized = true;
        self.topology_generation = gen + 1;
        let reg_cpus = cpus.clamp(1, HAL_MAX_CPUS);
        self.cpu_count = reg_cpus;
        self.node_count = 1;
        self.fallback_single_node = true;
        self.distances[0][0] = LOCAL_DISTANCE;
        let mask = if reg_cpus >= 64 {
            !0u64
        } else {
            (1u64 << reg_cpus) - 1
        };
        self.nodes[0] = AnmeNodeDescriptor {
            node_id: 0,
            domain_id: 0,
            present: true,
            state: AnmeNodeState::Online,
            policy: AnmePolicy::LocalFirst,
            cpu_mask: mask,
            cpu_count: reg_cpus as u8,
            mem_base: 0,
            mem_end: managed_ram_bytes,
            total_bytes: managed_ram_bytes,
        };
        self.ranges[0] = AnmeMemRange {
            node_id: 0,
            domain_id: 0,
            base: 0,
            end: managed_ram_bytes,
            hot_pluggable: false,
            non_volatile: false,
            valid: true,
        };
        self.range_count = 1;
        for c in 0..reg_cpus {
            self.cpu_to_node_map[c] = 0;
            if let Some(reg) = smp {
                let _ = reg.set_cpu_node(c, 0, 1);
            }
        }
        self.recompute_fallback_orders();
    }

    fn find_or_insert_domain(
        domains: &mut [u32; MAX_NUMA_NODES],
        count: &mut usize,
        ignored: &mut usize,
        dom: u32,
    ) -> Option<usize> {
        for i in 0..*count {
            if domains[i] == dom {
                return Some(i);
            }
        }
        if *count < MAX_NUMA_NODES {
            let idx = *count;
            domains[idx] = dom;
            *count += 1;
            Some(idx)
        } else {
            *ignored += 1;
            None
        }
    }

    pub fn recompute_fallback_orders(&mut self) {
        let n_cnt = self.node_count.clamp(1, MAX_NUMA_NODES);
        for pref in 0..n_cnt {
            let mut out = [0u8; MAX_NUMA_NODES];
            let cnt = order_remote_candidates(pref, n_cnt, &self.distances, &mut out);
            // Filter out Offline nodes while keeping Degraded after Online of equal distance
            let mut filtered = [0u8; MAX_NUMA_NODES];
            let mut fcnt = 0usize;
            for pass in 0..2 {
                let want_state = if pass == 0 {
                    AnmeNodeState::Online
                } else {
                    AnmeNodeState::Degraded
                };
                for k in 0..cnt {
                    let cand = out[k] as usize;
                    if cand < n_cnt
                        && self.nodes[cand].present
                        && self.nodes[cand].state == want_state
                    {
                        filtered[fcnt] = cand as u8;
                        fcnt += 1;
                    }
                }
            }
            self.fallback_order[pref] = filtered;
            self.fallback_counts[pref] = fcnt as u8;
        }
    }

    fn recompute_node_mem_bounds(&mut self, node_id: usize) {
        if node_id >= self.node_count {
            return;
        }
        let mut base = u64::MAX;
        let mut end = 0u64;
        let mut total = 0u64;
        for i in 0..self.range_count {
            let r = self.ranges[i];
            if r.valid && (r.node_id as usize) == node_id && r.end > r.base {
                if r.base < base {
                    base = r.base;
                }
                if r.end > end {
                    end = r.end;
                }
                total = total.saturating_add(r.end - r.base);
            }
        }
        if total == 0 {
            self.nodes[node_id].mem_base = 0;
            self.nodes[node_id].mem_end = 0;
            self.nodes[node_id].total_bytes = 0;
        } else {
            self.nodes[node_id].mem_base = base;
            self.nodes[node_id].mem_end = end;
            self.nodes[node_id].total_bytes = total;
        }
    }

    /// Automatically discovers, validates, and configures NUMA topology from HAL ACPI descriptors.
    pub fn discover_and_configure(
        &mut self,
        hal_snap: &HalAcpiNumaSnapshot,
        smp: Option<&AimaSmpRegistry>,
    ) -> AnmeDiscoverySummary {
        let reg_cpus = hal_snap.total_cpus.clamp(1, HAL_MAX_CPUS);
        if !hal_snap.srat_valid
            || (hal_snap.srat_cpu_count == 0 && hal_snap.srat_mem_count == 0)
        {
            self.reset_single_node_fallback(reg_cpus, hal_snap.managed_ram_bytes, smp);
            return AnmeDiscoverySummary {
                node_count: 1,
                fallback_single_node: true,
                srat_found: hal_snap.srat_present,
                srat_valid: false,
                slit_found: hal_snap.slit_present,
                slit_valid: false,
                overlap_count: 0,
                unmapped_cpus: 0,
                ignored_domains: 0,
                ignored_ranges: 0,
                generation: self.topology_generation,
            };
        }

        let mut domains = [0u32; MAX_NUMA_NODES];
        let mut dom_count = 0usize;
        let mut ignored_doms = 0usize;

        for i in 0..hal_snap.srat_cpu_count {
            Self::find_or_insert_domain(
                &mut domains,
                &mut dom_count,
                &mut ignored_doms,
                hal_snap.srat_cpus[i].proximity_domain,
            );
        }
        for i in 0..hal_snap.srat_mem_count {
            Self::find_or_insert_domain(
                &mut domains,
                &mut dom_count,
                &mut ignored_doms,
                hal_snap.srat_mems[i].proximity_domain,
            );
        }

        if dom_count == 0 {
            self.reset_single_node_fallback(reg_cpus, hal_snap.managed_ram_bytes, smp);
            return AnmeDiscoverySummary {
                node_count: 1,
                fallback_single_node: true,
                srat_found: hal_snap.srat_present,
                srat_valid: false,
                slit_found: hal_snap.slit_present,
                slit_valid: false,
                overlap_count: 0,
                unmapped_cpus: 0,
                ignored_domains: ignored_doms,
                ignored_ranges: 0,
                generation: self.topology_generation,
            };
        }

        for i in 0..dom_count {
            for j in (i + 1)..dom_count {
                if domains[j] < domains[i] {
                    domains.swap(i, j);
                }
            }
        }

        let next_gen = self.topology_generation + 1;
        *self = Self::new();
        self.initialized = true;
        self.topology_generation = next_gen;
        self.srat_valid = true;
        self.node_count = dom_count;
        self.cpu_count = reg_cpus;
        self.ignored_domains = ignored_doms;
        self.fallback_single_node = dom_count <= 1;

        for n in 0..dom_count {
            self.nodes[n] = AnmeNodeDescriptor {
                node_id: n as u8,
                domain_id: domains[n],
                present: true,
                state: AnmeNodeState::Online,
                policy: AnmePolicy::LocalFirst,
                cpu_mask: 0,
                cpu_count: 0,
                mem_base: 0,
                mem_end: 0,
                total_bytes: 0,
            };
            for m in 0..MAX_NUMA_NODES {
                self.distances[n][m] = if n == m {
                    LOCAL_DISTANCE
                } else {
                    DEFAULT_REMOTE_DISTANCE
                };
            }
        }

        // Validate & clamp overlapping SRAT memory ranges deterministically.
        for i in 0..hal_snap.srat_mem_count {
            let m = hal_snap.srat_mems[i];
            let node_id = match domains[..dom_count]
                .iter()
                .position(|&d| d == m.proximity_domain)
            {
                Some(id) => id,
                None => continue,
            };
            let mut base = m.base_addr;
            let mut end = match m.base_addr.checked_add(m.length) {
                Some(e) if e > base => e,
                _ => continue,
            };

            let mut drop_range = false;
            for k in 0..self.range_count {
                let ex = self.ranges[k];
                if !ex.valid {
                    continue;
                }
                if base < ex.end && end > ex.base {
                    self.overlap_count += 1;
                    if base >= ex.base && end <= ex.end {
                        drop_range = true;
                        break;
                    } else if base < ex.base && end <= ex.end {
                        end = ex.base;
                    } else if base >= ex.base && end > ex.end {
                        base = ex.end;
                    } else {
                        end = ex.base;
                    }
                    if end <= base {
                        drop_range = true;
                        break;
                    }
                }
            }
            if drop_range || end <= base {
                continue;
            }
            if self.range_count >= MAX_NUMA_RANGES {
                self.ignored_ranges += 1;
                continue;
            }
            self.ranges[self.range_count] = AnmeMemRange {
                node_id: node_id as u8,
                domain_id: m.proximity_domain,
                base,
                end,
                hot_pluggable: m.hot_pluggable,
                non_volatile: m.non_volatile,
                valid: true,
            };
            self.range_count += 1;

            let nd = &mut self.nodes[node_id];
            if nd.total_bytes == 0 || base < nd.mem_base {
                nd.mem_base = base;
            }
            if end > nd.mem_end {
                nd.mem_end = end;
            }
            nd.total_bytes = nd.total_bytes.saturating_add(end - base);
        }

        // Map registered CPUs via APIC IDs into proximity domains (Node 0 fallback for unmapped).
        for c in 0..reg_cpus {
            let aid = hal_snap.cpu_apic_ids[c];
            let mut assigned: Option<usize> = None;
            for i in 0..hal_snap.srat_cpu_count {
                if hal_snap.srat_cpus[i].apic_id == aid {
                    if let Some(nid) = domains[..dom_count]
                        .iter()
                        .position(|&d| d == hal_snap.srat_cpus[i].proximity_domain)
                    {
                        assigned = Some(nid);
                        break;
                    }
                }
            }
            let nid = match assigned {
                Some(id) => id,
                None => {
                    self.unmapped_cpus += 1;
                    0
                }
            };
            self.cpu_to_node_map[c] = nid as u8;
            self.nodes[nid].cpu_mask |= 1u64 << (c as u64);
            self.nodes[nid].cpu_count = self.nodes[nid].cpu_count.saturating_add(1);
            if let Some(reg) = smp {
                let _ = reg.set_cpu_node(c, nid as u8, dom_count);
            }
        }

        // Apply SLIT locality matrix indexed by actual ACPI proximity domain.
        let all_domains_in_slit = domains[..dom_count]
            .iter()
            .all(|&dom| (dom as usize) < hal_snap.slit_locality_count);
        if hal_snap.slit_valid && all_domains_in_slit {
            self.slit_valid = true;
            for i in 0..dom_count {
                let di = domains[i] as usize;
                for j in 0..dom_count {
                    let dj = domains[j] as usize;
                    let d = hal_snap.slit_matrix[di][dj];
                    self.distances[i][j] = if i == j {
                        LOCAL_DISTANCE
                    } else if d < LOCAL_DISTANCE {
                        DEFAULT_REMOTE_DISTANCE
                    } else {
                        d
                    };
                }
            }
        }

        self.recompute_fallback_orders();

        AnmeDiscoverySummary {
            node_count: self.node_count,
            fallback_single_node: self.fallback_single_node,
            srat_found: hal_snap.srat_present,
            srat_valid: self.srat_valid,
            slit_found: hal_snap.slit_present,
            slit_valid: self.slit_valid,
            overlap_count: self.overlap_count,
            unmapped_cpus: self.unmapped_cpus,
            ignored_domains: self.ignored_domains,
            ignored_ranges: self.ignored_ranges,
            generation: self.topology_generation,
        }
    }

    #[inline]
    pub fn phys_to_node(&self, phys_addr: u64) -> Option<usize> {
        for i in 0..self.range_count {
            let r = self.ranges[i];
            if r.valid && phys_addr >= r.base && phys_addr < r.end {
                return Some(r.node_id as usize);
            }
        }
        None
    }

    #[inline]
    pub fn cpu_home_node(&self, cpu_idx: usize) -> usize {
        if cpu_idx < HAL_MAX_CPUS {
            (self.cpu_to_node_map[cpu_idx] as usize).min(self.node_count.max(1) - 1)
        } else {
            0
        }
    }

    #[inline]
    pub fn node_distance(&self, src: usize, dst: usize) -> u8 {
        if src == dst {
            LOCAL_DISTANCE
        } else if src < MAX_NUMA_NODES && dst < MAX_NUMA_NODES {
            self.distances[src][dst]
        } else {
            UNREACHABLE_DISTANCE
        }
    }

    pub fn ordered_candidates(
        &self,
        preferred_node: usize,
        policy: AnmePolicy,
        interleave_cursor: u64,
        out: &mut [u8; MAX_NUMA_NODES],
    ) -> AimaResult<usize> {
        let n_cnt = self.node_count.clamp(1, MAX_NUMA_NODES);
        if preferred_node >= n_cnt || !self.nodes[preferred_node].present {
            return Err(AimaError::UnsupportedNode);
        }
        match policy {
            AnmePolicy::StrictLocal | AnmePolicy::BindNode => {
                if self.nodes[preferred_node].state == AnmeNodeState::Offline {
                    return Err(AimaError::UnsupportedNode);
                }
                out[0] = preferred_node as u8;
                Ok(1)
            }
            AnmePolicy::Interleave => {
                let start = (interleave_cursor as usize) % n_cnt;
                let mut cnt = 0usize;
                for off in 0..n_cnt {
                    let cand = (start + off) % n_cnt;
                    if self.nodes[cand].present && self.nodes[cand].state != AnmeNodeState::Offline
                    {
                        out[cnt] = cand as u8;
                        cnt += 1;
                    }
                }
                if cnt == 0 {
                    Err(AimaError::OutOfMemory)
                } else {
                    Ok(cnt)
                }
            }
            AnmePolicy::LocalFirst => {
                let mut cnt = 0usize;
                if self.nodes[preferred_node].state != AnmeNodeState::Offline {
                    out[cnt] = preferred_node as u8;
                    cnt += 1;
                }
                let fb_cnt = self.fallback_counts[preferred_node] as usize;
                for i in 0..fb_cnt {
                    out[cnt] = self.fallback_order[preferred_node][i];
                    cnt += 1;
                }
                if cnt == 0 {
                    Err(AimaError::OutOfMemory)
                } else {
                    Ok(cnt)
                }
            }
        }
    }

    pub fn set_node_policy(&mut self, node_id: usize, policy: AnmePolicy) -> AimaResult<()> {
        if node_id >= self.node_count || !self.nodes[node_id].present {
            return Err(AimaError::UnsupportedNode);
        }
        self.nodes[node_id].policy = policy;
        self.topology_generation += 1;
        Ok(())
    }

    pub fn set_node_state(&mut self, node_id: usize, state: AnmeNodeState) -> AimaResult<()> {
        if node_id >= self.node_count || !self.nodes[node_id].present {
            return Err(AimaError::UnsupportedNode);
        }
        if state == AnmeNodeState::Offline {
            let remaining_active = (0..self.node_count)
                .filter(|&i| i != node_id && self.nodes[i].present && self.nodes[i].state != AnmeNodeState::Offline)
                .count();
            if remaining_active == 0 {
                return Err(AimaError::PermissionDenied);
            }
        }
        self.nodes[node_id].state = state;
        self.recompute_fallback_orders();
        self.topology_generation += 1;
        Ok(())
    }

    pub fn update_distance(&mut self, src: usize, dst: usize, dist: u8) -> AimaResult<()> {
        if src >= self.node_count || dst >= self.node_count {
            return Err(AimaError::UnsupportedNode);
        }
        if src == dst && dist != LOCAL_DISTANCE {
            return Err(AimaError::InvalidRange);
        }
        if dist < LOCAL_DISTANCE {
            return Err(AimaError::InvalidRange);
        }
        self.distances[src][dst] = dist;
        self.recompute_fallback_orders();
        self.topology_generation += 1;
        Ok(())
    }

    /// Transactional CPU-to-node remapping updating both ANME and AIMA-SMP atomics.
    pub fn update_cpu_node_mapping(
        &mut self,
        cpu_idx: usize,
        new_node: usize,
        smp: Option<&AimaSmpRegistry>,
    ) -> AimaResult<(u8, u8)> {
        if cpu_idx >= self.cpu_count || cpu_idx >= HAL_MAX_CPUS {
            return Err(AimaError::InvalidRange);
        }
        if new_node >= self.node_count
            || !self.nodes[new_node].present
            || self.nodes[new_node].state == AnmeNodeState::Offline
        {
            return Err(AimaError::UnsupportedNode);
        }
        let old_node = self.cpu_to_node_map[cpu_idx] as usize;
        if let Some(reg) = smp {
            reg.set_cpu_node(cpu_idx, new_node as u8, self.node_count)?;
        }
        if old_node < self.node_count {
            self.nodes[old_node].cpu_mask &= !(1u64 << (cpu_idx as u64));
            self.nodes[old_node].cpu_count = (self.nodes[old_node].cpu_mask.count_ones()) as u8;
        }
        self.cpu_to_node_map[cpu_idx] = new_node as u8;
        self.nodes[new_node].cpu_mask |= 1u64 << (cpu_idx as u64);
        self.nodes[new_node].cpu_count = (self.nodes[new_node].cpu_mask.count_ones()) as u8;
        self.topology_generation += 1;
        Ok((old_node as u8, new_node as u8))
    }

    /// Transactional runtime memory range hot-add with overlap checking and rollback safety.
    pub fn hot_add_memory_range<F>(
        &mut self,
        domain_id: u32,
        base: u64,
        length: u64,
        hot_pluggable: bool,
        non_volatile: bool,
        on_commit_afpm: F,
    ) -> AimaResult<usize>
    where
        F: FnOnce(usize, u64, u64) -> AimaResult<()>,
    {
        let end = AbantoKernelHalInfo::validate_phys_range(base, length)?;
        if self.range_count >= MAX_NUMA_RANGES {
            return Err(AimaError::CapacityExceeded);
        }
        for i in 0..self.range_count {
            let r = self.ranges[i];
            if r.valid && base < r.end && end > r.base {
                return Err(AimaError::RegionOverlap);
            }
        }

        let existing_node = (0..self.node_count).find(|&n| self.nodes[n].domain_id == domain_id);
        let (target_node, allocated_new_node) = match existing_node {
            Some(n) => (n, false),
            None => {
                if self.node_count >= MAX_NUMA_NODES {
                    return Err(AimaError::CapacityExceeded);
                }
                (self.node_count, true)
            }
        };

        // Call external AFPM backing hook before committing ANME state; on error, zero mutation occurred.
        on_commit_afpm(target_node, base, end)?;

        if allocated_new_node {
            self.node_count += 1;
            self.fallback_single_node = self.node_count <= 1;
            self.nodes[target_node] = AnmeNodeDescriptor {
                node_id: target_node as u8,
                domain_id,
                present: true,
                state: AnmeNodeState::Online,
                policy: AnmePolicy::LocalFirst,
                cpu_mask: 0,
                cpu_count: 0,
                mem_base: base,
                mem_end: end,
                total_bytes: length,
            };
            for m in 0..self.node_count {
                self.distances[target_node][m] = if m == target_node {
                    LOCAL_DISTANCE
                } else {
                    DEFAULT_REMOTE_DISTANCE
                };
                self.distances[m][target_node] = if m == target_node {
                    LOCAL_DISTANCE
                } else {
                    DEFAULT_REMOTE_DISTANCE
                };
            }
        }

        self.ranges[self.range_count] = AnmeMemRange {
            node_id: target_node as u8,
            domain_id,
            base,
            end,
            hot_pluggable,
            non_volatile,
            valid: true,
        };
        self.range_count += 1;
        self.recompute_node_mem_bounds(target_node);
        self.recompute_fallback_orders();
        self.topology_generation += 1;
        Ok(target_node)
    }

    /// Transactional runtime memory range hot-remove: strictly rejects if active allocations exist.
    pub fn hot_remove_memory_range<F>(
        &mut self,
        base: u64,
        length: u64,
        check_and_offline_afpm: F,
    ) -> AimaResult<usize>
    where
        F: FnOnce(u64, u64) -> AimaResult<()>,
    {
        let end = AbantoKernelHalInfo::validate_phys_range(base, length)?;
        let mut match_idx: Option<usize> = None;
        for i in 0..self.range_count {
            let r = self.ranges[i];
            if r.valid && base >= r.base && end <= r.end {
                match_idx = Some(i);
                break;
            }
        }
        let idx = match_idx.ok_or(AimaError::InvalidRange)?;
        let owner_node = self.ranges[idx].node_id as usize;
        let orig = self.ranges[idx];
        let needs_split = base > orig.base && end < orig.end;
        if needs_split && self.range_count >= MAX_NUMA_RANGES {
            return Err(AimaError::CapacityExceeded);
        }

        // Guard: do not offline the very last remaining RAM range in the entire system.
        let mut remaining_bytes = 0u64;
        for i in 0..self.range_count {
            let r = self.ranges[i];
            if r.valid {
                remaining_bytes = remaining_bytes.saturating_add(r.end - r.base);
            }
        }
        if remaining_bytes <= length {
            return Err(AimaError::PermissionDenied);
        }

        // Verify and offline inside AFPM BEFORE mutating ANME ranges; rejection aborts cleanly.
        check_and_offline_afpm(base, end)?;

        if base == orig.base && end == orig.end {
            self.range_count -= 1;
            if idx != self.range_count {
                self.ranges[idx] = self.ranges[self.range_count];
            }
            self.ranges[self.range_count] = AnmeMemRange::EMPTY;
        } else if base == orig.base {
            self.ranges[idx].base = end;
        } else if end == orig.end {
            self.ranges[idx].end = base;
        } else {
            self.ranges[idx].end = base;
            self.ranges[self.range_count] = AnmeMemRange {
                base: end,
                end: orig.end,
                ..orig
            };
            self.range_count += 1;
        }

        self.recompute_node_mem_bounds(owner_node);
        self.recompute_fallback_orders();
        self.topology_generation += 1;
        Ok(owner_node)
    }
}

/// Orders remote candidate NUMA nodes in ascending SLIT distance order (deterministic tie-break by ID).
pub fn order_remote_candidates(
    preferred_node: usize,
    node_count: usize,
    dist_matrix: &[[u8; MAX_NUMA_NODES]; MAX_NUMA_NODES],
    out: &mut [u8; MAX_NUMA_NODES],
) -> usize {
    let n_cnt = node_count.min(MAX_NUMA_NODES);
    if n_cnt <= 1 || preferred_node >= n_cnt {
        return 0;
    }
    let mut dists = [u8::MAX; MAX_NUMA_NODES];
    let mut cnt = 0usize;
    for cand in 0..n_cnt {
        if cand != preferred_node {
            out[cnt] = cand as u8;
            dists[cnt] = dist_matrix[preferred_node][cand];
            cnt += 1;
        }
    }
    for i in 0..cnt {
        for j in (i + 1)..cnt {
            if dists[j] < dists[i] || (dists[j] == dists[i] && out[j] < out[i]) {
                dists.swap(i, j);
                out.swap(i, j);
            }
        }
    }
    cnt
}

/// Validates CXL and PMEM requests against honest HAL capability discovery.
pub const fn validate_zone_capability(caps: &HalCapabilities, zone: MemoryZone) -> AimaResult<()> {
    match zone {
        MemoryZone::CxlPool => {
            if caps.cxl_cedt_dvsec {
                Ok(())
            } else {
                Err(AimaError::UnsupportedPlatformFeature)
            }
        }
        MemoryZone::Persistent => {
            if caps.pmem_nfit {
                Ok(())
            } else {
                Err(AimaError::UnsupportedPlatformFeature)
            }
        }
        MemoryZone::Standard | MemoryZone::LowDma | MemoryZone::HighMem => Ok(()),
        MemoryZone::DeviceReserved => Err(AimaError::UnsupportedZone),
    }
}

#[inline]
pub const fn interleave_target_node(cursor: u64, node_count: usize) -> usize {
    if node_count == 0 {
        0
    } else {
        (cursor as usize) % node_count
    }
}
