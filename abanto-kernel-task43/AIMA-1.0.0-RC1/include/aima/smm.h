/**
 * ABANTO Independent Memory Architecture (AIMA)
 * File: include/aima/smm.h
 * Description: Safety & Metadata Integrity Subsystem (AIMA-SMM)
 */

#ifndef _AIMA_SMM_H
#define _AIMA_SMM_H

#include <aima/aima.h>

#ifdef __cplusplus
extern "C" {
#endif

uint64_t      aima_smm_compute_canary(uint64_t salt, uint64_t addr, uint64_t class_tag, uint64_t epoch);
aima_status_t aima_smm_verify_canary(uint64_t salt, uint64_t observed, uint64_t addr, uint64_t class_tag, uint64_t epoch);
aima_status_t aima_smm_audit_integrity(void);

#ifdef __cplusplus
}
#endif

#endif /* _AIMA_SMM_H */
