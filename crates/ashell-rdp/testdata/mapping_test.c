/* Standalone synthetic SDK callbacks. Link only this translation unit
 * with the same FreeRDP client / core and WinPR libraries, assertions on. */
#include "../native.h"
#include <freerdp/channels/channels.h>
#include <assert.h>

static UINT16 mapping_channel(freerdp* f, const char* name)
{
    assert(f && !strcmp(name, "rdpdr"));
    return 17;
}

#define freerdp_channels_get_id_by_name mapping_channel
#include "../drive_status.c"
#undef freerdp_channels_get_id_by_name
#include "../mapping.c"

static unsigned sends, stops, observations, discarded, completions;
static BOOL revoked;
static int guard(uintptr_t token, int retire)
{
    assert(token == 123);
    if (retire)
        revoked = TRUE;
    return !revoked;
}
static UINT install_device(DEVMAN* dm, DEVICE* device)
{
    assert(dm && device->type == RDPDR_DTYP_FILESYSTEM);
    device->id = 9;
    return CHANNEL_RC_OK;
}
static BOOL original(freerdp* f, UINT16 id, const BYTE* p, size_t n)
{
    assert(f && id == 17 && p && n >= 8);
    sends++;
    return TRUE;
}
static void observe(uintptr_t token, int kind, const BYTE* p, size_t n, size_t total)
{
    assert(token == 123);
    if (!kind)
        stops++;
    else
    {
        assert(kind == 1 && n == 24 && total == 24 && le32(p+4) == 7);
        observations++;
    }
}
static UINT discard(IRP* q)
{
    assert(q);
    discarded++;
    return CHANNEL_RC_OK;
}
static UINT done(IRP* q)
{
    assert(q && Stream_GetPosition(q->output) >= 4);
    completions++;
    return CHANNEL_RC_OK;
}
static void reply(ash_session* s, BYTE id, BYTE status)
{
    const BYTE data[] = {0x72,0x44,0x72,0x64,id,0,0,0,status,0,0,0};
    drive_fragment(s, data, 3, CHANNEL_FLAG_FIRST, 12);
    drive_fragment(s, data+3, 9, CHANNEL_FLAG_LAST, 12);
}

