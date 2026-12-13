//! ANME — Abanto Non-Uniform Memory Engine
//! NUMA & UMA topology management, SLIT distance ordering, capability-gated
//! CXL/PMEM tiers, policy-driven node selection, and remote failover.

use crate::afpm::{AfpmAllocFlags, AfpmArena, AfpmExtent, AfpmStats, MemoryZone};
use crate::common::{CpuId, NumaNodeId, PAGE_SIZE};
use crate::error::{AimaError, AimaResult};
use crate::hal::{AimaHal, HalCapabilities, PhysMemoryDescriptor, PhysMemoryKind};

/// Memory performance/persistence tier tracked per NUMA node or zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTier {
    Hbm,
    DdrDram,
    CxlMemory,
    PersistentMemory,
}

/// Placement policy guiding physical allocation across topology domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementPolicy {
    LocalFirst,
    BindNode(NumaNodeId),
    TierPreferred(MemoryTier),
    Interleave,
}

/// Runtime health status of a NUMA node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeHealth {
    Online,
    Degraded,
    Offline,
}

/// Topology and memory summary of an ANME domain.
#[derive(Debug, Clone)]
pub struct AnmeNodeInfo {
    pub node_id: NumaNodeId,
    pub tier: MemoryTier,
    pub health: NodeHealth,
    pub local_cpus: Vec<CpuId>,
}

/// Non-uniform memory coordinator managing per-node AFPM arenas & placement policies.
#[derive(Debug)]
pub struct AnmeEngine {
    nodes: Vec<AnmeNodeInfo>,
    arenas: Vec<AfpmArena>,
    distance_matrix: Vec<u16>,
    cpu_to_node: Vec<NumaNodeId>,
    caps: HalCapabilities,
    interleave_cursor: usize,
    local_alloc_hits: u64,
    remote_fallback_hits: u64,
}

