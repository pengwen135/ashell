//go:build cgo

#include "native.h"
#include "_cgo_export.h"
#include <freerdp/event.h>
#include <freerdp/channels/channels.h>
#include <freerdp/settings.h>
#include <freerdp/channels/rdpdr.h>
#ifdef _WIN32
#include <windows.h>
#endif

enum { FORMAT_UNICODE_TEXT = 13 };

uint32_t ash_clip_sequence(void)
{
#ifdef _WIN32
    return GetClipboardSequenceNumber();
#else
    return 0;
#endif
}

static void observe_list(ash_session* s, UINT32 sequence)
{
    if (s->text_offer != UINT64_MAX)
        ++s->text_offer;
    else
        sequence = 0;
    s->text_offer_sequence = sequence;
    goClipboardOffer(s->token, s->text_offer, sequence);
}

void ash_track_text(ash_session* s)
{
    s->observe_list = observe_list;
}

static UINT display_caps(DispClientContext* d, UINT32 monitors, UINT32 a, UINT32 b)
{
    ash_session* s = d->custom;
    EnterCriticalSection(&s->lock);
    if (d == s->display)
        s->max_area = monitors && d->SendMonitorLayout ? (UINT64)a*b : 0;
    LeaveCriticalSection(&s->lock);
    return CHANNEL_RC_OK;
}

int ash_layout(ash_session* s, int width, int height)
{
    DISPLAY_CONTROL_MONITOR_LAYOUT layout = { 0 };
    layout.Flags = DISPLAY_CONTROL_MONITOR_PRIMARY;
    layout.Width = (UINT32)width & ~1u;
    layout.Height = (UINT32)height;
    layout.PhysicalWidth = layout.Width * 254 / 960;
    layout.PhysicalHeight = layout.Height * 254 / 960;
    layout.DesktopScaleFactor = layout.DeviceScaleFactor = 100;
    int ok = 0;
    EnterCriticalSection(&s->lock);
    if (s->display && s->display->SendMonitorLayout &&
        (UINT64)layout.Width * layout.Height <= s->max_area)
        ok = s->display->SendMonitorLayout(s->display, 1, &layout) == CHANNEL_RC_OK;
    LeaveCriticalSection(&s->lock);
    return ok;
}

void ash_clear_text(ash_session* s)
{
    s->paste_status = 0;
    volatile BYTE* p = s->text;
    for (UINT32 i = 0; i < s->text_size; i++)
        p[i] = 0;
    free(s->text);
    s->text = NULL;
    s->text_size = 0;
}

static UINT announce(ash_session* s, BOOL initial)
{
    CLIPRDR_FORMAT format = { FORMAT_UNICODE_TEXT, NULL };
    CLIPRDR_FORMAT_LIST list = { 0 };
    list.common.msgType = CB_FORMAT_LIST;
    if (s->to_remote && s->text && !goCancelled(s->token))
    {
        list.numFormats = 1;
        list.formats = &format;
    }
    /* Reserve before sending, including for synchronous SDK callbacks. */
    ash_files_announced(s, initial, CHANNEL_RC_OK);
    UINT rc = s->clip->ClientFormatList(s->clip, &list);
    if (rc != CHANNEL_RC_OK)
        s->files.poison = TRUE;
    return rc;
}

static UINT monitor_ready(CliprdrClientContext* c, const CLIPRDR_MONITOR_READY* ready)
{
    (void)ready;
    ash_session* s = c->custom;
    CLIPRDR_GENERAL_CAPABILITY_SET general = {
        CB_CAPSTYPE_GENERAL, CB_CAPSTYPE_GENERAL_LEN, CB_CAPS_VERSION_2, CB_USE_LONG_FORMAT_NAMES
    };
    CLIPRDR_CAPABILITIES caps = { 0 };
    caps.common.msgType = CB_CLIP_CAPS;
    caps.cCapabilitiesSets = 1;
    caps.capabilitySets = (CLIPRDR_CAPABILITY_SET*)&general;
    EnterCriticalSection(&s->lock);
    if (c != s->clip)
    {
        LeaveCriticalSection(&s->lock);
        return CHANNEL_RC_OK;
    }
    if (s->paste_status)
        ash_clear_text(s);
    ash_files_changed(s, NULL);
    general.generalFlags |= ash_files_flags(s);
    UINT rc = c->ClientCapabilities(c, &caps);
    if (rc == CHANNEL_RC_OK && c == s->clip)
    {
        rc = announce(s, TRUE);
        s->clip_ready = rc == CHANNEL_RC_OK;
    }
    LeaveCriticalSection(&s->lock);
    return rc;
}

