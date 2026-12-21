/* Standalone fixture, no graphics, disk or network. */
#include "../native.h"
#include <freerdp/channels/channels.h>
#include <assert.h>

static UINT16 fixture_id(freerdp* f, const char* name)
{
    assert(f && !strcmp(name, "rdpdr"));
    return 17;
}
#define freerdp_channels_get_id_by_name fixture_id
#include "../drive_status.c"

static int events, stops, responses, passed;
static void observe(uintptr_t token, int kind, const BYTE* data, size_t n, size_t total)
{
    assert(token == 42);
    if (!kind)
    {
        stops++;
        return;
    }
    if (kind == 2)
    {
        assert(n == 21 && total == 21 && le32(data + 8) == 9);
        responses++;
        return;
    }
    assert(kind == 1 && total == 60 && n == 36 && le32(data + 24) == 4);
    assert(passed == 2); /* before LAST reaches FreeRDP */
    events++;
}

static BOOL deliver(freerdp* f, UINT16 id, const BYTE* p, size_t n, UINT32 flags, size_t total)
{
    assert(f && id == 17 && p && n && total == 60);
    (void)flags;
    passed++;
    return TRUE;
}
static BOOL send_reply(freerdp* f, UINT16 id, const BYTE* p, size_t n)
{
    assert(f && id == 17 && p && n == 21);
    return TRUE;
}
int main(void)
{
    ash_session s = {0};
    freerdp f = {0};
    f.context = &s.context;
    s.context.instance = &f;
    f.SendChannelData = send_reply;
    f.ReceiveChannelData = deliver;
    ash_observe_drive(&s);
    s.drive_event = observe;
    InitializeCriticalSection(&s.lock);
    s.drive_state = ASH_NEGOTIATING;
    s.token = 42;
    s.drive_id = 7;
    BYTE device[12] = {0x72,0x44,0x72,0x64,7};
    drive_fragment(&s,device,5,CHANNEL_FLAG_FIRST,12);
    assert(s.drive_state == ASH_NEGOTIATING);
    drive_fragment(&s,device+5,7,CHANNEL_FLAG_LAST,12);
    assert(s.drive_state == ASH_ALLOWED);
    BYTE write[60] = {0x72,0x44,0x52,0x49,7,0,0,0,2,0,0,0,9,0,0,0,4};
    write[24] = 4;
    memset(write + 56, 0xab, 4);
    assert(f.ReceiveChannelData(&f,17,write,1,CHANNEL_FLAG_FIRST,60));
    assert(f.ReceiveChannelData(&f,17,write+1,57,0,60));
    assert(!events);
    assert(f.ReceiveChannelData(&f,17,write+58,2,CHANNEL_FLAG_LAST,60));
    assert(events == 1 && passed == 3 && s.drive_header[56] == 0);
    BYTE reply[21] = {0x72,0x44,0x43,0x49,7,0,0,0,9,0,0,0,0,0,0,0,4};
    assert(f.SendChannelData(&f,17,reply,sizeof(reply)));
    write[4] = reply[4] = 8;
    assert(f.ReceiveChannelData(&f,17,write,60,CHANNEL_FLAG_ONLY,60));
    assert(f.SendChannelData(&f,17,reply,sizeof(reply)));
    assert(events == 1 && responses == 1 && !stops);
    assert(f.ReceiveChannelData(&f,17,write,1,CHANNEL_FLAG_LAST,60));
    assert(stops == 1 && !s.drive_event && passed == 5);
    s.drive_event = observe;
    device[8] = 1;
    drive_fragment(&s,device,12,CHANNEL_FLAG_ONLY,12);
    assert(stops == 2 && s.drive_state == ASH_DENIED && !s.drive_event);
    DeleteCriticalSection(&s.lock);
    return 0;
}
