//go:build cgo

#include "native.h"
#include <winpr/wtsapi.h>
#include <winpr/sysinfo.h>

enum { ASH_DIB = 8, ASH_MAX_DIB = 16u << 20, ASH_BLOCK = 65536, ASH_MAX_LIST = 4 + 64 * 592, ASH_MAX_LOCKS = 4096 };
enum { ASH_NEGOTIATION = 1, ASH_PUBLICATION = 2 };

static BOOL enabled(const ash_files* f)
{
    return f->to || f->from;
}

static void clear_mail(ash_files* f)
{
    if (f->bytes)
    {
        volatile BYTE* p = f->bytes;
        for (UINT32 i = 0; i < f->mail.length; ++i)
            p[i] = 0;
        free(f->bytes);
        f->bytes = NULL;
    }
    memset(&f->mail, 0, sizeof(f->mail));
}

static void clear_image(ash_files* f)
{
    if (f->image)
    {
        SecureZeroMemory(f->image, f->image_size);
        free(f->image);
        f->image = NULL;
    }
    f->image_size = 0;
}

static BOOL send_content(CliprdrClientContext* c, UINT32 id, const BYTE* data, UINT32 size)
{
    CLIPRDR_FILE_CONTENTS_RESPONSE r = { 0 };
    r.common.msgType = CB_FILECONTENTS_RESPONSE;
    r.common.msgFlags = data ? CB_RESPONSE_OK : CB_RESPONSE_FAIL;
    r.common.dataLen = 4 + size;
    r.streamId = id;
    r.cbRequested = size;
    r.requestedData = data ? data : (const BYTE*)"";
    return c->ClientFileContentsResponse(c, &r) == CHANNEL_RC_OK;
}

static BOOL send_list_data(CliprdrClientContext* c, const BYTE* data, UINT32 size)
{
    CLIPRDR_FORMAT_DATA_RESPONSE r = { 0 };
    r.common.msgType = CB_FORMAT_DATA_RESPONSE;
    r.common.msgFlags = data ? CB_RESPONSE_OK : CB_RESPONSE_FAIL;
    r.common.dataLen = size;
    r.requestedFormatData = data ? data : (const BYTE*)"";
    return c->ClientFormatDataResponse(c, &r) == CHANNEL_RC_OK;
}

/* Retire unnumbered responses in place. Neither a timeout nor a change
 * of owner is permission to interpret the next response as a new one. */
static void retire(ash_session* s, BOOL notify)
{
    ash_files* f = &s->files;
    CliprdrClientContext* c = s->clip;
    if (notify && c && f->ready)
    {
        if (f->pending == ASH_FILE_NEED_LIST || f->pending == ASH_FILE_NEED_IMAGE)
            send_list_data(c, NULL, 0);
        else if (f->pending)
            send_content(c, f->pending_stream, NULL, 0);
        for (UINT32 i = 0; i < f->queued; ++i)
            send_content(c, f->reads[i].stream, NULL, 0);
        if (f->locked)
        {
            CLIPRDR_UNLOCK_CLIPBOARD_DATA u = { 0 };
            u.common.msgType = CB_UNLOCK_CLIPDATA;
            u.clipDataId = f->lock_id;
            if (c->ClientUnlockClipboardData(c, &u) != CHANNEL_RC_OK)
                f->poison = TRUE;
        }
    }
    if (f->descriptor_wait)
        f->discard = TRUE;
    if (f->awaiting == ASH_PUBLICATION)
    {
        f->awaiting = 0;
        f->transport = FALSE;
        f->proof = ASH_UNKNOWN;
    }
    f->pending = 0;
    f->queued = 0;
    f->read_until = 0;
    f->stream = 0;
    f->locked = f->peer_locked = f->require_lock = f->published = f->described = FALSE;
    clear_mail(f);
    clear_image(f);
    f->image_offer = FALSE;
}

static void advance(ash_session* s, BOOL failed)
{
    ash_files* f = &s->files;
    f->failed = failed;
    f->format = 0;
    f->remote_image = FALSE;
    f->inbound = ASH_UNKNOWN;
    if (f->revision != UINT32_MAX)
        ++f->revision;
    else
        f->poison = TRUE;
    if (f->changed)
        f->changed(s->token, f->revision);
}

