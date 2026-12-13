/**
 * ABANTO Independent Memory Architecture (AIMA)
 * File: include/aima/smp.h
 * Description: SMP Synchronization & Per-CPU Isolation (AIMA-SMP)
 */

#ifndef _AIMA_SMP_H
#define _AIMA_SMP_H

#include <aima/aima.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct aima_ticket_lock {
    uint64_t next_ticket;
    uint64_t serving_ticket;
} aima_ticket_lock_t;

void     aima_smp_lock_acquire(aima_ticket_lock_t *lock);
void     aima_smp_lock_release(aima_ticket_lock_t *lock);
uint32_t aima_smp_drain_cpu_cache(uint32_t cpu_id);

#ifdef __cplusplus
}
#endif

#endif /* _AIMA_SMP_H */
