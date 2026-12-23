//go:build cgo

#include "native.h"
#include <freerdp/channels/channels.h>
#include <freerdp/channels/rdpdr.h>
#include <winpr/wtsapi.h>
#include <winpr/sysinfo.h>

static UINT32 le32(const BYTE* p)
{
    return (UINT32)p[0] | ((UINT32)p[1] << 8) | ((UINT32)p[2] << 16) | ((UINT32)p[3] << 24);
}

static UINT16 core_packet(freerdp* f, UINT16 id, const BYTE* data, size_t size)
{
    if (!data || size < 4 || !id ||
        id != freerdp_channels_get_id_by_name(f, RDPDR_SVC_CHANNEL_NAME))
        return 0;
    const UINT32 header = le32(data);
    return (header & 0xffff) == RDPDR_CTYP_CORE ? (UINT16)(header >> 16) : 0;
}

static void map_lost(ash_session* s)
{
    EnterCriticalSection(&s->lock);
    map_retire(&s->mapping, s->token, ASH_UNKNOWN);
    LeaveCriticalSection(&s->lock);
}

#include "drive_ready.h"

/* RDPDR may announce the two devices in either order. The short DOS field
 * is not a unique identifier. Also verify the actual devman registration
 * and the complete NUL-terminated DeviceData for each device. */
static BOOL mapped_announce(ash_session* s, const BYTE* data, size_t size)
{
    ash_mapping* m = &s->mapping;
    if (size < 8)
        return FALSE;
    const UINT32 count = le32(data + 4);
    data += 8;
    size -= 8;
    BOOL map = FALSE, exchange = FALSE;
    if (!count || count > 2)
        return FALSE;
    for (UINT32 i = 0; i < count; i++)
    {
        if (size < 20 || le32(data) != RDPDR_DTYP_FILESYSTEM)
            return FALSE;
        const UINT32 id = le32(data + 4), len = le32(data + 16);
        if (!id || len > size - 20)
            return FALSE;
        if (!map && id == m->device.id && id == m->configured->Id &&
            !memcmp(data + 8, ASH_MAP_DOS "\0", 8) && len == sizeof(ASH_MAP_NAME) &&
            !memcmp(data + 20, ASH_MAP_NAME, len))
            map = TRUE;
        else if (m->exchange && !exchange && id == m->exchange->Id && id != m->device.id &&
                 !memcmp(data + 8, "AShell\0", 8) && len == sizeof("AShell") &&
                 !memcmp(data + 20, "AShell", len))
            exchange = TRUE;
        else
            return FALSE;
        data += 20 + len;
        size -= 20 + len;
    }
    if (size)
        return FALSE;
    if (map && !m->retired)
    {
        if (!m->registered || m->state != ASH_UNKNOWN || !m->guard || !m->guard(s->token, 0))
            map_retire(m, s->token, ASH_UNKNOWN);
        else
            m->state = ASH_NEGOTIATING;
    }
    if (exchange)
    {
        s->drive_id = m->exchange->Id;
        s->drive_state = ASH_NEGOTIATING;
    }
    return TRUE;
}

static void mapped_remove(ash_session* s, const BYTE* data, size_t size)
{
    const BOOL valid = size >= 12 && size <= 16 && le32(data + 4) * 4ull == size - 8;
    BOOL map = !valid, exchange = !valid;
    EnterCriticalSection(&s->lock);
    for (size_t i = 8; valid && i < size; i += 4)
    {
        const UINT32 id = le32(data + i);
        map |= id == s->mapping.device.id;
        exchange |= id == s->drive_id;
    }
    if (map)
        map_retire(&s->mapping, s->token, ASH_UNKNOWN);
    if (exchange)
        s->drive_state = ASH_UNKNOWN;
    LeaveCriticalSection(&s->lock);
    if (exchange)
        stop_observer(s);
}

/* AsyncChannels is disabled. The pump gives us whole outbound PDUs.
 * Don't hold a lock across the real callback or keep any channel buffers. */
