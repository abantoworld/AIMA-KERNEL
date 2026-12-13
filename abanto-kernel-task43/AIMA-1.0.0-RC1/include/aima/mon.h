/**
 * ABANTO Independent Memory Architecture (AIMA)
 * File: include/aima/mon.h
 * Description: Monitoring, Percentiles & Memory Pressure Telemetry (AIMA-MON)
 */

#ifndef _AIMA_MON_H
#define _AIMA_MON_H

#include <aima/aima.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef enum {
    AIMA_MON_DISABLED     = 0,
    AIMA_MON_LOW_OVERHEAD = 1,
    AIMA_MON_DETAILED     = 2
} aima_mon_mode_t;

typedef enum {
    AIMA_PRESSURE_NORMAL    = 0,
    AIMA_PRESSURE_ELEVATED  = 1,
    AIMA_PRESSURE_CRITICAL  = 2,
    AIMA_PRESSURE_EXHAUSTED = 3
} aima_pressure_t;

typedef struct aima_mon_snapshot {
    uint64_t alloc_ops;
    uint64_t free_ops;
    uint64_t oom_events;
    uint64_t active_bytes;
    uint64_t peak_active_bytes;
} aima_mon_snapshot_t;

void            aima_mon_set_mode(aima_mon_mode_t mode);
aima_pressure_t aima_mon_get_pressure(void);
void            aima_mon_get_snapshot(aima_mon_snapshot_t *out);

#ifdef __cplusplus
}
#endif

#endif /* _AIMA_MON_H */
