/* Standalone, synthetic CliprdrClientContext. No connection or system clipboard. */
#include "../native.h"
#include <assert.h>

void ash_clear_text(ash_session* s)
{
    assert(!s->text);
}
#include "../file_clipboard.c"

static UINT32 locked, unlocked, requested, descriptor, answered, result, acknowledgments;
static CLIPRDR_FILE_CONTENTS_REQUEST last_read;
static UINT32 answer_size, requested_format, responses, response_size;

static UINT mock_lock(CliprdrClientContext* c, const CLIPRDR_LOCK_CLIPBOARD_DATA* r)
{
    assert(c && r->common.msgType == CB_LOCK_CLIPDATA);
    locked = r->clipDataId;
    return CHANNEL_RC_OK;
}
static UINT mock_unlock(CliprdrClientContext* c, const CLIPRDR_UNLOCK_CLIPBOARD_DATA* r)
{
    assert(c && r->common.msgType == CB_UNLOCK_CLIPDATA);
    unlocked = r->clipDataId;
    return CHANNEL_RC_OK;
}
static UINT mock_ack(CliprdrClientContext* c, const CLIPRDR_FORMAT_LIST_RESPONSE* r)
{
    assert(c && r->common.msgFlags == CB_RESPONSE_OK);
    ++acknowledgments;
    return CHANNEL_RC_OK;
}
static UINT mock_formats(CliprdrClientContext* c, const CLIPRDR_FORMAT_LIST* r)
{
    assert(c && r->common.msgType == CB_FORMAT_LIST);
    if (!r->numFormats)
    {
        assert(!r->formats);
        return CHANNEL_RC_OK;
    }
    if (r->numFormats == 1)
    {
        assert(r->formats[0].formatId == 8 && !r->formats[0].formatName);
        return CHANNEL_RC_OK;
    }
    assert(r->numFormats == 2);
    assert(!strcmp(r->formats[0].formatName, "FileGroupDescriptorW"));
    assert(!strcmp(r->formats[1].formatName, "FileContents"));
    descriptor = r->formats[0].formatId;
    return CHANNEL_RC_OK;
}
static UINT mock_request(CliprdrClientContext* c, const CLIPRDR_FORMAT_DATA_REQUEST* r)
{
    assert(c && (r->requestedFormatId == 0xc023 || r->requestedFormatId == 8));
    requested_format = r->requestedFormatId;
    ++requested;
    return CHANNEL_RC_OK;
}
static UINT mock_response(CliprdrClientContext* c, const CLIPRDR_FORMAT_DATA_RESPONSE* r)
{
    assert(c && r->requestedFormatData);
    ++responses;
    response_size = r->common.dataLen;
    result = r->common.msgFlags;
    return CHANNEL_RC_OK;
}
static UINT mock_read(CliprdrClientContext* c, const CLIPRDR_FILE_CONTENTS_REQUEST* r)
{
    assert(c && r->streamId && r->streamId != last_read.streamId);
    last_read = *r;
    return CHANNEL_RC_OK;
}
static UINT mock_data(CliprdrClientContext* c, const CLIPRDR_FILE_CONTENTS_RESPONSE* r)
{
    assert(c && r->requestedData && r->common.dataLen == r->cbRequested + 4);
    answered = r->streamId;
    answer_size = r->cbRequested;
    result = r->common.msgFlags;
    return CHANNEL_RC_OK;
}

static void negotiate(ash_session* s, UINT32 flags)
{
    CLIPRDR_GENERAL_CAPABILITY_SET g = {
        CB_CAPSTYPE_GENERAL, CB_CAPSTYPE_GENERAL_LEN, CB_CAPS_VERSION_2, flags
    };
    CLIPRDR_CAPABILITIES caps = { 0 };
    caps.cCapabilitiesSets = 1;
    caps.capabilitySets = (CLIPRDR_CAPABILITY_SET*)&g;
    assert(s->clip->ServerCapabilities(s->clip, &caps) == CHANNEL_RC_OK);
    ash_files_announced(s, TRUE, CHANNEL_RC_OK);
    s->clip_ready = TRUE;
}