static int publish_text(ash_session* s, const uint8_t* data, size_t length, BOOL paste, BOOL sync)
{
    if (!data || length < 2 || length > 524290 || (length & 1))
        return 0;
    int ok = 0;
    EnterCriticalSection(&s->lock);
    /* Serialize the final check with server_list, before clearing the remote
     * request or inbox. A failed sequence lookup cannot prove a newer copy. */
    if (sync && s->text_offer_sequence)
    {
        const UINT32 current = ash_clip_sequence();
        if (!current || current == s->text_offer_sequence)
        {
            LeaveCriticalSection(&s->lock);
            return 0;
        }
    }
    /* No format ACK carries an ID. Never arm B while any A is unaccounted for. */
    if (s->to_remote && s->clip && s->clip_ready && !goCancelled(s->token) &&
        (!sync || (!s->files.peer_locked && !s->files.locked && !s->files.pending)) &&
        (!paste || ((!s->files.acks || sync) && !s->files.poison && !s->files.renew && !s->files.awaiting &&
                    !s->paste_status && s->clip->ServerFormatListResponse)))
    {
        BYTE* copy = malloc(length);
        if (copy)
        {
            memcpy(copy, data, length);
            ash_clear_text(s);
            s->text = copy;
            s->text_size = (UINT32)length;
            s->superseded = s->requesting;
            s->request_again = FALSE;
            if (sync)
                goLocalCopy(s->token); /* serialized with server_data */
            ash_files_changed(s, NULL);
            /* A newer copy can replace an unacknowledged one. Do not
             * advertise or serve it until the anonymous response drains. */
            s->paste_status = sync && s->files.acks ? 3 : (paste ? 1 : 0);
            ok = s->paste_status == 3 || announce(s, FALSE) == CHANNEL_RC_OK;
            if (!ok)
                ash_clear_text(s);
        }
    }
    LeaveCriticalSection(&s->lock);
    return ok;
}

int ash_clipboard(ash_session* s, const uint8_t* data, size_t length)
{
    return publish_text(s, data, length, FALSE, FALSE);
}

void ash_reset_text(ash_session* s)
{
    EnterCriticalSection(&s->lock);
    s->superseded = s->requesting;
    s->request_again = FALSE;
    ash_clear_text(s);
    LeaveCriticalSection(&s->lock);
}

int ash_paste_begin(ash_session* s, const uint8_t* data, size_t length)
{
    return publish_text(s, data, length, TRUE, FALSE);
}

int ash_publish_begin(ash_session* s, const uint8_t* data, size_t length)
{
    return publish_text(s, data, length, TRUE, TRUE);
}

/* Pump only. Claim once under the channel lock, then send input outside it.
 * Cancellation leaves the outstanding anonymous ACK in the drain count. */
int ash_paste_status(ash_session* s, int action)
{
    EnterCriticalSection(&s->lock);
    int status = s->paste_status;
    if (!s->clip || !s->clip_ready || !s->to_remote || !s->text ||
        s->files.poison || goCancelled(s->token))
        status = -1;
    if (status == 3 && action == 0)
    {
        status = 1;
        if (!s->files.acks && !s->files.awaiting && !s->files.renew)
        {
            s->paste_status = 1;
            status = announce(s, FALSE) == CHANNEL_RC_OK ? s->paste_status : -1;
        }
    }
    /* -2 retires a just-claimed publication whose fence changed. */
    if (action == -2 || (action < 0 && s->paste_status))
        ash_clear_text(s);
    else if (action > 0 && status == 2)
        s->paste_status = 0;
    LeaveCriticalSection(&s->lock);
    return status;
}