void ash_files_changed(ash_session* s, const CLIPRDR_FORMAT_LIST* list)
{
    ash_files* f = &s->files;
    if (!enabled(f))
        return;
    retire(s, TRUE);
    advance(s, FALSE);
    if (!list || !f->from || !f->ready || !list->formats || list->numFormats > 256)
        return;
    UINT32 descriptor = 0, contents = 0;
    UINT32 image = 0;
    for (UINT32 i = 0; i < list->numFormats; ++i)
    {
        const CLIPRDR_FORMAT* p = &list->formats[i];
        if (p->formatId == ASH_DIB)
            image = ASH_DIB;
        if (!p->formatName)
            continue;
        UINT32* dest = NULL;
        if (!strcmp(p->formatName, "FileGroupDescriptorW"))
            dest = &descriptor;
        else if (!strcmp(p->formatName, "FileContents"))
            dest = &contents;
        if (!image && p->formatId >= 0xc000 && p->formatId <= 0xffff &&
            !strcmp(p->formatName, "DeviceIndependentBitmap"))
            image = p->formatId;
        if (dest)
        {
            if (*dest || p->formatId < 0xc000 || p->formatId > 0xffff)
                return;
            *dest = p->formatId;
        }
    }
    if (image)
    {
        f->format = image;
        f->remote_image = TRUE;
        f->inbound = ASH_ALLOWED;
        return;
    }
    if (!descriptor || !contents || descriptor == contents)
        return;
    unsigned matches = 0;
    for (UINT32 i = 0; i < list->numFormats; ++i)
        if (list->formats[i].formatId == descriptor || list->formats[i].formatId == contents)
            ++matches;
    if (matches == 2)
    {
        f->format = descriptor;
        f->inbound = ASH_ALLOWED;
    }
}

/* The SDK answers a completely filtered remote format list internally.
 * This hook observes that ownership change without granting text access. */
static UINT filtered_list(CliprdrClientContext* c, const CLIPRDR_FORMAT_LIST_RESPONSE* ack)
{
    ash_session* s = c->custom;
    EnterCriticalSection(&s->lock);
    UINT rc = CHANNEL_RC_OK;
    if (c == s->clip)
    {
        if (s->observe_list)
            s->observe_list(s, 0); /* filtered list still retires the previous owner */
        ash_files_changed(s, NULL);
        ash_clear_text(s);
        s->superseded = s->requesting;
        s->request_again = FALSE;
        rc = s->files.ack(c, ack);
    }
    LeaveCriticalSection(&s->lock);
    return rc;
}

static UINT server_caps(CliprdrClientContext* c, const CLIPRDR_CAPABILITIES* caps)
{
    ash_session* s = c->custom;
    EnterCriticalSection(&s->lock);
    ash_files* f = &s->files;
    if (s->clip == c)
    {
        if (s->paste_status)
            ash_clear_text(s);
        ash_files_changed(s, NULL);
        f->awaiting = 0;
        f->proof = ASH_UNKNOWN;
        f->transport = FALSE;
        f->renew = f->ready = f->caps = f->streams = f->locks = FALSE;
        if (caps->cCapabilitiesSets == 1 && caps->capabilitySets &&
            caps->capabilitySets->capabilitySetType == CB_CAPSTYPE_GENERAL &&
            caps->capabilitySets->capabilitySetLength == CB_CAPSTYPE_GENERAL_LEN)
        {
            CLIPRDR_GENERAL_CAPABILITY_SET g;
            memcpy(&g, caps->capabilitySets, sizeof(g));
            const UINT32 required = CB_STREAM_FILECLIP_ENABLED | CB_USE_LONG_FORMAT_NAMES;
            f->caps = TRUE;
            f->streams = g.version == CB_CAPS_VERSION_2 && (g.generalFlags & required) == required;
            f->locks = f->streams && (g.generalFlags & CB_CAN_LOCK_CLIPDATA) &&
                       c->ClientLockClipboardData && c->ClientUnlockClipboardData;
        }
    }
    LeaveCriticalSection(&s->lock);
    return CHANNEL_RC_OK;
}

