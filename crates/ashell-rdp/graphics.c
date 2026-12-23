//go:build cgo

#include "native.h"
#include <freerdp/gdi/gfx.h>
#include <freerdp/codec/color.h>
#include <freerdp/gdi/gdi.h>
#include <winpr/wtsapi.h>
#if defined(_WIN32) && defined(ASHELL_GFX_V1)
#include <winpr/wlog.h>
#include <stdio.h>

/* One Helper per connection. Keep only numeric evidence from the pinned
 * decoder. Neither arbitrary log text nor a session pointer survives here. */
static SRWLOCK evidence_lock = SRWLOCK_INIT;
static UINT64 adapter_luid;
static UINT32 first_subresource;
static BOOL codec_message(const wLogMessage* msg)
{
    unsigned hi, lo, index, pictures;
    if (msg && msg->TextString &&
        sscanf(msg->TextString, "D3D11 NV12 adapter=%8x:%8x subresource=%u pictures=%u",
               &hi, &lo, &index, &pictures) == 4 && pictures == 1)
    {
        AcquireSRWLockExclusive(&evidence_lock);
        adapter_luid = ((UINT64)hi << 32) | lo;
        first_subresource = index;
        ReleaseSRWLockExclusive(&evidence_lock);
    }
    return TRUE;
}
#endif

UINT32 ash_gfx_probe(void)
{
#if defined(_WIN32) && defined(ASHELL_GFX_V1)
    wLog* log = WLog_Get("com.freerdp.codec");
    wLogCallbacks sink = { .message = codec_message };
    if (log && WLog_SetLogAppenderType(log, WLOG_APPENDER_CALLBACK) &&
        WLog_ConfigureAppender(WLog_GetLogAppender(log), "callbacks", &sink))
        WLog_SetLogLevel(log, WLOG_INFO);
    return ashell_gfx_probe() & 7u;
#else
    return 0;
#endif
}

static UINT32 cap8_bit(void)
{
    /* rdpgfx_is_capability_filtered indexes the compiled capList, not
     * the wire versions. Keep only 8 and 8.1 on the 420-only path. */
    unsigned shift = 0;
#ifdef WITH_GFX_AV1
    ++shift;
#endif
#ifdef WITH_GFX_AV2
    ++shift;
#endif
    return 1u << shift;
}

UINT32 ash_gfx_no_avc_filter(void)
{
    return ~cap8_bit();
}

UINT32 ash_gfx_filter(BOOL avc444)
{
    return avc444 ? 0 : ~(3u * cap8_bit());
}

static BOOL network(rdpAutoDetect* a, RDP_TRANSPORT_TYPE transport, UINT16 seq,
                    const rdpNetworkCharacteristicsResult* result)
{
    ash_session* s = (ash_session*)a->context;
    if (s->net_result && !s->net_result(a, transport, seq, result))
        return FALSE;
    if (result && (result->type == RDP_NETCHAR_RESULT_TYPE_BASE_RTT_AVG_RTT ||
                   result->type == RDP_NETCHAR_RESULT_TYPE_BW_AVG_RTT ||
                   result->type == RDP_NETCHAR_RESULT_TYPE_BASE_RTT_BW_AVG_RTT))
    {
        EnterCriticalSection(&s->lock);
        s->graphics.measured = 1;
        s->graphics.rtt = result->averageRTT;
        s->graphics.bandwidth = result->type == RDP_NETCHAR_RESULT_TYPE_BASE_RTT_AVG_RTT ?
                                0 : result->bandwidth;
        LeaveCriticalSection(&s->lock);
    }
    return TRUE;
}

void ash_gfx_network(ash_session* s)
{
    rdpAutoDetect* a = s->context.autodetect;
    if (a && a->NetworkCharacteristicsResult != network)
    {
        s->net_result = a->NetworkCharacteristicsResult;
        a->NetworkCharacteristicsResult = network;
    }
}

static UINT confirm(RdpgfxClientContext* gfx, const RDPGFX_CAPS_CONFIRM_PDU* p)
{
    rdpGdi* gdi = gfx->custom;
    ash_session* s = (ash_session*)gdi->context;
    UINT rc = s->confirm ? s->confirm(gfx, p) : CHANNEL_RC_OK;
    if (rc == CHANNEL_RC_OK && p && p->capsSet)
    {
        EnterCriticalSection(&s->lock);
        /* CapsConfirm alone says nothing about cached or damaged pixels. */
        if (s->graphics.recovery != ASH_GFX_NORMAL)
            s->graphics.recovery = ASH_GFX_FATAL;
        s->graphics.caps = p->capsSet->version;
        s->graphics.codec = s->graphics.decoder = 0;
        LeaveCriticalSection(&s->lock);
    }
    return rc;
}