static UINT server_request(CliprdrClientContext* c, const CLIPRDR_FORMAT_DATA_REQUEST* req)
{
    ash_session* s = c->custom;
    CLIPRDR_FORMAT_DATA_RESPONSE rsp = { 0 };
    rsp.common.msgType = CB_FORMAT_DATA_RESPONSE;
    rsp.common.msgFlags = CB_RESPONSE_FAIL;
    rsp.requestedFormatData = (const BYTE*)"";
    EnterCriticalSection(&s->lock);
    if (c != s->clip || (!s->to_remote && !s->files.to) ||
        (!goCancelled(s->token) && ash_files_requested(s, req->requestedFormatId)))
    {
        LeaveCriticalSection(&s->lock);
        return CHANNEL_RC_OK;
    }
    if (s->to_remote && s->clip_ready && !goCancelled(s->token) &&
        s->paste_status != 3 && s->paste_status >= 0 &&
        req->requestedFormatId == FORMAT_UNICODE_TEXT && s->text && c == s->clip)
    {
        rsp.common.msgFlags = CB_RESPONSE_OK;
        rsp.common.dataLen = s->text_size;
        rsp.requestedFormatData = s->text;
    }
    UINT rc = c->ClientFormatDataResponse(c, &rsp);
    LeaveCriticalSection(&s->lock);
    return rc;
}

static UINT request_text(ash_session* s)
{
    if (!s->from_remote || !s->clip || !s->clip_ready || goCancelled(s->token))
        return CHANNEL_RC_OK;
    CLIPRDR_FORMAT_DATA_REQUEST req = { 0 };
    req.common.msgType = CB_FORMAT_DATA_REQUEST;
    req.requestedFormatId = FORMAT_UNICODE_TEXT;
    s->superseded = FALSE;
    s->text_request = s->text_offer;
    s->requesting = TRUE;
    UINT rc = s->clip->ClientFormatDataRequest(s->clip, &req);
    if (rc != CHANNEL_RC_OK)
        s->requesting = FALSE;
    return rc;
}

static UINT server_list(CliprdrClientContext* c, const CLIPRDR_FORMAT_LIST* list)
{
    ash_session* s = c->custom;
    /* Capture before format inspection, channel lock contention and ACK.
     * A deferred request must never recapture a newer local copy. */
    const UINT32 sequence = s->observe_list ? ash_clip_sequence() : 0;
    BOOL text = FALSE;
    for (UINT32 i = 0; s->from_remote && !text && i < list->numFormats; i++)
        if (list->formats[i].formatId == FORMAT_UNICODE_TEXT &&
            ((!s->files.to && !s->files.from) || !list->formats[i].formatName || !*list->formats[i].formatName))
            text = TRUE;
    CLIPRDR_FORMAT_LIST_RESPONSE rsp = { 0 };
    rsp.common.msgType = CB_FORMAT_LIST_RESPONSE;
    rsp.common.msgFlags = CB_RESPONSE_OK;
    EnterCriticalSection(&s->lock);
    if (c != s->clip)
    {
        LeaveCriticalSection(&s->lock);
        return CHANNEL_RC_OK;
    }
    const UINT64 previous = s->text_offer;
    ash_clear_text(s);
    ash_files_changed(s, list);
    /* Retiring file requests may reenter the channel with a newer list. */
    if (c != s->clip || previous != s->text_offer)
    {
        LeaveCriticalSection(&s->lock);
        return CHANNEL_RC_OK;
    }
    if (s->files.format) /* A file offer may also contain a display label. */
        text = FALSE;
    if (s->observe_list)
        s->observe_list(s, text ? sequence : 0);
    const UINT64 offer = s->text_offer;
    pcCliprdrClientFormatListResponse ack = s->files.ack ? s->files.ack : c->ClientFormatListResponse;
    UINT rc = ack(c, &rsp);
    /* CLIPRDR responses have no request id. Discard the old response before
       asking for a replacement if the owner changes mid-request. */
    if (offer != s->text_offer || c != s->clip)
    {
        LeaveCriticalSection(&s->lock);
        return rc;
    }
    if (s->requesting || s->files.descriptor_wait)
    {
        s->superseded = TRUE;
        s->request_again = text;
    }
    else if (text && rc == CHANNEL_RC_OK && c == s->clip)
        rc = request_text(s);
    LeaveCriticalSection(&s->lock);
    return rc;
}

