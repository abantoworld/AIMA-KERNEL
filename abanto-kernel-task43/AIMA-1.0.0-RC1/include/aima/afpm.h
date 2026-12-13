/**
 * ABANTO Independent Memory Architecture (AIMA)
 * File: include/aima/afpm.h
 * Description: Abanto Frame & Page Manager (AFPM) Interface Contract
 * Copyright (C) 2026 ABANTO Project. All rights reserved.
 */

#ifndef _AIMA_AFPM_H
#define _AIMA_AFPM_H

#include <aima/aima.h>
#include <aima/hal.h>

#ifdef __cplusplus
extern "C" {
#endif

#define AFPM_PAGE_SIZE_4K     4096ULL
#define AFPM_CLUMP_SIZE_64K   65536ULL
#define AFPM_HUGE_SIZE_2M     2097152ULL
#define AFPM_GIGA_SIZE_1G     1073741824ULL

/* Memory Zones */
typedef enum {
    AFPM_ZONE_DMA      = 0, /* Low 16MB for legacy DMA */
    AFPM_ZONE_LOWMEM   = 1, /* 16MB - 4GB addressable */
    AFPM_ZONE_NORMAL   = 2, /* General system DRAM */
    AFPM_ZONE_HIGH_BW  = 3, /* High-bandwidth HBM3e tier */
    AFPM_ZONE_CXL_FAR  = 4, /* Disaggregated CXL far memory */
    AFPM_ZONE_MAX
} afpm_zone_t;

/* Allocation Flags */
typedef enum {
    AFPM_ALLOC_ZEROED      = (1 << 0),
    AFPM_ALLOC_CONTIGUOUS  = (1 << 1),
    AFPM_ALLOC_ATOMIC      = (1 << 2),
    AFPM_ALLOC_LOCAL_NODE  = (1 << 3)
} afpm_alloc_flags_t;

/* Compact 8-byte Extent Descriptor */
typedef struct afpm_extent {
    uint64_t phys_base_pfn : 40; /* Up to 4PB physical address space */
    uint64_t frame_count   : 16; /* Extent span up to 65,536 contiguous frames */
    uint64_t zone_id       : 3;  /* afpm_zone_t */
    uint64_t numa_node     : 3;  /* Home NUMA Node */
    uint64_t status_flags  : 2;  /* 00: Free, 01: Active, 10: Slab, 11: Quarantined */
} __attribute__((packed)) afpm_extent_t;

/* Core AFPM API Interface */
aima_status_t afpm_init(const aima_hal_mem_map_t *mem_map);
aima_paddr_t  afpm_alloc_frames(size_t frame_count, uint32_t flags, uint32_t numa_node);
aima_status_t afpm_free_frames(aima_paddr_t paddr, size_t frame_count);
aima_status_t afpm_get_extent_info(aima_paddr_t paddr, afpm_extent_t *out_extent);
size_t        afpm_get_free_frames_count(afpm_zone_t zone);
size_t        afpm_get_fragmentation_metric(void);

#ifdef __cplusplus
}
#endif

#endif /* _AIMA_AFPM_H */