static BOOL send_channel(freerdp* f, UINT16 id, const BYTE* data, size_t size)
{
    ash_session* s = (ash_session*)f->context;
    const UINT16 packet = core_packet(f, id, data, size);
    BYTE exchange_only[8 + 20 + sizeof("AShell")];
    if (s->mapping.configured && packet == PAKID_CORE_DEVICELIST_ANNOUNCE)
    {
        EnterCriticalSection(&s->lock);
        const BOOL valid = mapped_announce(s, data, size);
        if (!valid)
        {
            map_retire(&s->mapping, s->token, ASH_UNKNOWN);
            s->drive_state = ASH_UNKNOWN;
        }
        const BOOL stop = !valid || (s->drive_started && s->drive_state != ASH_ALLOWED);
        const BOOL retired = s->mapping.retired;
        LeaveCriticalSection(&s->lock);
        if (stop)
            stop_observer(s);
        if (!valid)
            return FALSE;
        if (retired)
        {
            /* A delayed or repeated announce must not publish a retired
             * device. Preserve the independently verified exchange entry. */
            const BYTE* share = NULL;
            for (size_t pos = 8; pos < size; pos += 20 + le32(data + pos + 16))
                if (le32(data + pos + 4) == s->drive_id && le32(data + pos + 16) == sizeof("AShell"))
                    share = data + pos;
            if (!share)
                return TRUE;
            memcpy(exchange_only, data, 8);
            exchange_only[4] = 1;
            memcpy(exchange_only + 8, share, sizeof(exchange_only) - 8);
            data = exchange_only;
            size = sizeof(exchange_only);
        }
    }
    else if (s->mapping.configured && packet == PAKID_CORE_DEVICELIST_REMOVE)
        mapped_remove(s, data, size);
    else if (s->mapping.configured && packet == PAKID_CORE_DEVICE_IOCOMPLETION && size >= 16)
    {
        /* SDK writes are queued. Drop successes still waiting in the SDK
         * after rejection, revoke, timeout or parent EOF. */
        EnterCriticalSection(&s->lock);
        ash_mapping* m = &s->mapping;
        BOOL drop = FALSE;
        if (le32(data + 4) == m->device.id)
        {
            if (!le32(data + 12))
            {
                drop = !m->registered || m->retired || m->state != ASH_ALLOWED ||
                       !m->pending_until || m->pending_id != le32(data + 8) ||
                       GetTickCount64() >= m->pending_until || !m->guard(s->token, 0);
                m->pending_until = 0;
                if (drop)
                    map_retire(m, s->token, ASH_UNKNOWN);
            }
            else
            {
                drop = TRUE;
                for (UINT32 i = 0; i < m->rejected; i++)
                {
                    if (m->rejected_ids[i] != le32(data + 8))
                        continue;
                    m->rejected_ids[i] = m->rejected_ids[--m->rejected];
                    drop = FALSE;
                    break;
                }
            }
        }
        LeaveCriticalSection(&s->lock);
        if (drop)
            return TRUE;
    }
    else if (packet == PAKID_CORE_DEVICELIST_ANNOUNCE)
    {
        if (s->drive_started)
            stop_observer(s);
        const BOOL match = size >= 28 && le32(data + 4) == 1 &&
            le32(data + 8) == RDPDR_DTYP_FILESYSTEM &&
            memcmp(data + 16, "AShell\0", 8) == 0 && le32(data + 24) == size - 28;
        EnterCriticalSection(&s->lock);
        s->drive_state = match ? ASH_NEGOTIATING : ASH_UNKNOWN;
        if (match)
            s->drive_id = le32(data + 12);
        LeaveCriticalSection(&s->lock);
    }
    else if (packet == PAKID_CORE_DEVICELIST_REMOVE)
    {
        stop_observer(s);
        EnterCriticalSection(&s->lock);
        s->drive_state = ASH_UNKNOWN;
        LeaveCriticalSection(&s->lock);
    }
    const BOOL sent = s->send_channel(f, id, data, size);
    if (!sent)
    {
        if (s->mapping.configured)
            map_lost(s);
        stop_observer(s);
    }
    else if (s->drive_event && packet == PAKID_CORE_DEVICE_IOCOMPLETION &&
             s->drive_state == ASH_ALLOWED)
    {
        if (size < 16)
            stop_observer(s);
        else if (le32(data + 4) == s->drive_id)
            s->drive_event(s->token, 2, data, size < 21 ? size : 21, size);
    }
    return sent;
}

