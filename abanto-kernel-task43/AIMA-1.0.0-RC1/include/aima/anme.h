/**
 * ABANTO Independent Memory Architecture (AIMA)
 * File: include/aima/anme.h
 * Description: Abanto Non-uniform Memory Engine (ANME) Interface Contract
 * Copyright (C) 2026 ABANTO Project. All rights reserved.
 */

#ifndef _AIMA_ANME_H
#define _AIMA_ANME_H

#include <aima/aima.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ANME_MAX_NUMA_NODES 16

typedef enum {
    ANME_TIER_NEAR_HBM  = 0, /* Ultra-high bandwidth (400GB/s+) */
    ANME_TIER_LOCAL_DDR = 1, /* Direct socket DRAM */
    ANME_TIER_REMOTE    = 2, /* Cross-socket UPI / Infinity Fabric */
    ANME_TIER_FAR_CXL   = 3  /* Disaggregated CXL far memory */
} anme_memory_tier_t;

typedef struct anme_node_stats {
    uint32_t node_id;
    anme_memory_tier_t tier;
    uint32_t base_latency_ns;
    uint32_t bandwidth_gbps;
    uint32_t hot_pages_count;
    uint32_t warm_pages_count;
    uint32_t cold_pages_count;
    uint64_t total_memory_bytes;
    uint64_t free_memory_bytes;
} anme_node_stats_t;

/* Core ANME Topology & Orchestration API */
aima_status_t anme_init(void);
uint32_t      anme_get_optimal_node_for_cpu(uint32_t cpu_id, anme_memory_tier_t preferred_tier);
void          anme_record_access(aima_paddr_t paddr, uint32_t accessing_cpu_id);
aima_status_t anme_trigger_migration(aima_paddr_t paddr, uint32_t target_node);
aima_status_t anme_get_node_stats(uint32_t node_id, anme_node_stats_t *out_stats);
aima_status_t anme_get_distance_latency(uint32_t from_node, uint32_t to_node, uint32_t *out_latency_ns);

#ifdef __cplusplus
}
#endif

#endif /* _AIMA_ANME_H */