UINT32 ash_files_flags(ash_session* s)
{
    ash_files* f = &s->files;
    if (!enabled(f) || !f->streams || f->poison)
        return 0;
    return CB_STREAM_FILECLIP_ENABLED | CB_FILECLIP_NO_FILE_PATHS |
           (f->locks ? CB_CAN_LOCK_CLIPDATA : 0);
}

void ash_files_announced(ash_session* s, BOOL initial, UINT result)
{
    ash_files* f = &s->files;
    if (!enabled(f) && !s->to_remote)
        return;
    if (result != CHANNEL_RC_OK || f->acks >= 128)
    {
        f->poison = TRUE;
        return;
    }
    if (initial)
    {
        f->renew = FALSE;
        f->ready = f->streams;
        f->transport = FALSE;
        f->proof = ASH_UNKNOWN;
        if (f->ready && f->to && !f->acks && !s->text)
        {
            f->awaiting = ASH_NEGOTIATION;
            f->proof = ASH_NEGOTIATING;
        }
    }
    ++f->acks;
}

/* A new controller does not get another MonitorReady. Drain old anonymous
 * ACKs before issuing a fresh empty list. Its response proves transport
 * only. Publication still needs a separate file-list ACK. */
static void renew_transport(ash_session* s)
{
    ash_files* f = &s->files;
    if (!f->renew || f->acks || f->poison || !s->clip || !s->clip_ready ||
        !f->to || !f->ready || !s->clip->ClientFormatList)
        return;
    f->renew = FALSE;
    CLIPRDR_FORMAT_LIST list = { 0 };
    list.common.msgType = CB_FORMAT_LIST;
    f->acks = 1;
    f->awaiting = ASH_NEGOTIATION;
    if (s->clip->ClientFormatList(s->clip, &list) != CHANNEL_RC_OK)
    {
        f->awaiting = 0;
        f->poison = TRUE;
    }
}

static UINT list_result(CliprdrClientContext* c, const CLIPRDR_FORMAT_LIST_RESPONSE* r)
{
    ash_session* s = c->custom;
    EnterCriticalSection(&s->lock);
    ash_files* f = &s->files;
    if (s->clip == c && f->acks)
    {
        --f->acks;
        const int kind = f->awaiting;
        f->awaiting = 0;
        const BOOL ok = !r->common.dataLen && r->common.msgFlags == CB_RESPONSE_OK;
        const BOOL no = !r->common.dataLen && r->common.msgFlags == CB_RESPONSE_FAIL;
        if (s->paste_status == 1)
            s->paste_status = ok && !f->acks && !kind ? 2 : -1;
        if (kind == ASH_NEGOTIATION)
        {
            /* An empty monitor-ready announcement is not a file grant.
             * Only a confirmed file list can establish that direction. */
            f->transport = ok;
            f->proof = no ? ASH_DENIED : ASH_UNKNOWN;
        }
        if (kind == ASH_PUBLICATION)
        {
            if (ok)
            {
                f->published = TRUE;
                f->proof = ASH_ALLOWED;
            }
            else
            {
                retire(s, TRUE);
                advance(s, TRUE);
                f->transport = FALSE;
                f->proof = no ? ASH_DENIED : ASH_UNKNOWN;
            }
        }
        renew_transport(s);
    }
    LeaveCriticalSection(&s->lock);
    return CHANNEL_RC_OK;
}

static void receive_bytes(ash_files* f, int event, const BYTE* bytes, UINT32 len)
{
    if (bytes && len && !f->mail.event && (f->bytes = malloc(len)) != NULL)
    {
        memcpy(f->bytes, bytes, len);
        f->mail.event = event;
        f->mail.length = len;
    }
    else
    {
        clear_mail(f);
        f->mail.event = ASH_FILE_FAILED;
    }
}

static BOOL valid_dib(const BYTE* data, size_t len)
{
    if (!data || len < 40 || len > ASH_MAX_DIB)
        return FALSE;
    UINT32 header, compression;
    INT32 width, height;
    UINT16 planes, bits;
    memcpy(&header, data, 4);
    memcpy(&width, data + 4, 4);
    memcpy(&height, data + 8, 4);
    memcpy(&planes, data + 12, 2);
    memcpy(&bits, data + 14, 2);
    memcpy(&compression, data + 16, 4);
    return (header == 40 || header == 108 || header == 124) && len >= header &&
           width > 0 && width <= 8192 && height && height >= -8192 && height <= 8192 &&
           planes == 1 && (bits == 1 || bits == 4 || bits == 8 || bits == 16 || bits == 24 || bits == 32) &&
           compression == 0;
}