static void announce_remote(ash_session* s)
{
    CLIPRDR_FORMAT formats[] = { {0xc023, "FileGroupDescriptorW"}, {0xc024, "FileContents"} };
    CLIPRDR_FORMAT_LIST list = { 0 };
    list.formats = formats;
    list.numFormats = 2;
    formats[1].formatId = 0xc023;
    ash_files_changed(s, &list);
    assert(s->files.inbound == ASH_UNKNOWN);
    formats[1].formatId = 0xc024;
    ash_files_changed(s, &list);
    assert(s->files.inbound == ASH_ALLOWED);
}

static void announce_remote_image(ash_session* s)
{
    CLIPRDR_FORMAT format = { 8, NULL };
    CLIPRDR_FORMAT_LIST list = { 0 };
    list.formats = &format;
    list.numFormats = 1;
    ash_files_changed(s, &list);
    assert(s->files.remote_image && s->files.inbound == ASH_ALLOWED);
}

static BYTE buffer[65536];
static ash_file_snapshot snapshot(ash_session* s)
{
    return ash_file_poll(s, buffer, sizeof(buffer));
}
static int action(ash_session* s, int op)
{
    return ash_file_action(s, s->files.revision, op, 0, 0, 0, NULL, 0);
}

int main(void)
{
    ash_session s = { 0 };
    CliprdrClientContext c = { 0 };
    c.custom = &s;
    c.ClientFormatListResponse = mock_ack;
    c.ClientFormatList = mock_formats;
    c.ClientFormatDataRequest = mock_request;
    c.ClientFormatDataResponse = mock_response;
    c.ClientLockClipboardData = mock_lock;
    c.ClientUnlockClipboardData = mock_unlock;
    c.ClientFileContentsRequest = mock_read;
    c.ClientFileContentsResponse = mock_data;
    InitializeCriticalSection(&s.lock);
    s.clip = &c;
    ash_files_bind(&s);
    assert(!c.ServerCapabilities && !ash_files_flags(&s));
    /* Text-only and combined transports use the same anonymous ACK ledger. */
    s.to_remote = TRUE;
    ash_files_bind(&s);
    CLIPRDR_FORMAT_LIST_RESPONSE reply = { 0 };
    reply.common.msgFlags = CB_RESPONSE_OK;
    ash_files_announced(&s, FALSE, CHANNEL_RC_OK);
    s.paste_status = 1;
    s.paste_status = 0; /* canceled A, still waiting for its reply */
    assert(s.files.acks == 1);
    assert(c.ServerFormatListResponse(&c, &reply) == CHANNEL_RC_OK);
    assert(!s.paste_status && !s.files.acks);
    ash_files_announced(&s, FALSE, CHANNEL_RC_OK);
    s.paste_status = 3; /* replacement not announced yet */
    assert(c.ServerFormatListResponse(&c, &reply) == CHANNEL_RC_OK);
    assert(s.paste_status == 3 && !s.files.acks);
    ash_files_announced(&s, FALSE, CHANNEL_RC_OK);
    s.paste_status = 1;
    reply.common.msgFlags = CB_RESPONSE_FAIL;
    assert(c.ServerFormatListResponse(&c, &reply) == CHANNEL_RC_OK);
    assert(s.paste_status == -1 && !s.files.acks);
    ash_files_announced(&s, FALSE, CHANNEL_RC_OK);
    s.paste_status = 1;
    reply.common.msgFlags = CB_RESPONSE_OK;
    assert(c.ServerFormatListResponse(&c, &reply) == CHANNEL_RC_OK);
    assert(s.paste_status == 2 && !s.files.acks);
    s.paste_status = 0;
    s.to_remote = FALSE;
    s.files.to = s.files.from = TRUE;
    ash_files_bind(&s);
    CLIPRDR_FORMAT_LIST_RESPONSE ok = { 0 };
    ok.common.msgFlags = CB_RESPONSE_OK;
    negotiate(&s, CB_USE_LONG_FORMAT_NAMES);
    assert(!ash_files_flags(&s) && snapshot(&s).to == ASH_DENIED);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(!action(&s, ASH_FILE_OFFER));
    const UINT32 flags = CB_USE_LONG_FORMAT_NAMES | CB_STREAM_FILECLIP_ENABLED;
    negotiate(&s, flags | CB_CAN_LOCK_CLIPDATA);
    assert(ash_files_flags(&s) & CB_CAN_LOCK_CLIPDATA);
    assert(snapshot(&s).to == ASH_NEGOTIATING);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(snapshot(&s).transport && snapshot(&s).to == ASH_UNKNOWN && snapshot(&s).from == ASH_UNKNOWN);
    announce_remote(&s);
    assert(!requested);
    s.requesting = TRUE;
    assert(action(&s, ASH_FILE_FETCH) == -1 && !requested);
    s.requesting = FALSE;
    assert(action(&s, ASH_FILE_FETCH) == 1 && locked && requested == 1 && requested_format == 0xc023);
    UINT32 old = s.files.revision;
    assert(c.ClientFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(acknowledgments == 1 && unlocked == locked && snapshot(&s).from == ASH_UNKNOWN);
    assert(!ash_file_action(&s, old, ASH_FILE_FETCH, 0, 0, 0, NULL, 0));
    announce_remote(&s);
    assert(action(&s, ASH_FILE_FETCH) == -1);
    CLIPRDR_FORMAT_DATA_RESPONSE list = { 0 };
    list.common.msgFlags = CB_RESPONSE_OK;
    list.common.dataLen = 4;
    list.requestedFormatData = (const BYTE*)"list";
    assert(ash_files_descriptor(&s, &list) && !snapshot(&s).event);
    assert(action(&s, ASH_FILE_FETCH) == 1 && locked != unlocked);
    assert(ash_files_descriptor(&s, &list));
    assert(snapshot(&s).event == ASH_FILE_DESCRIPTOR && !memcmp(buffer, "list", 4));
    assert(ash_file_action(&s, s.files.revision, ASH_FILE_SIZE, 0, 0, 8, NULL, 0) == 1);
    assert(last_read.haveClipDataId && last_read.clipDataId == locked);
    CLIPRDR_FILE_CONTENTS_RESPONSE bytes = { 0 };
    bytes.common.msgFlags = CB_RESPONSE_OK;
    bytes.common.dataLen = 12;
    bytes.cbRequested = 8;
    bytes.requestedData = (const BYTE*)"12345678";
    bytes.streamId = last_read.streamId + 1;
    assert(c.ServerFileContentsResponse(&c, &bytes) == CHANNEL_RC_OK && !snapshot(&s).event);
    bytes.streamId = last_read.streamId;
    assert(c.ServerFileContentsResponse(&c, &bytes) == CHANNEL_RC_OK);
    assert(snapshot(&s).event == ASH_FILE_BYTES && !memcmp(buffer, "12345678", 8));
    assert(ash_file_action(&s, s.files.revision, ASH_FILE_RANGE, 0, 1, 4, NULL, 0) == 1);
    assert(last_read.dwFlags == FILECONTENTS_RANGE && last_read.nPositionLow == 1);
    assert(c.ServerFileContentsResponse(&c, &bytes) == CHANNEL_RC_OK && !snapshot(&s).event);
    bytes.streamId = last_read.streamId;
    assert(c.ServerFileContentsResponse(&c, &bytes) == CHANNEL_RC_OK);
    assert(snapshot(&s).event == ASH_FILE_FAILED);
    assert(action(&s, ASH_FILE_REJECT_SOURCE) == 1 && unlocked == locked);
    assert(snapshot(&s).from == ASH_UNKNOWN);

    announce_remote_image(&s);
    UINT32 before = requested;
    assert(action(&s, ASH_FILE_FETCH) == 1 && requested == before + 1 && requested_format == 8);
    static BYTE dib[ASH_MAX_DIB];
    dib[sizeof(dib) - 1] = 73;
    dib[0] = 40; dib[4] = 1; dib[8] = 1; dib[12] = 1; dib[14] = 32;
    list.common.msgFlags = CB_RESPONSE_OK;
    list.common.dataLen = sizeof(dib);
    list.requestedFormatData = dib;
    assert(ash_files_descriptor(&s, &list));
    ash_file_snapshot image = snapshot(&s);
    assert(image.event == ASH_FILE_IMAGE && image.length == sizeof(dib));

    assert(!ash_file_action(&s, s.files.revision, ASH_FILE_IMAGE_RANGE, 0, UINT32_MAX, 2, NULL, 0));
    assert(ash_file_action(&s, s.files.revision, ASH_FILE_IMAGE_RANGE, 0, 0, ASH_BLOCK, NULL, 0));
    assert(snapshot(&s).length == ASH_BLOCK && buffer[0] == 40);
    assert(ash_file_action(&s, s.files.revision, ASH_FILE_IMAGE_RANGE, 0, sizeof(dib)-1, 1, NULL, 0));
    assert(snapshot(&s).length == 1 && buffer[0] == 73);
    old = s.files.revision;
    announce_remote_image(&s);
    assert(!s.files.image && !s.files.image_size && old != s.files.revision);
    assert(!ash_file_action(&s, old, ASH_FILE_IMAGE_RANGE, 0, 0, 1, NULL, 0));
    assert(action(&s, ASH_FILE_FETCH) == 1);
    list.common.dataLen = sizeof(dib) + 1;
    assert(ash_files_descriptor(&s, &list) && snapshot(&s).event == ASH_FILE_FAILED && !s.files.image);
    assert(action(&s, ASH_FILE_STOP) && unlocked == locked);
    assert(action(&s, ASH_FILE_OFFER_IMAGE) == 1);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(ash_files_requested(&s, 8) && snapshot(&s).event == ASH_FILE_NEED_IMAGE);
    assert(!ash_file_action(&s, s.files.revision, ASH_FILE_REPLY, 0, 0, 0, dib, sizeof(dib)+1));
    assert(!responses && ash_file_action(&s, s.files.revision, ASH_FILE_REPLY, 0, 0, 0, dib, sizeof(dib)));
    assert(responses == 1 && result == CB_RESPONSE_OK && response_size == sizeof(dib));
    assert(ash_files_requested(&s, 8) && snapshot(&s).event == ASH_FILE_NEED_IMAGE);
    assert(action(&s, ASH_FILE_STOP) && responses == 2 && result == CB_RESPONSE_FAIL);
    assert(!s.files.image_offer && !s.files.read_until);
    announce_remote_image(&s);
    assert(action(&s, ASH_FILE_FETCH) == 1);
    list.common.dataLen = 44;
    assert(ash_files_descriptor(&s, &list) && snapshot(&s).length == 44);
    assert(action(&s, ASH_FILE_RESET) && !s.files.image && !s.files.image_size);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);

    /* A stale list ACK must not publish the next selection. */
    assert(action(&s, ASH_FILE_OFFER) == 1);
    UINT32 first = descriptor;
    assert(!ash_files_requested(&s, descriptor));
    assert(action(&s, ASH_FILE_STOP) == 1);
    assert(!action(&s, ASH_FILE_OFFER));
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK && !snapshot(&s).published);
    assert(!snapshot(&s).transport);
    negotiate(&s, flags | CB_CAN_LOCK_CLIPDATA);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    ash_files_announced(&s, FALSE, CHANNEL_RC_OK);
    assert(action(&s, ASH_FILE_OFFER) == -1);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(action(&s, ASH_FILE_OFFER) == 1 && descriptor != first);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK && snapshot(&s).published);
    assert(snapshot(&s).to == ASH_ALLOWED);
    assert(!ash_files_requested(&s, first));
    assert(ash_files_requested(&s, descriptor) && snapshot(&s).event == ASH_FILE_NEED_LIST);
    assert(ash_file_action(&s, s.files.revision, ASH_FILE_REPLY, 0, 0, 0, buffer, 596) == 1);
    CLIPRDR_LOCK_CLIPBOARD_DATA lock = { 0 };
    lock.common.dataLen = 4;
    lock.clipDataId = 73;
    assert(c.ServerLockClipboardData(&c, &lock) == CHANNEL_RC_OK);
    CLIPRDR_FILE_CONTENTS_REQUEST req = { 0 };
    req.common.dataLen = 28;
    req.dwFlags = FILECONTENTS_SIZE;
    req.cbRequested = 8;
    req.streamId = 9;
    req.haveClipDataId = TRUE;
    req.clipDataId = 72;
    assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK);
    assert(answered == 9 && result == CB_RESPONSE_FAIL && !snapshot(&s).event);
    req.clipDataId = 73;
    assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK);
    assert(snapshot(&s).event == ASH_FILE_NEED_SIZE);
    assert(ash_file_action(&s, s.files.revision, ASH_FILE_REPLY, 0, 0, 0, buffer, 8) == 1);
    assert(result == CB_RESPONSE_OK);
    CLIPRDR_UNLOCK_CLIPBOARD_DATA unlock = { 0 };
    unlock.clipDataId = 73;
    assert(c.ServerUnlockClipboardData(&c, &unlock) == CHANNEL_RC_OK);
    assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK && result == CB_RESPONSE_FAIL);
    req.haveClipDataId = FALSE;
    req.common.dataLen = 24;
    assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK && !snapshot(&s).event);
    lock.clipDataId = 74;
    assert(c.ServerLockClipboardData(&c, &lock) == CHANNEL_RC_OK);
    req.haveClipDataId = TRUE;
    req.common.dataLen = 28;
    req.clipDataId = 74;
    req.dwFlags = FILECONTENTS_RANGE;
    req.cbRequested = 65537;
    assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK);
    req.streamId = 10;
    req.nPositionLow = 3;
    req.cbRequested = 0;
    assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK);
    assert(snapshot(&s).length == 65537 && s.files.queued == 1);
    assert(ash_file_action(&s, s.files.revision, ASH_FILE_REPLY, 0, 0, 0, (const BYTE*)"abc", 3));
    assert(answered == 9 && answer_size == 3 && result == CB_RESPONSE_OK);
    assert(snapshot(&s).offset == 3 && !s.files.queued);
    assert(ash_file_action(&s, s.files.revision, ASH_FILE_REPLY, 0, 0, 0, NULL, 0));
    assert(answered == 10 && !answer_size && result == CB_RESPONSE_OK);
    req.nPositionLow = 0;
    req.cbRequested = 3;
    assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK);
    assert(snapshot(&s).event == ASH_FILE_NEED_RANGE);
    for (UINT32 i = 0; i <= ASH_READ_QUEUE; ++i)
    {
        req.streamId++;
        assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK);
    }
    assert(s.files.queued == ASH_READ_QUEUE && answered == req.streamId && result == CB_RESPONSE_FAIL);
    old = s.files.revision;
    assert(action(&s, ASH_FILE_RESET) == 1 && result == CB_RESPONSE_FAIL);
    assert(!s.files.queued && !s.files.read_until && answered == req.streamId - 1);
    assert(!ash_file_action(&s, old, ASH_FILE_REPLY, 0, 0, 0, buffer, 3));
    assert(snapshot(&s).to == ASH_UNKNOWN && snapshot(&s).from == ASH_UNKNOWN);
    assert(!action(&s, ASH_FILE_OFFER));
    assert(s.files.acks == 1 && !snapshot(&s).transport);
    /* Rotate again with a stale ACK in flight, without another MonitorReady. */
    assert(action(&s, ASH_FILE_RESET) == 1);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(!snapshot(&s).transport && s.files.acks == 1);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(snapshot(&s).transport && snapshot(&s).to == ASH_UNKNOWN);
    assert(action(&s, ASH_FILE_OFFER) == 1 && !snapshot(&s).published);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(snapshot(&s).to == ASH_ALLOWED && snapshot(&s).published);
    req.haveClipDataId = FALSE;
    req.common.dataLen = 24;
    for (int timeout = 0; timeout < 2; ++timeout)
    {
        assert(ash_files_requested(&s, descriptor) && snapshot(&s).event == ASH_FILE_NEED_LIST);
        assert(ash_file_action(&s, s.files.revision, ASH_FILE_REPLY, 0, 0, 0, buffer, 596));
        old = s.files.revision;
        assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK);
        assert(snapshot(&s).event == ASH_FILE_NEED_RANGE);
        if (timeout)
            s.files.read_until = 1;
        else
            assert(c.ServerFileContentsRequest(&c, &req) == CHANNEL_RC_OK);
        assert(snapshot(&s).failed && result == CB_RESPONSE_FAIL && old != s.files.revision);
        assert(!ash_file_action(&s, old, ASH_FILE_REPLY, 0, 0, 0, buffer, 3));
        if (!timeout)
        {
            assert(action(&s, ASH_FILE_OFFER) == 1);
            assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
        }
    }
    negotiate(&s, flags);
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(action(&s, ASH_FILE_OFFER) == 1);
    ok.common.msgFlags = CB_RESPONSE_FAIL;
    assert(c.ServerFormatListResponse(&c, &ok) == CHANNEL_RC_OK);
    assert(snapshot(&s).to == ASH_DENIED && !snapshot(&s).published);
    announce_remote(&s);
    assert(action(&s, ASH_FILE_FETCH) == 1 && !s.files.locked);
    list.common.msgFlags = CB_RESPONSE_FAIL;
    assert(ash_files_descriptor(&s, &list));
    assert(snapshot(&s).from == ASH_DENIED);
    ash_files_close(&s);
    assert(!s.files.bytes && !s.files.used_locks && !s.files.stream);
    DeleteCriticalSection(&s.lock);
    return 0;
}