static void scenario(unsigned mode)
{
    ash_session s = {0};
    freerdp f = {0};
    DEVMAN dm = {0};
    RDPDR_DRIVE cfg = {0}, clone = {0};
    RDPDR_DEVICE exchange = {0};
    exchange.Id = 7;
    cfg.device.Name = ASH_MAP_NAME;
    cfg.device.Type = RDPDR_DTYP_FILESYSTEM;
    cfg.Path = "";
    clone = cfg;
    InitializeCriticalSection(&s.lock);
    f.context = &s.context;
    s.context.instance = &f;
    s.send_channel = original;
    s.drive_event = observe;
    s.token = 123;
    ash_mapping* m = &s.mapping;
    m->session = &s;
    m->guard = guard;
    m->configured = &cfg.device;
    m->exchange = &exchange;
    revoked = FALSE;
    sends = stops = observations = discarded = completions = 0;
    DEVICE_SERVICE_ENTRY_POINTS ep = {0};
    ep.devman = &dm;
    ep.RegisterDevice = install_device;
    ep.rdpcontext = &s.context;
    ep.device = &clone.device;
    PVIRTUALCHANNELENTRY pv = provider("drive", NULL, "DeviceServiceEntry", 0);
    PDEVICE_SERVICE_ENTRY entry = WINPR_FUNC_PTR_CAST(pv, PDEVICE_SERVICE_ENTRY);
    assert(entry && entry(&ep) != CHANNEL_RC_OK);
    ep.device = &cfg.device;
    cfg.Path = "*";
    assert(entry(&ep) != CHANNEL_RC_OK);
    cfg.Path = "";
    assert(entry(&ep) == CHANNEL_RC_OK && entry(&ep) != CHANNEL_RC_OK);
    DEVICE* dev = &m->device;
    assert(m->registered && cfg.device.Id == 9 && !strcmp(dev->name, "ASHDIR"));
    assert(Stream_GetPosition(dev->data) == 10 && !memcmp(Stream_Buffer(dev->data), "AShellDir", 10));
    BYTE list[] = {
        0x72,0x44,0x41,0x44,2,0,0,0,
        8,0,0,0,9,0,0,0,'A','S','H','D','I','R',0,0,10,0,0,0,
        'A','S','h','e','l','l','D','i','r',0,
        8,0,0,0,7,0,0,0,'A','S','h','e','l','l',0,0,7,0,0,0,
        'A','S','h','e','l','l',0
    };
    reply(&s, 9, 0);
    assert(m->state == ASH_UNKNOWN);
    list[36] = 'X';
    assert(!mapped_announce(&s, list, sizeof(list)));
    list[36] = 'r';
    assert(!mapped_announce(&s, list, sizeof(list)-1));
    list[12] = 7;
    assert(!mapped_announce(&s, list, sizeof(list)));
    list[12] = 9;
    if (mode == 6)
    {
        m->exchange = NULL;
        s.drive_event = NULL;
        list[4] = 1;
        assert(send_channel(&f, 17, list, 38));
        assert(m->state == ASH_NEGOTIATING && s.drive_state == ASH_UNKNOWN);
        reply(&s, 7, 0);
        assert(m->state == ASH_NEGOTIATING && s.drive_state == ASH_UNKNOWN);
        reply(&s, 9, 0);
        assert(m->state == ASH_ALLOWED && s.drive_state == ASH_UNKNOWN);
        const BYTE reset[] = {0x72,0x44,0x6e,0x49,1,0,0,0,0,0,0,0};
        drive_fragment(&s, reset, sizeof(reset), CHANNEL_FLAG_ONLY, sizeof(reset));
        reply(&s, 9, 0);
        assert(m->retired && m->state == ASH_UNKNOWN && revoked);
        assert(dev->Free(dev) == CHANNEL_RC_OK);
        DeleteCriticalSection(&s.lock);
        return;
    }
    assert(send_channel(&f, 17, list, sizeof(list)));
    assert(m->state == ASH_NEGOTIATING && s.drive_state == ASH_NEGOTIATING);
    reply(&s, 99, 0);
    reply(&s, 9, mode == 1);
    assert(s.drive_state == ASH_NEGOTIATING);
    assert(m->state == (mode == 1 ? ASH_DENIED : ASH_ALLOWED));
    BYTE io[24] = {0x72,0x44,0x52,0x49,9};
    drive_fragment(&s, io, 24, CHANNEL_FLAG_ONLY, 24);
    assert(!observations && !stops);
    reply(&s, 7, 0);
    io[4] = 7;
    drive_fragment(&s, io, 24, CHANNEL_FLAG_ONLY, 24);
    assert(s.drive_state == ASH_ALLOWED && observations == 1);
    if (mode == 1)
    {
        reply(&s, 9, 0);
        assert(m->retired && m->state == ASH_DENIED);
    }
    else
    {
        IRP q = {0};
        q.device = dev;
        q.CompletionId = 42;
        q.MajorFunction = IRP_MJ_WRITE;
        q.Complete = done;
        q.Discard = discard;
        q.output = Stream_New(NULL, 64);
        q.input = Stream_New(NULL, 32);
        assert(q.input && q.output);
        Stream_Zero(q.input, 32);
        Stream_SealLength(q.input);
        Stream_ResetPosition(q.input);
        assert(dev->IRPRequest(dev, &q) == CHANNEL_RC_OK);
        assert((UINT32)q.IoStatus == MAP_DENIED && completions == 1 && !m->count);
        Stream_ResetPosition(q.output);
        if (mode == 7)
        {
            /* The same IRP is only routed to the scoped Go validator in
             * create mode. Losing a subsequent request must poison CLOSE. */
            m->create_files = TRUE;
            q.FileId = 0x40000001;
            q.CompletionId = 43;
            assert(dev->IRPRequest(dev, &q) == CHANNEL_RC_OK && m->count == 1);
            BYTE buf[ASH_MAP_INPUT];
            const ash_map_request write = ash_map_poll(&s, buf);
            assert(write.size == 32 && write.major == IRP_MJ_WRITE && write.file == q.FileId);
            IRP lost = q;
            lost.CompletionId = 44;
            lost.cancelled = TRUE;
            assert(dev->IRPRequest(dev, &lost) == CHANNEL_RC_OK);
            assert(m->retired && revoked && discarded == 1 && !m->count);
            assert(!ash_map_reply(&s, write.serial, 0, buf, 5));
            assert(s.drive_state == ASH_ALLOWED && !stops && observations == 1);
            Stream_Free(q.input, TRUE);
            Stream_Free(q.output, TRUE);
            assert(dev->Free(dev) == CHANNEL_RC_OK);
            DeleteCriticalSection(&s.lock);
            return;
        }
        q.MajorFunction = IRP_MJ_READ;
        q.CompletionId = 43;
        assert(dev->IRPRequest(dev, &q) == CHANNEL_RC_OK && m->count == 1);
        BYTE buf[ASH_MAP_INPUT];
        const ash_map_request request = ash_map_poll(&s, buf);
        assert(request.size == 32 && request.major == IRP_MJ_READ && request.serial);
        const BYTE result[] = {1,0,0,0,123};
        if (mode == 2)
        {
            m->slots[m->head].expires = 0;
            assert(ash_map_poll(&s, buf).retired && discarded == 1);
        }
        else if (mode == 3)
        {
            BYTE remove[] = {0x72,0x44,0x4d,0x44,1,0,0,0,9,0,0,0};
            assert(send_channel(&f,17,remove,sizeof(remove)));
            assert(m->retired && discarded == 1 && !stops);
        }
        else if (mode == 4)
        {
            assert(!ash_map_reply(&s, request.serial+1, 0, result, sizeof(result)));
            assert(m->retired && discarded == 1);
        }
        else
        {
            assert(ash_map_reply(&s,request.serial,0,result,sizeof(result)));
            assert(completions == 2 && !discarded && !m->count);
            assert(!memcmp(Stream_Buffer(q.output), result, sizeof(result)));
            const BYTE queued[] = {0x72,0x44,0x43,0x49,9,0,0,0,43,0,0,0,0,0,0,0,1,0,0,0,123};
            if (mode == 5)
                revoked = TRUE;
            assert(send_channel(&f,17,queued,sizeof(queued)));
            assert(sends == (mode == 5 ? 1u : 2u));
            assert(send_channel(&f,17,queued,sizeof(queued)));
            assert(sends == (mode == 5 ? 1u : 2u) && m->retired);
        }
        assert(!ash_map_reply(&s,request.serial,0,result,sizeof(result)));
        Stream_Free(q.input, TRUE);
        Stream_Free(q.output, TRUE);
    }
    assert(dev->Free(dev) == CHANNEL_RC_OK);
    assert(!dev->data && !m->registered && !m->count && revoked);
    assert(!stops && s.drive_state == ASH_ALLOWED && s.drive_event == observe);
    DeleteCriticalSection(&s.lock);
}
int main(void)
{
    for (unsigned mode = 0; mode <= 7; mode++)
        scenario(mode);
    return 0;
}