BOOL ash_files_descriptor(ash_session* s, const CLIPRDR_FORMAT_DATA_RESPONSE* r)
{
    ash_files* f = &s->files;
    if (!f->descriptor_wait)
        return FALSE;
    f->descriptor_wait = FALSE;
    if (!f->discard)
    {
        if (r->common.msgFlags == CB_RESPONSE_FAIL)
            f->inbound = ASH_DENIED;
        const UINT32 len = r->common.dataLen;
        const BYTE* data = r->common.msgFlags == CB_RESPONSE_OK ? r->requestedFormatData : NULL;
        if (f->remote_image)
        {
            receive_bytes(f, ASH_FILE_IMAGE, valid_dib(data, len) ? data : NULL, len);
            /* Poll reports only the size. Keep the owned copy for subsequent range reads. */
            if (f->bytes)
            {
                f->image = f->bytes;
                f->image_size = len;
                f->bytes = NULL;
            }
        }
        else
            receive_bytes(f, ASH_FILE_DESCRIPTOR, len <= ASH_MAX_LIST ? data : NULL, len);
    }
    f->discard = FALSE;
    return TRUE;
}

BOOL ash_files_requested(ash_session* s, UINT32 format)
{
    ash_files* f = &s->files;
    if (!f->published || f->poison || f->pending || f->mail.event)
        return FALSE;
    if (format != f->local_format)
        return FALSE;
    f->mail.event = f->pending = f->image_offer ? ASH_FILE_NEED_IMAGE : ASH_FILE_NEED_LIST;
    if (f->image_offer)
        f->read_until = GetTickCount64() + 10000;
    return TRUE;
}

static void start_read(ash_files* f, ash_peer_read q)
{
    f->mail.event = f->pending = q.event;
    f->pending_stream = q.stream;
    f->mail.index = q.index;
    f->mail.offset = q.offset;
    f->mail.length = f->expected = q.length;
    f->read_until = q.expires;
}

static UINT server_read(CliprdrClientContext* c, const CLIPRDR_FILE_CONTENTS_REQUEST* r)
{
    ash_session* s = c->custom;
    EnterCriticalSection(&s->lock);
    ash_files* f = &s->files;
    if (s->clip == c && f->to && f->ready)
    {
        const BOOL size = r->dwFlags == FILECONTENTS_SIZE;
        const BOOL valid = size ? (r->cbRequested == 8 && !r->nPositionLow) :
                           (r->dwFlags == FILECONTENTS_RANGE);
        BOOL duplicate = (f->pending == ASH_FILE_NEED_SIZE || f->pending == ASH_FILE_NEED_RANGE) &&
                         f->pending_stream == r->streamId;
        for (UINT32 i = 0; i < f->queued; ++i)
            duplicate |= f->reads[i].stream == r->streamId;
        if (duplicate)
        {
            retire(s, TRUE);
            advance(s, TRUE);
        }
        else if (valid && !r->common.msgFlags && !r->nPositionHigh && f->published && f->described &&
                 !f->poison && f->queued < ASH_READ_QUEUE && r->listIndex < 64 &&
                 (f->pending ? f->pending != ASH_FILE_NEED_LIST : !f->mail.event) &&
                 r->common.dataLen == (r->haveClipDataId ? 28u : 24u) &&
                 (r->haveClipDataId ? (f->peer_locked && f->peer_id == r->clipDataId) : !f->require_lock))
        {
            ash_peer_read q = { r->streamId, r->listIndex, r->nPositionLow, r->cbRequested,
                                size ? ASH_FILE_NEED_SIZE : ASH_FILE_NEED_RANGE,
                                GetTickCount64() + 10000 };
            if (f->pending)
                f->reads[f->queued++] = q;
            else
                start_read(f, q);
        }
        else
            send_content(c, r->streamId, NULL, 0);
    }
    LeaveCriticalSection(&s->lock);
    return CHANNEL_RC_OK;
}