static void decoded(RdpgfxClientContext* gfx, UINT16 codec,
                    const FREERDP_DECODE_RESULT* result, UINT64 ns)
{
    rdpGdi* gdi = gfx->custom;
    ash_session* s = (ash_session*)gdi->context;
    if (s->decode)
        s->decode(gfx, codec, result, ns);
    if (!result || (codec != RDPGFX_CODECID_AVC420 && codec != RDPGFX_CODECID_AVC444 &&
                    codec != RDPGFX_CODECID_AVC444v2))
        return;
    EnterCriticalSection(&s->lock);
    ash_graphics* g = &s->graphics;
    /* Keep observing later software pictures even in this same poll.
     * A picture does not identify which surface (or references) recovered. */
    if (g->recovery == ASH_GFX_FATAL || g->recovery == ASH_GFX_SYNC)
        g->recovery = ASH_GFX_FATAL;
    else if (result->status == FREERDP_DECODE_PICTURE)
    {
        const char* name = result->backend;
        g->codec = codec == RDPGFX_CODECID_AVC420 ? 420 : 444;
        g->decoder = 0;
        if (g->recovery == ASH_GFX_NORMAL)
            g->failed = 0;
        if (name && (g->probe & 4) && !strcmp(name, "MediaFoundation-D3D11"))
        {
            g->decoder = 2;
            if (g->pictures < UINT32_MAX)
                ++g->pictures;
        }
        else if (name && (!strcmp(name, "MediaFoundation") || !strcmp(name, "OpenH264") ||
                          !strcmp(name, "MediaFoundation-Software")))
            g->decoder = 1;
    }
    else if (result->status == FREERDP_DECODE_FAILED)
    {
        g->failed = 1;
        g->recovery = ASH_GFX_FAILED;
        g->codec = g->decoder = 0;
    }
    LeaveCriticalSection(&s->lock);
}

/* Synchronous DVC pump only, between dispatches, never from DecodeResult.
 * The SDK owns reference/cache provenance. Its answer is scoped to this
 * exact context and is only usable after EndFrame. No speculative second
 * CapsAdvertise: it cannot invalidate old surfaces or cache entries. */
typedef BOOL (*recovery_query)(RdpgfxClientContext*);

static int redraw(ash_session* s, int width, int height, ash_blit* copied,
                  UINT32 capacity, recovery_query recovered)
{
    RdpgfxClientContext* gfx = s->gfx;
    rdpGdi* gdi = s->context.gdi;
    if (!gfx || !gdi || gdi->context != &s->context || gfx->custom != gdi || !recovered || !copied ||
        !gfx->GetSurfaceIds || !gfx->GetSurfaceData ||
        s->graphics.recovery != ASH_GFX_FAILED ||
        width != gdi->width || height != gdi->height || width < 1 || height < 1 ||
        width > 8192 || height > 8192 || !gdi->primary_buffer ||
        gdi->dstFormat != PIXEL_FORMAT_RGBX32 || gdi->stride < (UINT32)width * 4)
        return -1;
    if (gdi->inGfxFrame || gdi->suppressOutput || !recovered(gfx))
        return 0;

    /* Repopulate the primary from verified output surfaces, not from the
     * possibly stale primary or the bounding box of invalid regions.
     * As in gdi_UpdateSurfaces, keep the mapping stable until all copies
     * finish. Report only destinations that were actually written. */
    UINT16* ids = NULL;
    UINT16 count = 0;
    int n = 0;
    /* A normal desktop maps a partition of the output. Bound work even
     * if a peer maps many large surfaces onto the same destination. */
    UINT64 remaining = (UINT64)width * height;
    EnterCriticalSection(&gfx->mux);
    if (gfx->GetSurfaceIds(gfx, &ids, &count) != CHANNEL_RC_OK || !ids || !count)
        goto fail;
    for (UINT32 i = 0; i < count; i++)
    {
        gdiGfxSurface* v = gfx->GetSurfaceData(gfx, ids[i]);
        if (!v || v->surfaceId != ids[i])
            goto fail;
        if (!v->outputMapped)
            continue;
        const UINT32 x = v->outputOriginX, y = v->outputOriginY;
        const UINT32 w = v->outputTargetWidth, h = v->outputTargetHeight;
        if ((UINT32)n >= capacity || !v->data || !w || !h || !v->mappedWidth || !v->mappedHeight ||
            v->mappedWidth > v->width || v->mappedHeight > v->height ||
            v->mappedWidth > UINT16_MAX || v->mappedHeight > UINT16_MAX ||
            v->scanline < v->mappedWidth * 4 ||
            (v->format != PIXEL_FORMAT_BGRX32 && v->format != PIXEL_FORMAT_BGRA32) ||
            x >= (UINT32)width || y >= (UINT32)height ||
            w > (UINT32)width - x || h > (UINT32)height - y || (UINT64)w * h > remaining)
            goto fail;
        remaining -= (UINT64)w * h;
        if (!freerdp_image_scale(gdi->primary_buffer, gdi->dstFormat, gdi->stride,
                                 x, y, w, h, v->data, v->format, v->scanline,
                                 0, 0, v->mappedWidth, v->mappedHeight))
            goto fail;
        copied[n++] = (ash_blit){ x, y, w, h };
    }
    if (!n)
        goto fail;
    s->graphics.recovery = ASH_GFX_SYNC;
    goto done;
fail:
    n = -1;
done:
    free(ids);
    LeaveCriticalSection(&gfx->mux);
    return n;
}

