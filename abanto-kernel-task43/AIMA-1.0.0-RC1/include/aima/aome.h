/**
 * ABANTO Independent Memory Architecture (AIMA)
 * File: include/aima/aome.h
 * Description: Abanto Object Memory Engine (AOME) Interface Contract
 * Copyright (C) 2026 ABANTO Project. All rights reserved.
 */

#ifndef _AIMA_AOME_H
#define _AIMA_AOME_H

#include <aima/aima.h>

#ifdef __cplusplus
extern "C" {
#endif

#define AOME_CANARY_MAGIC      0xABAN70_CAFE_BABEULL
#define AOME_POISON_FREE       0xDEAD_A0ME_DEAD_A0MEULL
#define AOME_MAGAZINE_CAPACITY 32

typedef struct aome_cache aome_cache_t;

typedef enum {
    AOME_FLAG_CANARY_GUARD   = (1 << 0), /* 64-bit boundary canary guard band */
    AOME_FLAG_QUARANTINE     = (1 << 1), /* Generational quarantine ring */
    AOME_FLAG_HW_MTE         = (1 << 2), /* Hardware Memory Tagging */
    AOME_FLAG_ZERO_ON_ALLOC  = (1 << 3)  /* Zero payload on allocation */
} aome_cache_flags_t;

/* Typed Object Cache Constructor */
aome_cache_t *aome_cache_create(
    const char *name,
    size_t object_size,
    size_t alignment,
    aome_cache_flags_t flags,
    void (*ctor)(void *obj),
    void (*dtor)(void *obj)
);

/* Fast-Path Lockless Magazine Allocator */
void         *aome_alloc(aome_cache_t *cache);
aima_status_t aome_free(aome_cache_t *cache, void *ptr);

/* Safety Verification & Diagnostics */
aima_status_t aome_verify_canary(aome_cache_t *cache, void *ptr);
void          aome_quarantine_flush(aome_cache_t *cache);
void          aome_cache_destroy(aome_cache_t *cache);

#ifdef __cplusplus
}
#endif

#endif /* _AIMA_AOME_H */
