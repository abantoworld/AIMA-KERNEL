/**
 * AIMA C11 ABI Interoperability & Runtime Verification Suite
 * Exercises all 42 exported symbols declared across include/aima/ headers.
 */

#include <aima/aima.h>
#include <aima/afpm.h>
#include <aima/aome.h>
#include <aima/anme.h>
#include <aima/hal.h>
#include <aima/vmm.h>
#include <aima/smm.h>
#include <aima/smp.h>
#include <aima/mon.h>

#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <stdint.h>

static int g_ctor_calls = 0;
static int g_dtor_calls = 0;

struct test_obj {
    uint64_t magic;
    uint32_t payload[6];
};

static void obj_ctor(void *ptr) {
    struct test_obj *o = (struct test_obj *)ptr;
    o->magic = 0xCAFE1234ABCD5678ULL;
    g_ctor_calls++;
}

static void obj_dtor(void *ptr) {
    struct test_obj *o = (struct test_obj *)ptr;
    assert(o->magic == 0xCAFE1234ABCD5678ULL);
    g_dtor_calls++;
}

int main(void) {
    printf("[C ABI] Verifying struct ABI sizes...\n");
    assert(sizeof(afpm_extent_t) == 8);
    assert(sizeof(aima_ticket_lock_t) == 16);
    assert(sizeof(aima_mon_snapshot_t) == 40);
    assert(sizeof(anme_node_stats_t) == 48);

    /* 1. Master lifecycle */
    assert(aima_get_api_version() == AIMA_API_VERSION);
    assert(strcmp(aima_get_version_string(), "1.0.0") == 0);
    assert(aima_subsystem_init() == AIMA_OK);
    assert(anme_init() == AIMA_OK);

    /* 2. MON mode & snapshot */
    aima_mon_set_mode(AIMA_MON_DETAILED);
    assert(aima_mon_get_pressure() == AIMA_PRESSURE_NORMAL);

    /* 3. HAL primitives */
    uint32_t cpu = aima_hal_get_current_cpu_id();
    assert(cpu < 64);
    aima_hal_tlb_flush_range(0x10000000ULL, 8192);
    aima_hal_memory_barrier();
    uint64_t cas_word = 42;
    assert(aima_hal_atomic_cas64(&cas_word, 42, 99) == true);
    assert(cas_word == 99);
    assert(aima_hal_atomic_cas64(&cas_word, 42, 100) == false);
    assert(aima_hal_count_trailing_zeros(0x0010ULL) == 4);
    assert(aima_hal_count_trailing_zeros(0ULL) == 64);
    uint64_t tsc1 = aima_hal_read_tsc();
    uint64_t tsc2 = aima_hal_read_tsc();
    assert(tsc2 > tsc1);

    /* 4. AFPM custom map init + alloc/free + bitfield extent inspection */
    aima_hal_mem_map_t map;
    memset(&map, 0, sizeof(map));
    map.range_count = 2;
    map.ranges[0].base = 0x100000ULL;
    map.ranges[0].length = 4 * 1024 * 1024;
    map.ranges[0].type = 1; /* Usable */
    map.ranges[0].numa_node = 0;
    map.ranges[1].base = 0x500000ULL;
    map.ranges[1].length = 4 * 1024 * 1024;
    map.ranges[1].type = 1; /* Usable */
    map.ranges[1].numa_node = 1;
    assert(afpm_init(&map) == AIMA_OK);
    aima_mon_set_mode(AIMA_MON_DETAILED);

    size_t free_before = afpm_get_free_frames_count(AFPM_ZONE_NORMAL);
    assert(free_before == 2048);

    aima_paddr_t p_ext = afpm_alloc_frames(4, AFPM_ALLOC_ZEROED, 0);
    assert(p_ext != 0);
    afpm_extent_t ext_info;
    assert(afpm_get_extent_info(p_ext, &ext_info) == AIMA_OK);
    assert(ext_info.phys_base_pfn == (p_ext >> 12));
    assert(ext_info.frame_count == 4);
    assert(ext_info.numa_node == 0);
    assert(ext_info.status_flags == 1);

    /* 5. ANME optimal node, access heat, migration, latency, node stats */
    uint32_t opt_node = anme_get_optimal_node_for_cpu(cpu, ANME_TIER_LOCAL_DDR);
    assert(opt_node <= 1);
    for (int i = 0; i < 20; i++) {
        anme_record_access(p_ext, cpu);
    }
    anme_node_stats_t nstats;
    assert(anme_get_node_stats(0, &nstats) == AIMA_OK);
    assert(nstats.node_id == 0);
    assert(nstats.hot_pages_count >= 1);
    assert(nstats.total_memory_bytes == 4ULL * 1024 * 1024);

    uint32_t lat_local = 0, lat_remote = 0;
    assert(anme_get_distance_latency(0, 0, &lat_local) == AIMA_OK);
    assert(anme_get_distance_latency(0, 1, &lat_remote) == AIMA_OK);
    assert(lat_remote > lat_local);

    assert(anme_trigger_migration(p_ext, 1) == AIMA_OK);
    anme_node_stats_t n1_after;
    assert(anme_get_node_stats(1, &n1_after) == AIMA_OK);
    assert(n1_after.free_memory_bytes <= 4ULL * 1024 * 1024 - 4 * 4096);
    assert(afpm_free_frames(0x500000ULL, 4) == AIMA_OK);
    /* Re-verify clean free by allocating and freeing on Node 1 directly */
    aima_paddr_t n1_ext = afpm_alloc_frames(2, 0, 1);
    assert(n1_ext != 0);
    assert(afpm_free_frames(n1_ext, 2) == AIMA_OK);
    assert(afpm_free_frames(n1_ext, 2) == AIMA_ERR_DOUBLE_FREE);

    /* 6. AOME cache create, ctor/dtor, physical boundary canary overwrite detection, quarantine */
    aome_cache_t *cache = aome_cache_create(
        "test_obj_cache",
        sizeof(struct test_obj),
        16,
        AOME_FLAG_CANARY_GUARD | AOME_FLAG_QUARANTINE | AOME_FLAG_ZERO_ON_ALLOC,
        obj_ctor,
        obj_dtor
    );
    assert(cache != NULL);

    struct test_obj *o1 = (struct test_obj *)aome_alloc(cache);
    assert(o1 != NULL);
    assert(((uintptr_t)o1 & 15) == 0);
    assert(g_ctor_calls == 1);
    assert(aome_verify_canary(cache, o1) == AIMA_OK);
    assert(aome_free(cache, o1) == AIMA_OK);
    assert(g_dtor_calls == 1);
    assert(aome_free(cache, o1) == AIMA_ERR_UAF_DETECTED);

    /* Canary overrun detection: overwrite 1 byte past sizeof(struct test_obj) */
    struct test_obj *o2 = (struct test_obj *)aome_alloc(cache);
    assert(o2 != NULL);
    ((volatile uint8_t *)o2)[sizeof(struct test_obj)] ^= 0xFF;
    assert(aome_verify_canary(cache, o2) == AIMA_ERR_CANARY_CORRUPTED);
    assert(aome_free(cache, o2) == AIMA_ERR_CANARY_CORRUPTED);
    /* Restore canary so cleanup succeeds cleanly */
    ((volatile uint8_t *)o2)[sizeof(struct test_obj)] ^= 0xFF;
    assert(aome_free(cache, o2) == AIMA_OK);

    aome_quarantine_flush(cache);
    aome_cache_destroy(cache);
    (void)afpm_get_fragmentation_metric();

    /* 7. VMM map, protect, translate, W^X check, COW share, unmap + remap with guards */
    const aima_vaddr_t va1 = 0x20000000ULL;
    const aima_vaddr_t va2 = 0x60000000ULL;
    assert(aima_vmm_map_region(1, va1, 8192, AIMA_VM_READ | AIMA_VM_WRITE | AIMA_VM_EXEC, false) == AIMA_ERR_WX_VIOLATION);
    assert(aima_vmm_map_region(1, va1, 8192, AIMA_VM_READ | AIMA_VM_WRITE | AIMA_VM_USER, true) == AIMA_OK);

    aima_paddr_t pa1 = 0, pa2 = 0;
    assert(aima_vmm_translate(1, va1, &pa1) == AIMA_OK);
    assert(pa1 != 0);
    assert(aima_vmm_protect_region(1, va1, AIMA_VM_READ | AIMA_VM_WRITE) == AIMA_OK);
    assert(aima_vmm_share_cow(1, 2, va1, va2) == AIMA_OK);
    assert(aima_vmm_translate(2, va2, &pa2) == AIMA_OK);
    assert(pa2 == pa1);

    /* F-02 regression in C ABI: unmap then immediate remap with guard_edges=true */
    assert(aima_vmm_unmap_region(1, va1) == AIMA_OK);
    assert(aima_vmm_map_region(1, va1, 8192, AIMA_VM_READ | AIMA_VM_WRITE, true) == AIMA_OK);
    assert(aima_vmm_unmap_region(1, va1) == AIMA_OK);
    assert(aima_vmm_unmap_region(2, va2) == AIMA_OK);

    /* 8. SMM Canary & integrity audit */
    uint64_t can = aima_smm_compute_canary(0x11223344ULL, 0x100000ULL, 3ULL, 7ULL);
    assert(aima_smm_verify_canary(0x11223344ULL, can, 0x100000ULL, 3ULL, 7ULL) == AIMA_OK);
    assert(aima_smm_verify_canary(0x11223344ULL, can ^ 1ULL, 0x100000ULL, 3ULL, 7ULL) == AIMA_ERR_CANARY_CORRUPTED);
    assert(aima_smm_audit_integrity() == AIMA_OK);

    /* 9. SMP ticket lock & CPU magazine drain */
    aima_ticket_lock_t lock = {0, 0};
    aima_smp_lock_acquire(&lock);
    aima_smp_lock_release(&lock);
    (void)aima_smp_drain_cpu_cache(cpu);

    /* 10. MON snapshot verify non-zero telemetry */
    aima_mon_snapshot_t snap;
    memset(&snap, 0, sizeof(snap));
    aima_mon_get_snapshot(&snap);
    assert(snap.alloc_ops >= 4);
    assert(snap.free_ops >= 4);

    assert(aima_subsystem_shutdown() == AIMA_OK);
    printf("[C ABI] All 42 exported functions & ABI invariants PASSED.\n");
    return 0;
}