static UINT server_bytes(CliprdrClientContext* c, const CLIPRDR_FILE_CONTENTS_RESPONSE* r)
{
    ash_session* s = c->custom;
    EnterCriticalSection(&s->lock);
    ash_files* f = &s->files;
    if (c == s->clip && f->stream && r->streamId == f->stream)
    {
        f->stream = 0;
        BOOL ok = r->common.msgFlags == CB_RESPONSE_OK && r->cbRequested == f->expected &&
                  r->common.dataLen == 4 + f->expected;
        if (r->common.msgFlags == CB_RESPONSE_FAIL)
            f->inbound = ASH_DENIED;
        receive_bytes(f, ASH_FILE_BYTES, ok ? r->requestedData : NULL, f->expected);
    }
    LeaveCriticalSection(&s->lock);
    return CHANNEL_RC_OK;
}

static UINT peer_lock(CliprdrClientContext* c, const CLIPRDR_LOCK_CLIPBOARD_DATA* r)
{
    ash_session* s = c->custom;
    EnterCriticalSection(&s->lock);
    ash_files* f = &s->files;
    if (c == s->clip && f->locks && f->to)
    {
        if (!f->used_locks)
            f->used_locks = calloc(ASH_MAX_LOCKS, sizeof(UINT32));
        BOOL fresh = f->used_locks && f->lock_count < ASH_MAX_LOCKS;
        for (size_t i = 0; fresh && i < f->lock_count; ++i)
            if (f->used_locks[i] == r->clipDataId)
                fresh = FALSE;
        if (fresh)
            f->used_locks[f->lock_count++] = r->clipDataId;
        if (f->published || f->awaiting == ASH_PUBLICATION)
        {
            if (!fresh || f->peer_locked || r->common.dataLen != 4 || r->common.msgFlags)
            {
                retire(s, TRUE);
                advance(s, TRUE);
            }
            else
            {
                f->require_lock = f->peer_locked = TRUE;
                f->peer_id = r->clipDataId;
            }
        }
    }
    LeaveCriticalSection(&s->lock);
    return CHANNEL_RC_OK;
}

static UINT peer_unlock(CliprdrClientContext* c, const CLIPRDR_UNLOCK_CLIPBOARD_DATA* r)
{
    ash_session* s = c->custom;
    EnterCriticalSection(&s->lock);
    ash_files* f = &s->files;
    if (c == s->clip && f->peer_locked && r->clipDataId == f->peer_id)
    {
        f->peer_locked = FALSE;
        if (f->pending)
        {
            retire(s, TRUE);
            advance(s, TRUE);
        }
    }
    LeaveCriticalSection(&s->lock);
    return CHANNEL_RC_OK;
}

void ash_files_close(ash_session* s)
{
    s->paste_status = 0;
    s->files.acks = 0;
    ash_files* f = &s->files;
    if (!enabled(f))
        return;
    retire(s, FALSE);
    advance(s, FALSE);
    f->renew = f->caps = f->streams = f->ready = f->locks = FALSE;
    f->transport = FALSE;
    f->descriptor_wait = f->discard = FALSE;
    f->acks = f->awaiting = 0;
    f->proof = ASH_UNKNOWN;
    free(f->used_locks);
    f->used_locks = NULL;
    f->lock_count = 0;
}

void ash_files_bind(ash_session* s)
{
    if (s->to_remote)
        s->clip->ServerFormatListResponse = list_result;
    ash_files* f = &s->files;
    if (!enabled(f))
        return;
    CliprdrClientContext* c = s->clip;
    ash_files_close(s);
    if (c->ClientFormatListResponse != filtered_list)
        f->ack = c->ClientFormatListResponse;
    if (!f->ack || !c->ClientFileContentsRequest || !c->ClientFileContentsResponse ||
        !c->ClientFormatDataRequest || !c->ClientFormatDataResponse)
    {
        f->poison = TRUE;
        return;
    }
    c->ClientFormatListResponse = filtered_list;
    c->ServerCapabilities = server_caps;
    c->ServerFormatListResponse = list_result;
    c->ServerFileContentsRequest = server_read;
    c->ServerFileContentsResponse = server_bytes;
    c->ServerLockClipboardData = peer_lock;
    c->ServerUnlockClipboardData = peer_unlock;
}