static BOOL forward_channel(freerdp* f, UINT16 id, const BYTE* data, size_t size,
                            UINT32 flags, size_t total)
{
    ash_session* s = (ash_session*)f->context;
    if ((s->drive_event || s->mapping.configured) && id &&
        id == freerdp_channels_get_id_by_name(f, RDPDR_SVC_CHANNEL_NAME))
        drive_fragment(s, data, size, flags, total);
    if (!s->mapping.configured && !s->drive_event && (flags & CHANNEL_FLAG_FIRST))
    {
        const UINT16 packet = core_packet(f, id, data, size);
        if (packet == PAKID_CORE_SERVER_ANNOUNCE || packet == PAKID_CORE_DEVICE_REPLY)
        {
            EnterCriticalSection(&s->lock);
            if (packet == PAKID_CORE_SERVER_ANNOUNCE)
                s->drive_state = ASH_UNKNOWN;
            else if (s->drive_state == ASH_NEGOTIATING)
            {
                if (size != 12 || total != size || !(flags & CHANNEL_FLAG_LAST))
                    s->drive_state = ASH_UNKNOWN;
                else if (le32(data + 4) == s->drive_id)
                    s->drive_state = le32(data + 8) == 0 ? ASH_ALLOWED : ASH_DENIED;
            }
            LeaveCriticalSection(&s->lock);
        }
    }
    const BOOL received = s->receive_channel(f, id, data, size, flags, total);
    if (!received)
    {
        if (s->mapping.configured)
            map_lost(s);
        stop_observer(s);
    }
    return received;
}

/* Only the synchronous pump changes policy. Retire a compromised root
 * permanently. Under quota pressure allow reads, closes and deletes, but
 * reject all growth, including allocation and EOF changes on open files. */
int ash_drive_warning(ash_session* s)
{
    const BOOL pending = s->drive_warning;
    s->drive_warning = FALSE;
    return pending;
}

void ash_drive_file_limit(ash_session* s, uint32_t limit)
{
    s->drive_file_limit = limit;
}

void ash_drive_mode(ash_session* s, uint32_t mode)
{
    if (s->drive_mode != 2)
        s->drive_mode = mode;
}

static BOOL deny_exchange(ash_session* s, const BYTE* p, size_t n)
{
    if (n < 24 || le32(p) != 0x49524472)
        return FALSE;
    /* A mapped directory has its own device, budgets and mutation policy. */
    if (s->mapping.configured && s->mapping.device.id && le32(p + 4) == s->mapping.device.id)
        return FALSE;
    if (le32(p + 4) != s->drive_id && s->drive_id)
        return FALSE;
    const UINT32 major = le32(p + 16);
    if (major == IRP_MJ_CLOSE)
        return FALSE;
    if (s->drive_mode == 2)
        return TRUE;
    const UINT32 cap = s->drive_file_limit;
    if (cap)
    {
        if (major == IRP_MJ_WRITE &&
            (n < 36 || le32(p + 32) || le32(p + 28) > cap || le32(p + 24) > cap - le32(p + 28)))
            return TRUE;
        if (major == IRP_MJ_CREATE && (n < 56 || le32(p + 32) || le32(p + 28) > cap))
            return TRUE;
        if (major == IRP_MJ_SET_INFORMATION &&
            (n < 28 || ((le32(p + 24) == 19 || le32(p + 24) == 20) &&
             (n < 64 || le32(p + 60) || le32(p + 56) > cap))))
            return TRUE;
    }
    if (!s->drive_mode)
        return FALSE;
    switch (major)
    {
        case IRP_MJ_WRITE: return TRUE;
        case IRP_MJ_CREATE:
            return n < 56 || le32(p + 44) != 1 || le32(p + 28) || le32(p + 32) ||
                   (le32(p + 24) & 0x50000006u);
        case IRP_MJ_SET_INFORMATION:
            return n < 28 || le32(p + 24) != 13; /* FileDispositionInformation */
        default: return FALSE;
    }
}

/* drive_process_irp_create in 3.35 seeks and writes for ANY nonzero
 * AllocationSize, even on FILE_OPEN. A read-only open of an existing
 * object must never allocate. Only discard an in-budget hint or the
 * all-ones unspecified value, never a writer's reservation. */
static BOOL exchange_read_hint(const ash_session* s, const BYTE* p, size_t n, size_t total)
{
    if (n < 56 || total < 56 || le32(p) != 0x49524472 || !s->drive_id ||
        s->drive_state != ASH_ALLOWED || s->drive_mode == 2 ||
        le32(p + 4) != s->drive_id || (s->mapping.configured &&
        le32(p + 4) == s->mapping.device.id) || le32(p + 8) ||
        le32(p + 16) != IRP_MJ_CREATE || le32(p + 20) || le32(p + 44) != 1 ||
        (le32(p + 24) & ~0x801200a9u) || (le32(p + 36) & ~0xb7u) ||
        (le32(p + 40) & ~7u) || (le32(p + 48) & ~0x487du) ||
        le32(p + 52) != total - 56 || (le32(p + 52) & 1))
        return FALSE;
    const UINT32 lo = le32(p + 28), hi = le32(p + 32);
    return (lo == UINT32_MAX && hi == UINT32_MAX) ||
           (!hi && lo && lo <= s->drive_file_limit);
}

