/* Standalone SDK regression. Only the channel lookup is supplied by the
 * fixture. The production hooks must pass the original pointers, lengths,
 * flags and callback return values through unchanged. */
#include "../native.h"
#include <freerdp/channels/channels.h>
#include <assert.h>

static UINT16 drive_id(freerdp* f, const char* name)
{
    assert(f && strcmp(name, "rdpdr") == 0);
    return 17;
}

#define freerdp_channels_get_id_by_name drive_id
#include "../drive_status.c"

static BYTE announce[] = {
    0x72,0x44,0x41,0x44, 1,0,0,0, 8,0,0,0, 0x78,0x56,0x34,0x12,
    'A','S','h','e','l','l',0,0, 7,0,0,0, 'A','S','h','e','l','l',0
};
static BYTE reply[] = {0x72,0x44,0x72,0x64, 0x78,0x56,0x34,0x12, 0,0,0,0};
static unsigned sent, received;
static BOOL original_send(freerdp* f, UINT16 id, const BYTE* data, size_t size)
{
    assert(f && id == 17 && data == announce && size == sizeof(announce));
    sent++;
    return TRUE;
}

static BOOL original_receive(freerdp* f, UINT16 id, const BYTE* data, size_t size,
                             UINT32 flags, size_t total)
{
    assert(f && (id == 17 || id == 18) && data == reply && total == sizeof(reply));
    assert((size == 12 && flags == CHANNEL_FLAG_ONLY) ||
           (size == 8 && flags == CHANNEL_FLAG_FIRST));
    received++;
    return FALSE;
}

static unsigned rejected;
static BOOL denied_reply(freerdp* f, UINT16 id, const BYTE* data, size_t size)
{
    assert(f && id == 17 && size == 21 && le32(data) == 0x49434472);
    assert(le32(data + 4) == 0x12345678 && le32(data + 8) == 5);
    assert(le32(data + 12) == 0xc000007f);
    rejected++;
    return TRUE;
}

static BYTE forwarded[128];
static size_t used;
static BOOL capture(freerdp* f, UINT16 id, const BYTE* data, size_t size, UINT32 flags, size_t total)
{
    assert(f && id == 17 && total <= sizeof(forwarded));
    assert(!!(flags & CHANNEL_FLAG_FIRST) == (used == 0));
    assert(used + size <= total);
    memcpy(forwarded + used, data, size);
    used += size;
    assert(!!(flags & CHANNEL_FLAG_LAST) == (used == total));
    return TRUE;
}

static void read_opens(ash_session* s, freerdp* f)
{
    BYTE p[80] = { 0x72,0x44,0x52,0x49, 0x78,0x56,0x34,0x12, 0,0,0,0, 5,0,0,0 };
    p[24] = 1;
    p[26] = 0x10;
    memset(p + 28, 0xff, 8);
    p[40] = 3;
    p[44] = 1;
    p[48] = 0x21;
    s->receive_channel = capture;
    s->drive_state = ASH_ALLOWED;
    const BYTE path[] = {92,0, 0x0a,0x4e, 0x20,0x4f, 92,0, 'a',0, 0,0};
    const size_t lengths[] = { 0, 4, 8, sizeof(path) };
    for (size_t i = 0; i < 4; ++i)
    {
        const size_t n = 56 + lengths[i];
        p[52] = (BYTE)lengths[i];
        p[48] = i == 3 ? 0x60 : 0x21;
        if (lengths[i])
            memcpy(p + 56, path, lengths[i] - 2);
        used = 0;
        if (i == 2)
        {
            assert(f->ReceiveChannelData(f, 17, p, 31, CHANNEL_FLAG_FIRST, n));
            assert(f->ReceiveChannelData(f, 17, p + 31, n - 31, CHANNEL_FLAG_LAST, n));
        }
        else
            assert(f->ReceiveChannelData(f, 17, p, n, CHANNEL_FLAG_ONLY, n));
        assert(used == n && !le32(forwarded + 28) && !le32(forwarded + 32));
        assert(le32(p + 28) == UINT32_MAX && !memcmp(p, forwarded, 28));
        assert(!memcmp(p + 36, forwarded + 36, n - 36));
    }
    BYTE query[60] = { 0x72,0x44,0x52,0x49, 0x78,0x56,0x34,0x12, 1,0,0,0, 6,0,0,0,
                       IRP_MJ_DIRECTORY_CONTROL,0,0,0, 1,0,0,0, 3,0,0,0, 1,4 };
    query[56] = 92;
    query[58] = '*';
    used = 0;
    assert(f->ReceiveChannelData(f, 17, query, 60, CHANNEL_FLAG_ONLY, 60));
    assert(used == 60 && !memcmp(query, forwarded, 60));
    query[16] = IRP_MJ_READ;
    memset(query + 20, 0, 36);
    query[24] = 3;
    used = 0;
    assert(f->ReceiveChannelData(f, 17, query, 56, CHANNEL_FLAG_ONLY, 56));
    assert(used == 56 && !memcmp(query, forwarded, 56));
    p[24] = 3;
    assert(!exchange_read_hint(s, p, 68, 68) && deny_exchange(s, p, 68));
    p[24] = 1;
    p[44] = 3;
    assert(!exchange_read_hint(s, p, 68, 68) && deny_exchange(s, p, 68));
    p[44] = 1;
    memset(p + 28, 0, 8);
    p[28] = 5;
    assert(!exchange_read_hint(s, p, 68, 68) && deny_exchange(s, p, 68));
    p[28] = 4;
    assert(exchange_read_hint(s, p, 68, 68));
    s->drive_state = ASH_DENIED;
    assert(!exchange_read_hint(s, p, 68, 68));
}

