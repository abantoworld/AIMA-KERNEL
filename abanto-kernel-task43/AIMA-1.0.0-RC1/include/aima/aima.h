/**
 * ABANTO Independent Memory Architecture (AIMA)
 * File: include/aima/aima.h
 * Description: Master Interface Contract & Core Types across all 8 AIMA Subsystems
 * Copyright (C) 2026 AIMA Project. All rights reserved.
 */

#ifndef _AIMA_MASTER_H
#define _AIMA_MASTER_H

#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Semantic Versioning */
#define AIMA_VERSION_MAJOR   1
#define AIMA_VERSION_MINOR   0
#define AIMA_VERSION_PATCH   0
#define AIMA_API_VERSION     ((AIMA_VERSION_MAJOR << 16) | (AIMA_VERSION_MINOR << 8) | AIMA_VERSION_PATCH)

/* Physical & Virtual Address Types */
typedef uint64_t aima_paddr_t;
typedef uint64_t aima_vaddr_t;
typedef uint64_t aima_pfn_t;
typedef uint32_t aima_asid_t;

/* Standard Return Codes */
typedef enum {
    AIMA_OK                    = 0,
    AIMA_ERR_INVALID_PARAM     = -1,
    AIMA_ERR_OUT_OF_MEMORY     = -2,
    AIMA_ERR_UAF_DETECTED      = -3,
    AIMA_ERR_DOUBLE_FREE       = -4,
    AIMA_ERR_CANARY_CORRUPTED  = -5,
    AIMA_ERR_NODE_UNREACHABLE  = -6,
    AIMA_ERR_ALIGNMENT_FAULT   = -7,
    AIMA_ERR_PERMISSION_DENIED = -8,
    AIMA_ERR_NOT_SUPPORTED     = -9,
    AIMA_ERR_CORRUPTION        = -10,
    AIMA_ERR_REFCOUNT_OVERFLOW = -11,
    AIMA_ERR_GUARD_VIOLATION   = -12,
    AIMA_ERR_WX_VIOLATION      = -13
} aima_status_t;

/* Subsystem Engine Identification */
typedef enum {
    AIMA_ENGINE_AFPM = 1,
    AIMA_ENGINE_AOME = 2,
    AIMA_ENGINE_ANME = 3,
    AIMA_ENGINE_VMM  = 4,
    AIMA_ENGINE_SMM  = 5,
    AIMA_ENGINE_SMP  = 6,
    AIMA_ENGINE_HAL  = 7,
    AIMA_ENGINE_MON  = 8
} aima_engine_id_t;

/* Global Architecture Subsystem Lifecycle */
aima_status_t aima_subsystem_init(void);
aima_status_t aima_subsystem_shutdown(void);
uint32_t      aima_get_api_version(void);
const char   *aima_get_version_string(void);

#ifdef __cplusplus
}
#endif

#endif /* _AIMA_MASTER_H */