static BOOL receive_channel(freerdp* f, UINT16 id, const BYTE* data, size_t size,
                            UINT32 flags, size_t total)
{
    ash_session* s = (ash_session*)f->context;
    if (!id || id != freerdp_channels_get_id_by_name(f, RDPDR_SVC_CHANNEL_NAME) ||
        (flags & (CHANNEL_FLAG_SUSPEND | CHANNEL_FLAG_RESUME)))
        return forward_channel(f, id, data, size, flags, total);
    if (flags & CHANNEL_FLAG_FIRST)
    {
        s->drive_prefix_used = 0;
        s->drive_reject = FALSE;
    }
    else if (s->drive_reject)
        return TRUE;
    if (!data || !size || (!s->drive_prefix_used &&
        ((!s->drive_mode && !s->drive_file_limit) || !(flags & CHANNEL_FLAG_FIRST) || total < 24)))
        return forward_channel(f, id, data, size, flags, total);

    /* Buffer only enough of a split request to check all offset and length
     * fields. Forward allowed fragments in order with the original total. */
    const BYTE* p = data;
    size_t n = size, take = 0;
    const size_t need = total < sizeof(s->drive_prefix) ? total : sizeof(s->drive_prefix);
    if (s->drive_prefix_used || size < need)
    {
        if (s->drive_prefix_used > need)
            return FALSE;
        take = need - s->drive_prefix_used;
        if (take > size)
            take = size;
        memcpy(s->drive_prefix + s->drive_prefix_used, data, take);
        s->drive_prefix_used += take;
        if (s->drive_prefix_used < need && !(flags & CHANNEL_FLAG_LAST))
            return TRUE;
        p = s->drive_prefix;
        n = s->drive_prefix_used;
        s->drive_prefix_used = 0;
    }
    if (exchange_read_hint(s, p, n, total))
    {
        /* Reuse the split-header path. The channel owns the original data. */
        if (!take)
        {
            take = n = need;
            memcpy(s->drive_prefix, data, n);
            p = s->drive_prefix;
        }
        memset(s->drive_prefix + 28, 0, 8);
    }
    if (deny_exchange(s, p, n))
    {
        s->drive_reject = TRUE;
        const UINT32 major = le32(p + 16);
        /* The SDK will never see this mutation. Poison just its writer so
         * a subsequent successful CLOSE cannot certify a partial download. */
        if (s->drive_event && (major == IRP_MJ_WRITE || major == IRP_MJ_SET_INFORMATION))
            s->drive_event(s->token, 3, p, 24, total);
        if (!s->drive_mode)
            s->drive_warning = TRUE;
        BYTE reply[21] = { 0x72, 0x44, 0x43, 0x49 };
        memcpy(reply + 4, p + 4, 4);
        memcpy(reply + 8, p + 12, 4);
        reply[12] = s->drive_mode == 2 ? 0x22 : 0x7f; /* ACCESS_DENIED / DISK_FULL */
        reply[15] = 0xc0;
        const BOOL padding = major == IRP_MJ_CREATE || major == IRP_MJ_WRITE ||
                             major == IRP_MJ_DIRECTORY_CONTROL;
        return s->send_channel(f, id, reply, padding ? 21 : 20);
    }
    if (!take)
        return forward_channel(f, id, data, size, flags, total);
    if (take == size)
        return forward_channel(f, id, p, n, flags | CHANNEL_FLAG_FIRST, total);
    return forward_channel(f, id, p, n, CHANNEL_FLAG_FIRST, total) &&
           forward_channel(f, id, data + take, size - take, flags & ~CHANNEL_FLAG_FIRST, total);
}

void ash_observe_drive(ash_session* s)
{
    freerdp* f = s->context.instance;
    if (!f->SendChannelData || !f->ReceiveChannelData)
        return;
    s->send_channel = f->SendChannelData;
    s->receive_channel = f->ReceiveChannelData;
    f->SendChannelData = send_channel;
    f->ReceiveChannelData = receive_channel;
}