static UINT server_data(CliprdrClientContext* c, const CLIPRDR_FORMAT_DATA_RESPONSE* rsp)
{
    ash_session* s = c->custom;
    UINT rc = CHANNEL_RC_OK;
    EnterCriticalSection(&s->lock);
    if (c == s->clip && ash_files_descriptor(s, rsp))
    {
        if (s->request_again)
        {
            s->request_again = FALSE;
            rc = request_text(s);
        }
    }
    else if (s->from_remote && s->clip_ready && s->requesting && c == s->clip && !goCancelled(s->token))
    {
        if (!s->superseded && s->text_request == s->text_offer && rsp->common.msgFlags == CB_RESPONSE_OK &&
            rsp->requestedFormatData && rsp->common.dataLen <= 524290)
            goClipboard(s->token, s->text_request, (uint8_t*)rsp->requestedFormatData, rsp->common.dataLen);
        s->requesting = s->superseded = FALSE;
        if (s->request_again)
        {
            s->request_again = FALSE;
            rc = request_text(s);
        }
    }
    LeaveCriticalSection(&s->lock);
    return rc;
}

static void channel_up(void* ctx, const ChannelConnectedEventArgs* e)
{
    ash_session* s = ctx;
    if (!e->pInterface)
        return;
    EnterCriticalSection(&s->lock);
    if (strcmp(e->name, RDPGFX_DVC_CHANNEL_NAME) == 0)
        ash_gfx_connect(s, e->pInterface);
    else if (strcmp(e->name, DISP_DVC_CHANNEL_NAME) == 0)
    {
        s->max_area = 0;
        s->display = e->pInterface;
        s->display->custom = s;
        s->display->DisplayControlCaps = display_caps;
    }
    else if (strcmp(e->name, CLIPRDR_SVC_CHANNEL_NAME) == 0 &&
             freerdp_settings_get_bool(s->context.settings, FreeRDP_RedirectClipboard))
    {
        CliprdrClientContext* c = e->pInterface;
        s->clip_ready = FALSE;
        s->clip = c;
        c->custom = s;
        c->MonitorReady = monitor_ready;
        c->ServerFormatList = server_list;
        c->ServerFormatDataRequest = server_request;
        c->ServerFormatDataResponse = server_data;
        ash_files_bind(s);
    }
    LeaveCriticalSection(&s->lock);
}

static void channel_down(void* ctx, const ChannelDisconnectedEventArgs* e)
{
    ash_session* s = ctx;
    EnterCriticalSection(&s->lock);
    if (strcmp(e->name, RDPGFX_DVC_CHANNEL_NAME) == 0 &&
        (!e->pInterface || e->pInterface == s->gfx))
        ash_gfx_disconnect(s);
    else if (strcmp(e->name, DISP_DVC_CHANNEL_NAME) == 0)
    {
        s->display = NULL;
        s->max_area = 0;
    }
    else if (strcmp(e->name, RDPDR_SVC_CHANNEL_NAME) == 0)
    {
        map_retire(&s->mapping, s->token, ASH_UNKNOWN);
        s->drive_state = ASH_UNKNOWN;
    }
    else if (strcmp(e->name, CLIPRDR_SVC_CHANNEL_NAME) == 0 &&
             (!e->pInterface || e->pInterface == s->clip))
    {
        ash_files_close(s);
        s->clip = NULL;
        s->clip_ready = s->requesting = s->superseded = s->request_again = FALSE;
        ash_clear_text(s);
    }
    LeaveCriticalSection(&s->lock);
}

ash_capabilities ash_snapshot(ash_session* s)
{
    EnterCriticalSection(&s->lock);
    ash_capabilities caps = {
        .drive = s->drive_state,
        .clip = !s->clip || !(s->to_remote || s->from_remote) ? ASH_UNKNOWN :
                s->clip_ready ? ASH_ALLOWED : ASH_NEGOTIATING,
        .display = !s->display ? ASH_UNKNOWN :
                   s->max_area ? ASH_ALLOWED : ASH_NEGOTIATING,
    };
    LeaveCriticalSection(&s->lock);
    return caps;
}

BOOL ash_subscribe(ash_session* s)
{
    return PubSub_SubscribeChannelConnected(s->context.pubSub, channel_up) >= 0 &&
           PubSub_SubscribeChannelDisconnected(s->context.pubSub, channel_down) >= 0;
}
