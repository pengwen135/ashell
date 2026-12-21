/* Included only from drive_status.c. One reassembly per RDPDR channel.
 * Mirror FreeRDP's FIRST/LAST framing, skipping WRITE bodies entirely. */
static void stop_observer(ash_session* s)
{
    if (s->drive_event)
    {
        s->drive_event(s->token, 0, NULL, 0, 0);
        s->drive_event = NULL;
    }
}

static size_t drive_limit(const BYTE* h)
{
    if ((le32(h) >> 16) == PAKID_CORE_DEVICE_IOREQUEST)
    {
        switch (le32(h + 16))
        {
            case IRP_MJ_CREATE: return sizeof(((ash_session*)0)->drive_header);
            case IRP_MJ_WRITE: return 36;
            case IRP_MJ_SET_INFORMATION: return 64;
            default: break;
        }
    }
    return 24;
}

static void drive_fragment(ash_session* s, const BYTE* p, size_t n, UINT32 flags, size_t total)
{
    if (flags & (CHANNEL_FLAG_SUSPEND | CHANNEL_FLAG_RESUME))
        return;
    if (!p || !n || total < 4 || total > UINT32_MAX ||
        (!!(flags & CHANNEL_FLAG_FIRST) != (s->drive_used == 0)) ||
        (s->drive_used && total != s->drive_total) ||
        s->drive_used > total || n > total - s->drive_used)
    {
        if (s->mapping.configured)
            map_lost(s);
        stop_observer(s);
        return;
    }
    s->drive_total = total;
    BYTE* h = s->drive_header;
    size_t pos = s->drive_used;
    s->drive_used += n;
    while (pos < s->drive_used)
    {
        const size_t limit = pos < 24 ? 24 : drive_limit(h);
        if (pos >= limit)
            break;
        size_t take = (limit < s->drive_used ? limit : s->drive_used) - pos;
        memcpy(h + pos, p, take);
        p += take;
        pos += take;
    }
    if (!(flags & CHANNEL_FLAG_LAST))
    {
        if (s->drive_used == total)
        {
            if (s->mapping.configured)
                map_lost(s);
            stop_observer(s);
        }
        return;
    }
    if (s->drive_used != total)
    {
        if (s->mapping.configured)
            map_lost(s);
        stop_observer(s);
        return;
    }
    s->drive_used = 0;
    if ((le32(h) & 0xffff) != RDPDR_CTYP_CORE)
        return;
    UINT32 packet = le32(h) >> 16;
    if (packet == PAKID_CORE_SERVER_ANNOUNCE)
    {
        EnterCriticalSection(&s->lock);
        s->drive_state = ASH_UNKNOWN;
        if (s->mapping.state != ASH_UNKNOWN)
            map_retire(&s->mapping, s->token, ASH_UNKNOWN);
        LeaveCriticalSection(&s->lock);
        if (s->drive_started)
            stop_observer(s);
    }
    else if (packet == PAKID_CORE_DEVICE_REPLY)
    {
        /* A second (negative) reply unregisters the device in devman. */
        EnterCriticalSection(&s->lock);
        if (total != 12)
        {
            s->drive_state = ASH_UNKNOWN;
            map_retire(&s->mapping, s->token, ASH_UNKNOWN);
        }
        else if (s->mapping.configured && s->mapping.registered &&
                 le32(h + 4) == s->mapping.device.id && !s->mapping.retired)
        {
            if (le32(h + 8))
                map_retire(&s->mapping, s->token,
                           s->mapping.state == ASH_UNKNOWN ? ASH_UNKNOWN : ASH_DENIED);
            else if (s->mapping.state == ASH_NEGOTIATING)
                s->mapping.state = ASH_ALLOWED;
        }
        else if (le32(h + 4) == s->drive_id &&
                 (s->drive_state == ASH_NEGOTIATING || s->drive_state == ASH_ALLOWED))
            s->drive_state = le32(h + 8) == 0 ? ASH_ALLOWED : ASH_DENIED;
        const BOOL retired = s->drive_started && s->drive_state != ASH_ALLOWED;
        LeaveCriticalSection(&s->lock);
        if (retired)
            stop_observer(s);
    }
    else if (packet == PAKID_CORE_DEVICE_IOREQUEST)
    {
        if (s->mapping.configured)
        {
            EnterCriticalSection(&s->lock);
            const BOOL mapped = total >= 24 && s->mapping.device.id &&
                                le32(h + 4) == s->mapping.device.id;
            if (total < 24 || (mapped && s->mapping.state != ASH_ALLOWED))
                map_retire(&s->mapping, s->token, ASH_UNKNOWN);
            const BOOL other = total >= 24 && le32(h + 4) != s->drive_id;
            LeaveCriticalSection(&s->lock);
            if (mapped || other || !s->drive_event)
                return;
        }
        if (total < 24 || s->drive_state != ASH_ALLOWED)
            stop_observer(s);
        else if (le32(h + 4) == s->drive_id)
        {
            s->drive_started = TRUE;
            const size_t limit = drive_limit(h);
            /* Invalidation completes before the SDK sees the last fragment. */
            s->drive_event(s->token, 1, h, total < limit ? total : limit, total);
        }
    }
}