int main(void)
{
    ash_session s = {0};
    freerdp f = {0};
    f.context = &s.context;
    s.context.instance = &f;
    f.SendChannelData = original_send;
    f.ReceiveChannelData = original_receive;
    InitializeCriticalSection(&s.lock);
    ash_observe_drive(&s);

#define SEND() assert(f.SendChannelData(&f, 17, announce, sizeof(announce)))
#define RECEIVE(channel) assert(!f.ReceiveChannelData(&f, channel, reply, 12, CHANNEL_FLAG_ONLY, 12))
    RECEIVE(17);
    assert(s.drive_state == ASH_UNKNOWN);
    announce[16] = 'X';
    SEND();
    RECEIVE(17);
    assert(s.drive_state == ASH_UNKNOWN);
    announce[16] = 'A';
    SEND();
    RECEIVE(18);
    reply[7]++;
    RECEIVE(17);
    reply[7]--;
    assert(s.drive_state == ASH_NEGOTIATING);
    RECEIVE(17);
    assert(s.drive_state == ASH_ALLOWED);
    SEND();
    assert(!f.ReceiveChannelData(&f, 17, reply, 8, CHANNEL_FLAG_FIRST, 12));
    assert(s.drive_state == ASH_UNKNOWN);
    SEND();
    reply[11] = 0xc0;
    RECEIVE(17);
    assert(s.drive_state == ASH_DENIED);
    reply[11] = 0;
    RECEIVE(17);
    assert(s.drive_state == ASH_DENIED);
    assert(sent == 4 && received == 8);
    BYTE write[60] = { 0x72,0x44,0x52,0x49, 0x78,0x56,0x34,0x12, 1,0,0,0, 5,0,0,0, IRP_MJ_WRITE };
    write[24] = 4;
    s.send_channel = denied_reply;
    ash_drive_file_limit(&s, 4);
    assert(!deny_exchange(&s, write, sizeof(write)));
    write[28] = 1;
    assert(f.ReceiveChannelData(&f, 17, write, 11, CHANNEL_FLAG_FIRST, sizeof(write)));
    assert(f.ReceiveChannelData(&f, 17, write+11, 49, CHANNEL_FLAG_LAST, sizeof(write)));
    assert(rejected == 1 && received == 8);
    assert(ash_drive_warning(&s) && !ash_drive_warning(&s));
    write[28] = 0;
    ash_drive_mode(&s, 1);
    assert(deny_exchange(&s, write, sizeof(write)));
    write[16] = IRP_MJ_READ;
    assert(!deny_exchange(&s, write, sizeof(write)));
    read_opens(&s, &f);
    ash_drive_mode(&s, 2);
    ash_drive_mode(&s, 0);
    assert(deny_exchange(&s, write, sizeof(write)));
    write[16] = IRP_MJ_CLOSE;
    assert(!deny_exchange(&s, write, sizeof(write)));
    DeleteCriticalSection(&s.lock);
    return 0;
}
