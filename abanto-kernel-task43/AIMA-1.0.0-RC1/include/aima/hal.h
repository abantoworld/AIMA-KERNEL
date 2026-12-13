/**
 * ABANTO Independent Memory Architecture (AIMA)
 * File: include/aima/hal.h
 * Description: Hardware Abstraction Layer (HAL) Contract
 * Copyright (C) 2026 ABANTO Project. All rights reserved.
 */

#ifndef _AIMA_HAL_H
#define _AIMA_HAL_H

#include <aima/aima.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct aima_hal_mem_range {
    aima_paddr_t base;
    size_t       length;
    uint32_t     type;      /* Usable RAM, Reserved, ACPI, MMIO */
    uint32_t     numa_node;
} aima_hal_mem_range_t;

typedef struct aima_hal_mem_map {
    size_t               range_count;
    aima_hal_mem_range_t ranges[128];
} aima_hal_mem_map_t;

/* HAL Hardware Functions */
uint32_t aima_hal_get_current_cpu_id(void);
void     aima_hal_tlb_flush_range(aima_vaddr_t start, size_t size);
void     aima_hal_memory_barrier(void);
bool     aima_hal_atomic_cas64(volatile uint64_t *target, uint64_t expected, uint64_t desired);
uint64_t aima_hal_count_trailing_zeros(uint64_t value);
uint64_t aima_hal_read_tsc(void);

#ifdef __cplusplus
}
#endif

#endif /* _AIMA_HAL_H */