ash_file_snapshot ash_file_poll(ash_session* s, uint8_t* data, size_t capacity)
{
    EnterCriticalSection(&s->lock);
    ash_files* f = &s->files;
    if (f->read_until && GetTickCount64() >= f->read_until)
    {
        retire(s, TRUE);
        advance(s, TRUE);
    }
    ash_file_snapshot p = f->mail;
    p.revision = f->revision;
    p.failed = f->failed;
    p.published = f->published;
    if (s->clip && !f->poison)
    {
        int base = f->caps && !f->streams ? ASH_DENIED :
                   (!s->clip_ready ? ASH_NEGOTIATING : ASH_UNKNOWN);
        p.to = f->to ? (f->ready ? f->proof : base) : ASH_UNKNOWN;
        p.transport = f->to && f->ready && f->transport;
        p.from = f->from ? (f->ready ? f->inbound : base) : ASH_UNKNOWN;
    }
    if (f->bytes)
    {
        if (!data || capacity < p.length)
            p.event = ASH_FILE_FAILED;
        else
            memcpy(data, f->bytes, p.length);
    }
    clear_mail(f);
    LeaveCriticalSection(&s->lock);
    return p;
}

static int fetch_list(ash_session* s)
{
    ash_files* f = &s->files;
    CliprdrClientContext* c = s->clip;
    if (!f->from || !f->format || f->inbound != ASH_ALLOWED || f->locked || f->published || f->image)
        return 0;
    if (s->requesting || f->descriptor_wait)
        return -1; /* wait for the preceding anonymous response */
    if (f->locks)
    {
        if (f->next_id == UINT32_MAX)
            return 0;
        CLIPRDR_LOCK_CLIPBOARD_DATA lock = { 0 };
        lock.common.msgType = CB_LOCK_CLIPDATA;
        lock.clipDataId = f->lock_id = ++f->next_id;
        if (c->ClientLockClipboardData(c, &lock) != CHANNEL_RC_OK)
            return 0;
        f->locked = TRUE;
    }
    CLIPRDR_FORMAT_DATA_REQUEST request = { 0 };
    request.common.msgType = CB_FORMAT_DATA_REQUEST;
    request.requestedFormatId = f->format;
    f->descriptor_wait = TRUE;
    return c->ClientFormatDataRequest(c, &request) == CHANNEL_RC_OK;
}

static int publish_formats(ash_session* s, BOOL image)
{
    ash_files* f = &s->files;
    if (!f->to || !f->transport || f->published || f->image || (!image && f->last_format >= 0xfffe))
        return 0;
    if (f->acks || f->descriptor_wait || s->requesting)
        return -1;
    ash_clear_text(s);
    s->superseded = s->requesting;
    s->request_again = FALSE;
    f->format = 0;
    f->inbound = ASH_UNKNOWN;
    if (!f->last_format)
        f->last_format = 0xbfff;
    f->image_offer = image;
    f->remote_image = FALSE;
    f->local_format = image ? ASH_DIB : ++f->last_format;
    CLIPRDR_FORMAT formats[2] = { { f->local_format, NULL } };
    if (!image)
    {
        formats[0].formatName = "FileGroupDescriptorW";
        formats[1].formatId = ++f->last_format;
        formats[1].formatName = "FileContents";
    }
    CLIPRDR_FORMAT_LIST list = { 0 };
    list.common.msgType = CB_FORMAT_LIST;
    list.numFormats = image ? 1 : 2;
    list.formats = formats;
    f->acks = 1;
    f->awaiting = ASH_PUBLICATION;
    if (s->clip->ClientFormatList(s->clip, &list) == CHANNEL_RC_OK)
        return 1;
    f->transport = FALSE;
    f->proof = ASH_UNKNOWN;
    return 0;
}

static int fetch_content(ash_session* s, int op, UINT32 index, UINT32 offset, UINT32 count)
{
    ash_files* f = &s->files;
    if (f->remote_image || !f->from || f->inbound != ASH_ALLOWED || !f->format || f->descriptor_wait ||
        (f->locks && !f->locked) || f->stream || f->next_id == UINT32_MAX ||
        index >= 64 || !count || count > ASH_BLOCK || offset > (256u << 20) - count ||
        (op == ASH_FILE_SIZE && (count != 8 || offset)))
        return 0;
    CLIPRDR_FILE_CONTENTS_REQUEST r = { 0 };
    r.common.msgType = CB_FILECONTENTS_REQUEST;
    r.dwFlags = op == ASH_FILE_SIZE ? FILECONTENTS_SIZE : FILECONTENTS_RANGE;
    r.streamId = f->stream = ++f->next_id;
    r.listIndex = index;
    r.nPositionLow = offset;
    r.cbRequested = f->expected = count;
    r.haveClipDataId = f->locked;
    r.clipDataId = f->locked ? f->lock_id : 0;
    return s->clip->ClientFileContentsRequest(s->clip, &r) == CHANNEL_RC_OK;
}