impl AnmeEngine {
    /// Initializes ANME cleanly from HAL topology and physical memory discovery.
    pub fn from_hal(hal: &dyn AimaHal) -> AimaResult<Self> {
        let caps = hal.capabilities();
        let topo = hal.discover_topology();
        let descs = hal.discover_memory();

        let node_count = topo.node_count.max(1);
        let mut nodes = Vec::with_capacity(node_count);
        let mut arenas = Vec::with_capacity(node_count);

        for n in 0..node_count {
            let nid = NumaNodeId(n as u32);
            let node_descs: Vec<PhysMemoryDescriptor> =
                descs.iter().copied().filter(|d| d.node_id == nid).collect();

            if node_descs.is_empty() {
                return Err(AimaError::UnsupportedNode);
            }

            // Determine dominant hardware memory tier for this node with honest capability check.
            let tier = if node_descs.iter().any(|d| d.kind == PhysMemoryKind::CxlMemory) {
                if !caps.cxl_cedt_dvsec {
                    return Err(AimaError::UnsupportedPlatformFeature);
                }
                MemoryTier::CxlMemory
            } else if node_descs
                .iter()
                .any(|d| d.kind == PhysMemoryKind::PersistentMemory)
            {
                if !caps.pmem_nfit {
                    return Err(AimaError::UnsupportedPlatformFeature);
                }
                MemoryTier::PersistentMemory
            } else {
                MemoryTier::DdrDram
            };

            let local_cpus: Vec<CpuId> = topo
                .cpu_to_node
                .iter()
                .enumerate()
                .filter_map(|(cpu, &mapped)| if mapped == nid { Some(CpuId(cpu as u32)) } else { None })
                .collect();

            let arena = AfpmArena::from_hal_descriptors(&node_descs, Some(nid))?;
            arenas.push(arena);
            nodes.push(AnmeNodeInfo {
                node_id: nid,
                tier,
                health: NodeHealth::Online,
                local_cpus,
            });
        }

        let mut distance_matrix = topo.distance_matrix.clone();
        if distance_matrix.len() != node_count * node_count {
            distance_matrix = vec![20u16; node_count * node_count];
            for i in 0..node_count {
                distance_matrix[i * node_count + i] = 10;
            }
        }

        Ok(Self {
            nodes,
            arenas,
            distance_matrix,
            cpu_to_node: topo.cpu_to_node.clone(),
            caps,
            interleave_cursor: 0,
            local_alloc_hits: 0,
            remote_fallback_hits: 0,
        })
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub fn is_uma(&self) -> bool {
        self.nodes.len() == 1
    }

    #[inline]
    pub fn cpu_home_node(&self, cpu: CpuId) -> NumaNodeId {
        if self.cpu_to_node.is_empty() {
            NumaNodeId(0)
        } else {
            self.cpu_to_node[(cpu.0 as usize) % self.cpu_to_node.len()]
        }
    }

    #[inline]
    pub fn distance(&self, from: NumaNodeId, to: NumaNodeId) -> u16 {
        let n = self.nodes.len();
        let a = (from.0 as usize).min(n - 1);
        let b = (to.0 as usize).min(n - 1);
        self.distance_matrix[a * n + b]
    }

    pub fn set_node_health(&mut self, node: NumaNodeId, health: NodeHealth) -> AimaResult<()> {
        let info = self
            .nodes
            .get_mut(node.0 as usize)
            .ok_or(AimaError::UnsupportedNode)?;
        info.health = health;
        Ok(())
    }

    /// Generates an ordered candidate list of NUMA nodes according to `policy` & SLIT distances.
    pub fn candidate_nodes_for(
        &mut self,
        cpu: CpuId,
        policy: PlacementPolicy,
    ) -> AimaResult<Vec<NumaNodeId>> {
        if self.is_uma() {
            return match policy {
                PlacementPolicy::BindNode(n) if n.0 != 0 => Err(AimaError::UnsupportedNode),
                PlacementPolicy::TierPreferred(MemoryTier::CxlMemory) if !self.caps.cxl_cedt_dvsec => {
                    Err(AimaError::UnsupportedPlatformFeature)
                }
                PlacementPolicy::TierPreferred(MemoryTier::PersistentMemory) if !self.caps.pmem_nfit => {
                    Err(AimaError::UnsupportedPlatformFeature)
                }
                _ => {
                    if self.nodes[0].health == NodeHealth::Offline {
                        Err(AimaError::OutOfMemory)
                    } else {
                        Ok(vec![NumaNodeId(0)])
                    }
                }
            };
        }

        let home = self.cpu_home_node(cpu);
        match policy {
            PlacementPolicy::BindNode(target) => {
                let info = self
                    .nodes
                    .get(target.0 as usize)
                    .ok_or(AimaError::UnsupportedNode)?;
                if info.health == NodeHealth::Offline {
                    return Err(AimaError::UnsupportedNode);
                }
                Ok(vec![target])
            }
            PlacementPolicy::TierPreferred(tier) => {
                if tier == MemoryTier::CxlMemory && !self.caps.cxl_cedt_dvsec {
                    return Err(AimaError::UnsupportedPlatformFeature);
                }
                if tier == MemoryTier::PersistentMemory && !self.caps.pmem_nfit {
                    return Err(AimaError::UnsupportedPlatformFeature);
                }
                let mut matching: Vec<(u16, NumaNodeId)> = self
                    .nodes
                    .iter()
                    .filter(|n| n.health != NodeHealth::Offline && n.tier == tier)
                    .map(|n| (self.distance(home, n.node_id), n.node_id))
                    .collect();
                matching.sort_by_key(|&(d, id)| (d, id.0));

                let mut fallback: Vec<(u16, NumaNodeId)> = self
                    .nodes
                    .iter()
                    .filter(|n| n.health != NodeHealth::Offline && n.tier != tier)
                    .map(|n| (self.distance(home, n.node_id), n.node_id))
                    .collect();
                fallback.sort_by_key(|&(d, id)| (d, id.0));

                matching.extend(fallback);
                if matching.is_empty() {
                    return Err(AimaError::OutOfMemory);
                }
                Ok(matching.into_iter().map(|(_, id)| id).collect())
            }
            PlacementPolicy::Interleave => {
                let n = self.nodes.len();
                let start = self.interleave_cursor % n;
                self.interleave_cursor = (self.interleave_cursor + 1) % n;
                let mut list = Vec::with_capacity(n);
                for offset in 0..n {
                    let idx = (start + offset) % n;
                    if self.nodes[idx].health != NodeHealth::Offline {
                        list.push(self.nodes[idx].node_id);
                    }
                }
                if list.is_empty() {
                    Err(AimaError::OutOfMemory)
                } else {
                    Ok(list)
                }
            }
            PlacementPolicy::LocalFirst => {
                let mut ordered: Vec<(u8, u16, NumaNodeId)> = self
                    .nodes
                    .iter()
                    .filter(|n| n.health != NodeHealth::Offline)
                    .map(|n| {
                        let penalty = if n.health == NodeHealth::Online { 0 } else { 1 };
                        (penalty, self.distance(home, n.node_id), n.node_id)
                    })
                    .collect();
                ordered.sort_by_key(|&(pen, dist, id)| (pen, dist, id.0));
                if ordered.is_empty() {
                    Err(AimaError::OutOfMemory)
                } else {
                    Ok(ordered.into_iter().map(|(_, _, id)| id).collect())
                }
            }
        }
    }

    pub fn allocate_extent(
        &mut self,
        hal: &dyn AimaHal,
        cpu: CpuId,
        frame_count: usize,
        align_frames: usize,
        zone: Option<MemoryZone>,
        flags: AfpmAllocFlags,
        policy: PlacementPolicy,
    ) -> AimaResult<AfpmExtent> {
        let candidates = self.candidate_nodes_for(cpu, policy)?;
        let home = self.cpu_home_node(cpu);

        for nid in candidates {
            let idx = nid.0 as usize;
            if let Ok(ext) =
                self.arenas[idx].allocate(frame_count, align_frames, zone, flags, Some(hal))
            {
                if nid == home {
                    self.local_alloc_hits += 1;
                } else {
                    self.remote_fallback_hits += 1;
                }
                return Ok(ext);
            }
        }
        Err(AimaError::OutOfMemory)
    }

    pub fn deallocate_extent(&mut self, extent: AfpmExtent) -> AimaResult<usize> {
        let arena = self
            .arenas
            .get_mut(extent.node_id.0 as usize)
            .ok_or(AimaError::UnsupportedNode)?;
        arena.deallocate(extent.base_pfn)
    }

    /// Migrates physical frames from an existing extent to a target NUMA node.
    pub fn migrate_extent_to_node(
        &mut self,
        hal: &dyn AimaHal,
        extent: AfpmExtent,
        target_node: NumaNodeId,
    ) -> AimaResult<AfpmExtent> {
        let target_info = self
            .nodes
            .get(target_node.0 as usize)
            .ok_or(AimaError::UnsupportedNode)?;
        if target_info.health == NodeHealth::Offline {
            return Err(AimaError::UnsupportedNode);
        }
        let dst = self.arenas[target_node.0 as usize].allocate(
            extent.frame_count,
            1,
            None,
            AfpmAllocFlags::NONE,
            Some(hal),
        )?;
        let mut buf = vec![0u8; PAGE_SIZE];
        for i in 0..extent.frame_count {
            let src_p = crate::common::Pfn(extent.base_pfn.0 + i as u64).to_phys();
            let dst_p = crate::common::Pfn(dst.base_pfn.0 + i as u64).to_phys();
            hal.phys_read(src_p, &mut buf)?;
            hal.phys_write(dst_p, &buf)?;
        }
        let _ = self.deallocate_extent(extent)?;
        Ok(dst)
    }

    pub fn arena_mut(&mut self, node: NumaNodeId) -> AimaResult<&mut AfpmArena> {
        self.arenas
            .get_mut(node.0 as usize)
            .ok_or(AimaError::UnsupportedNode)
    }

    pub fn arena(&self, node: NumaNodeId) -> AimaResult<&AfpmArena> {
        self.arenas
            .get(node.0 as usize)
            .ok_or(AimaError::UnsupportedNode)
    }

    pub fn node_stats(&self, node: NumaNodeId) -> AimaResult<AfpmStats> {
        Ok(self.arena(node)?.stats())
    }

    pub fn locality_counters(&self) -> (u64, u64) {
        (self.local_alloc_hits, self.remote_fallback_hits)
    }

    pub fn total_free_frames(&self) -> usize {
        self.arenas.iter().map(|a| a.free_frames()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hal::HostSimulatedHal;

    #[test]
    fn test_anme_numa_locality_failover_and_capability_gate() {
        let caps = HalCapabilities {
            acpi_srat_slit: true,
            cxl_cedt_dvsec: false,
            pmem_nfit: false,
            ..Default::default()
        };
        let hal = HostSimulatedHal::new_numa(4, 128 * PAGE_SIZE as u64, 2, caps);
        let mut anme = AnmeEngine::from_hal(&hal).unwrap();

        // CPU 4 belongs to Node 2 -> LocalFirst allocates from Node 2.
        let e1 = anme
            .allocate_extent(
                &hal,
                CpuId(4),
                4,
                1,
                None,
                AfpmAllocFlags::NONE,
                PlacementPolicy::LocalFirst,
            )
            .unwrap();
        assert_eq!(e1.node_id, NumaNodeId(2));

        // CXL tier must fail honestly when HAL capability is false.
        assert_eq!(
            anme.allocate_extent(
                &hal,
                CpuId(0),
                1,
                1,
                None,
                AfpmAllocFlags::NONE,
                PlacementPolicy::TierPreferred(MemoryTier::CxlMemory)
            ),
            Err(AimaError::UnsupportedPlatformFeature)
        );

        // Mark Node 2 offline -> LocalFirst for CPU 4 fails over to closest neighbor (distance 30: Node 1 or 3).
        anme.set_node_health(NumaNodeId(2), NodeHealth::Offline).unwrap();
        let e2 = anme
            .allocate_extent(
                &hal,
                CpuId(4),
                4,
                1,
                None,
                AfpmAllocFlags::NONE,
                PlacementPolicy::LocalFirst,
            )
            .unwrap();
        assert!(e2.node_id == NumaNodeId(1) || e2.node_id == NumaNodeId(3));

        anme.deallocate_extent(e1).unwrap();
        anme.deallocate_extent(e2).unwrap();
    }
}
