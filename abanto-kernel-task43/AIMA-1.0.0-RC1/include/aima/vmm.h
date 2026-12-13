/**
 * ABANTO Independent Memory Architecture (AIMA)
 * File: include/aima/vmm.h
 * Description: Virtual Memory Manager (AIMA-VMM) & x86_64 PML4/PML5 Interface
 */

#ifndef _AIMA_VMM_H
#define _AIMA_VMM_H

#include <aima/aima.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef enum {
    AIMA_VM_READ   = (1 << 0),
    AIMA_VM_WRITE  = (1 << 1),
    AIMA_VM_EXEC   = (1 << 2),
    AIMA_VM_USER   = (1 << 3),
    AIMA_VM_COW    = (1 << 4),
    AIMA_VM_GUARD  = (1 << 5),
    AIMA_VM_SHARED = (1 << 6)
} aima_vm_perms_t;

typedef enum {
    AIMA_PAGING_PML4 = 4,
    AIMA_PAGING_PML5 = 5
} aima_x86_paging_mode_t;

aima_status_t aima_vmm_map_region(aima_asid_t asid, aima_vaddr_t start, size_t size_bytes, uint16_t perms, bool guard_edges);
aima_status_t aima_vmm_unmap_region(aima_asid_t asid, aima_vaddr_t start);
aima_status_t aima_vmm_protect_region(aima_asid_t asid, aima_vaddr_t start, uint16_t perms);
aima_status_t aima_vmm_translate(aima_asid_t asid, aima_vaddr_t vaddr, aima_paddr_t *out_paddr);
aima_status_t aima_vmm_share_cow(aima_asid_t src, aima_asid_t dst, aima_vaddr_t src_start, aima_vaddr_t dst_start);

#ifdef __cplusplus
}
#endif

#endif /* _AIMA_VMM_H */