int ash_gfx_recover(ash_session* s, int width, int height, ash_blit* copied, UINT32 capacity)
{
#if defined(ASHELL_GFX_RECOVERY_V1) && defined(ASHELL_GFX_DAMAGE_V1)
    return redraw(s, width, height, copied, capacity, ashell_gfx_recovered);
#else
    return redraw(s, width, height, copied, capacity, NULL);
#endif
}

/* The pump checked complete destination coverage for this single redraw.
 * No SDK dispatch is permitted between redraw and this transition. */
int ash_gfx_resume(ash_session* s)
{
    if (s->graphics.recovery != ASH_GFX_SYNC)
        return 0;
    s->graphics.recovery = ASH_GFX_NORMAL;
    s->graphics.failed = 0;
    return 1;
}

void ash_gfx_disconnect(ash_session* s)
{
    RdpgfxClientContext* gfx = s->gfx;
    if (!gfx)
        return;
    if (s->graphics.recovery != ASH_GFX_NORMAL)
        s->graphics.recovery = ASH_GFX_FATAL;
    gfx->CapsConfirm = s->confirm;
    gfx->DecodeResult = s->decode;
    s->gfx = NULL;
    s->graphics.caps = s->graphics.codec = s->graphics.decoder = 0;
    gdi_graphics_pipeline_uninit(s->context.gdi, gfx);
}

void ash_gfx_connect(ash_session* s, RdpgfxClientContext* gfx)
{
    if (s->gfx == gfx)
        return;
    ash_gfx_disconnect(s);
    if (!s->context.gdi || !gfx)
        return;
    s->gfx = gfx;
    s->gfx_damage_generation = 0;
    s->confirm = gfx->CapsConfirm;
    s->decode = gfx->DecodeResult;
    if (!gdi_graphics_pipeline_init(s->context.gdi, gfx))
    {
        /* 3.35.0 installs callbacks and initializes mux before codec setup.
         * Callbacks reject NULL codecs. Keep mux alive until channel_down. */
        s->graphics.failed = 1;
        return;
    }
    gfx->CapsConfirm = confirm;
    gfx->DecodeResult = decoded;
}

typedef UINT64 (*damage_query)(RdpgfxClientContext*);

/* Only the synchronous graphics pump owns gfx between dispatches. Query
 * outside s->lock: SDK callbacks may take that lock while holding gfx->mux.
 * A normal open frame is not damage. Conversely a complete IDR in this
 * same dispatch cannot erase an intervening rejected cache/surface copy. */
static ash_graphics checkpoint(ash_session* s, damage_query generation)
{
    RdpgfxClientContext* gfx = s->gfx;
    if (generation && gfx && gfx->custom && gfx->custom == s->context.gdi)
    {
        const UINT64 current = generation(gfx);
        EnterCriticalSection(&s->lock);
        if (s->gfx == gfx && current != s->gfx_damage_generation)
        {
            s->gfx_damage_generation = current;
            s->graphics.failed = 1;
            /* An existing quarantine keeps its original deadline. */
            if (s->graphics.recovery != ASH_GFX_FATAL)
                s->graphics.recovery = ASH_GFX_FAILED;
        }
        LeaveCriticalSection(&s->lock);
    }
    return ash_graphics_snapshot(s);
}

ash_graphics ash_gfx_checkpoint(ash_session* s)
{
#ifdef ASHELL_GFX_DAMAGE_V1
    return checkpoint(s, ashell_gfx_damage_generation);
#else
    return checkpoint(s, NULL);
#endif
}

ash_graphics ash_graphics_snapshot(ash_session* s)
{
    EnterCriticalSection(&s->lock);
    ash_graphics result = s->graphics;
#if defined(_WIN32) && defined(ASHELL_GFX_V1)
    if (result.decoder == 2)
    {
        AcquireSRWLockShared(&evidence_lock);
        result.adapter = adapter_luid;
        result.subresource = first_subresource;
        ReleaseSRWLockShared(&evidence_lock);
    }
#endif
    LeaveCriticalSection(&s->lock);
    return result;
}