static int reply(ash_session* s, const BYTE* bytes, size_t len)
{
    ash_files* f = &s->files;
    if (!f->published || !f->pending || (len && !bytes))
        return 0;
    int kind = f->pending;
    if (kind == ASH_FILE_NEED_LIST)
    {
        if (!bytes || len < 4 || len > ASH_MAX_LIST)
            return 0;
        f->pending = 0;
        f->described = send_list_data(s->clip, bytes, (UINT32)len);
        return f->described;
    }
    if (kind == ASH_FILE_NEED_IMAGE)
    {
        if (!valid_dib(bytes, len) || GetTickCount64() >= f->read_until)
            return 0;
        f->pending = 0;
        f->read_until = 0;
        return send_list_data(s->clip, bytes, (UINT32)len);
    }
    if (len > 4u * 1024 * 1024 || len > f->expected || (kind == ASH_FILE_NEED_SIZE && len != 8))
        return 0;
    if (GetTickCount64() >= f->read_until)
        return 0;
    f->pending = 0;
    f->read_until = 0;
    if (!send_content(s->clip, f->pending_stream, bytes ? bytes : (const BYTE*)"", (UINT32)len))
        return 0;
    if (f->queued)
    {
        start_read(f, f->reads[0]);
        --f->queued;
        memmove(f->reads, f->reads + 1, f->queued * sizeof(f->reads[0]));
    }
    return 1;
}

int ash_file_action(ash_session* s, uint32_t revision, int op, uint32_t index,
                    uint32_t offset, uint32_t count, const uint8_t* data, size_t size)
{
    EnterCriticalSection(&s->lock);
    ash_files* f = &s->files;
    int result = 0;
    if (op == ASH_FILE_RESET)
    {
        ash_files_changed(s, NULL);
        /* A control lease must not reuse an anonymous text reply queued
         * behind a canceled file request. */
        s->superseded = s->requesting;
        s->request_again = FALSE;
        f->proof = ASH_UNKNOWN;
        f->transport = FALSE;
        f->awaiting = 0;
        ash_clear_text(s);
        f->renew = index == 0 && f->ready && f->to; /* index 1: shutting down */
        renew_transport(s);
        result = 1;
    }
    else if (revision == f->revision)
    {
        if (op == ASH_FILE_STOP || op == ASH_FILE_REJECT_SOURCE)
        {
            retire(s, TRUE);
            if (op == ASH_FILE_REJECT_SOURCE && f->inbound != ASH_DENIED)
            {
                f->format = 0;
                f->inbound = ASH_UNKNOWN;
            }
            result = 1;
        }
        else if (s->clip && s->clip_ready && f->ready && !f->poison && !f->mail.event)
        {
            switch (op)
            {
                case ASH_FILE_OFFER_IMAGE: result = publish_formats(s, TRUE); break;
                case ASH_FILE_FETCH: result = fetch_list(s); break;
                case ASH_FILE_OFFER: result = publish_formats(s, FALSE); break;
                case ASH_FILE_IMAGE_RANGE:
                    if (f->from && f->remote_image && f->inbound == ASH_ALLOWED && f->image &&
                        !index && count && count <= ASH_BLOCK && offset <= f->image_size &&
                        count <= f->image_size - offset)
                    {
                        receive_bytes(f, ASH_FILE_BYTES, f->image + offset, count);
                        result = f->mail.event == ASH_FILE_BYTES;
                    }
                    break;
                case ASH_FILE_SIZE:
                case ASH_FILE_RANGE: result = fetch_content(s, op, index, offset, count); break;
                case ASH_FILE_REPLY: result = reply(s, data, size); break;
                default: break;
            }
        }
    }
    LeaveCriticalSection(&s->lock);
    return result;
}
