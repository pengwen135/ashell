#ifndef ASHELL_MAPPING_H
#define ASHELL_MAPPING_H
#include "bridge.h"
#include <freerdp/channels/rdpdr.h>

#define ASH_MAP_NAME "AShellDir"
#define ASH_MAP_DOS "ASHDIR"
#define ASH_MAP_QUEUE 16

typedef struct {
    IRP* irp;
    UINT32 serial;
    UINT64 expires;
} ash_map_slot;

/* Embedded in one context. No global session, filesystem path or Go pointer. */
typedef struct {
    DEVICE device;
    ash_session* session;
    RDPDR_DEVICE *configured, *exchange;
    BOOL registered, retired, create_files;
    int state;
    int (*guard)(uintptr_t, int);
    UINT32 serial, head, count, pending_id, rejected;
    UINT32 rejected_ids[32];
    UINT64 pending_until;
    ash_map_slot slots[ASH_MAP_QUEUE];
} ash_mapping;

BOOL ash_map_provider_ok(ash_session* s);

/* Caller holds s->lock. A retired device cannot be re-armed on the same
 * connection. Discard releases both SDK stream references without sending. */
static inline void map_retire(ash_mapping* m, uintptr_t token, int state)
{
    if (!m->configured || m->retired)
        return;
    m->retired = TRUE;
    m->pending_until = 0;
    m->state = state;
    if (m->guard)
        m->guard(token, 1);
    while (m->count)
    {
        ash_map_slot* slot = &m->slots[m->head];
        slot->irp->Discard(slot->irp);
        slot->irp = NULL;
        m->head = (m->head + 1) % ASH_MAP_QUEUE;
        m->count--;
    }
}
#endif
