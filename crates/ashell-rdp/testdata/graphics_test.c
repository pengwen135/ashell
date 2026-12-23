/* Synthetic callback chain. No connection or decoder required. */
#include <assert.h>
#include "../graphics.c"

static unsigned calls;
static UINT accepted(RdpgfxClientContext* gfx, const RDPGFX_CAPS_CONFIRM_PDU* p)
{
    assert(gfx && p);
    calls++;
    return CHANNEL_RC_OK;
}

static void picture(RdpgfxClientContext* gfx, UINT16 codec,
                    const FREERDP_DECODE_RESULT* result, UINT64 ns)
{
    assert(gfx && codec && result && ns);
    calls++;
}

/* Synthetic SDK verdicts: the Helper cannot infer IDR or provenance from
 * a generic picture callback. Exercise the real GDI copy and pump gate. */
static gdiGfxSurface surfaces[2];
static BOOL complete_idr[2], contaminated;
static UINT64 damage;
static UINT64 generation(RdpgfxClientContext* gfx)
{
    assert(gfx && gfx->custom);
    return damage;
}
static BOOL trusted(RdpgfxClientContext* gfx)
{
    assert(gfx && gfx->custom);
    return complete_idr[0] && complete_idr[1] && !contaminated;
}

static UINT ids(RdpgfxClientContext* gfx, UINT16** out, UINT16* count)
{
    assert(gfx);
    *out = calloc(2, sizeof(UINT16));
    assert(*out);
    (*out)[1] = 1;
    *count = 2;
    return CHANNEL_RC_OK;
}

static void* get_surface(RdpgfxClientContext* gfx, UINT16 id)
{
    assert(gfx && id < 2);
    return &surfaces[id];
}

int main(void)
{
    ash_session s = { 0 };
    rdpGdi gdi = { 0 };
    RdpgfxClientContext gfx = { 0 };
    rdpAutoDetect a = { 0 };
    InitializeCriticalSection(&s.lock);
    a.context = &s.context;
    s.context.autodetect = &a;
    ash_gfx_network(&s);
    ash_gfx_network(&s);
    rdpNetworkCharacteristicsResult r = { .type = RDP_NETCHAR_RESULT_TYPE_BW_AVG_RTT,
                                           .averageRTT = 93, .bandwidth = 3100 };
    assert(a.NetworkCharacteristicsResult(&a, 0, 1, &r));
    assert(s.graphics.measured && s.graphics.rtt == 93 && s.graphics.bandwidth == 3100);
    assert(!ash_gfx_filter(TRUE) && ash_gfx_filter(FALSE));
    gdi.context = &s.context;
    gfx.custom = &gdi;
    s.confirm = accepted;
    s.decode = picture;
    s.graphics.probe = 7;
    RDPGFX_CAPSET caps = { .version = RDPGFX_CAPVERSION_106 };
    RDPGFX_CAPS_CONFIRM_PDU p = { .capsSet = &caps };
    assert(confirm(&gfx, &p) == CHANNEL_RC_OK && s.graphics.caps == caps.version);
    FREERDP_DECODE_RESULT result = { .status = FREERDP_DECODE_NO_PICTURE, .backend = "MediaFoundation-D3D11" };
    decoded(&gfx, RDPGFX_CODECID_AVC420, &result, 1);
    assert(!s.graphics.decoder && !s.graphics.pictures);
    result.status = FREERDP_DECODE_PICTURE;
    decoded(&gfx, RDPGFX_CODECID_AVC444v2, &result, 1);
    assert(s.graphics.decoder == 2 && s.graphics.pictures == 1 && s.graphics.codec == 444);
    result.backend = "MediaFoundation";
    decoded(&gfx, RDPGFX_CODECID_AVC420, &result, 1);
    assert(s.graphics.decoder == 1 && s.graphics.pictures == 1 && s.graphics.codec == 420);
    result.status = FREERDP_DECODE_FAILED;
    decoded(&gfx, RDPGFX_CODECID_AVC420, &result, 1);
    assert(s.graphics.failed && !s.graphics.decoder && calls == 5);
    result.backend = "MediaFoundation-Software";
    result.status = FREERDP_DECODE_PICTURE;
    decoded(&gfx, RDPGFX_CODECID_AVC420, &result, 1);
    assert(s.graphics.recovery == ASH_GFX_FAILED && s.graphics.failed && calls == 6);
    assert(s.graphics.decoder == 1 && s.graphics.codec == 420);
    assert(ash_gfx_no_avc_filter() == ~cap8_bit());
    InitializeCriticalSection(&gfx.mux);
    gfx.GetSurfaceIds = ids;
    gfx.GetSurfaceData = get_surface;
    s.context.gdi = &gdi;
    s.gfx = &gfx;
    gfx.DecodeResult = decoded;
    BYTE primary[64 * 16 * 4] = { 0 };
    BYTE src[2][32 * 16 * 4] = { 0 };
    gdi.width = 64;
    gdi.height = 16;
    gdi.stride = 64 * 4;
    gdi.primary_buffer = primary;
    gdi.dstFormat = PIXEL_FORMAT_RGBX32;
    for (UINT16 i = 0; i < 2; ++i)
    {
        memset(src[i], 7 + i, sizeof(src[i]));
        surfaces[i] = (gdiGfxSurface){ .surfaceId = i, .width = 32, .height = 16,
            .mappedWidth = 32, .mappedHeight = 16, .data = src[i], .scanline = 128,
            .format = PIXEL_FORMAT_BGRX32, .outputMapped = TRUE, .outputOriginX = i * 32,
            .outputTargetWidth = 32, .outputTargetHeight = 16 };
    }
    ash_blit copied[2] = { 0 };
    /* FAILED followed by complete software IDR before the first pump. */
    complete_idr[0] = complete_idr[1] = TRUE;
    damage = 1;
    assert(checkpoint(&s, generation).recovery == ASH_GFX_FAILED);
#if !defined(ASHELL_GFX_RECOVERY_V1) || !defined(ASHELL_GFX_DAMAGE_V1)
    assert(ash_gfx_recover(&s, 64, 16, copied, 2) < 0);
#endif
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 2);
    assert(copied[0].x == 0 && copied[1].x == 32 && copied[1].w == 32 && copied[1].h == 16);
    assert(primary[0] == 7 && primary[sizeof(primary) - 4] == 8);
    assert(ash_gfx_resume(&s) && !s.graphics.failed && !ash_gfx_resume(&s));

    /* An ordinary StartFrame makes the SDK verdict temporarily false.
     * It must not restart recovery without a generation change. */
    gdi.inGfxFrame = TRUE;
    assert(checkpoint(&s, generation).recovery == ASH_GFX_NORMAL);
    gdi.inGfxFrame = FALSE;

    /* CacheToSurface rejected after recovery, without DecodeResult. */
    contaminated = TRUE;
    damage++;
    memset(primary, 0, sizeof(primary));
    assert(checkpoint(&s, generation).recovery == ASH_GFX_FAILED);
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 0 && !ash_gfx_resume(&s));
    damage++; /* Another rejected copy while quarantined. */
    assert(checkpoint(&s, generation).recovery == ASH_GFX_FAILED);
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 0 && primary[0] == 0);
    contaminated = FALSE;
    assert(checkpoint(&s, generation).recovery == ASH_GFX_FAILED);
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 2 && ash_gfx_resume(&s));
    assert(primary[0] == 7 && primary[sizeof(primary) - 4] == 8);
    assert(checkpoint(&s, generation).recovery == ASH_GFX_NORMAL);

    /* Rejection and repair both happened before the next pump sample.
     * No negative verdict is visible, but the old primary is obsolete. */
    damage++;
    memset(primary, 0, sizeof(primary));
    assert(trusted(&gfx) && calls == 6);
    assert(checkpoint(&s, generation).recovery == ASH_GFX_FAILED);
    assert(!ash_gfx_resume(&s));
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 2 && ash_gfx_resume(&s));
    assert(primary[0] == 7 && primary[sizeof(primary) - 4] == 8);
    assert(checkpoint(&s, generation).recovery == ASH_GFX_NORMAL);

    /* Later dispatches: another surface's picture, an incomplete IDR,
     * contamination and an open frame all keep output quarantined. */
    result.status = FREERDP_DECODE_FAILED;
    decoded(&gfx, RDPGFX_CODECID_AVC444, &result, 1);
    complete_idr[0] = FALSE;
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 0);
    result.status = FREERDP_DECODE_PICTURE;
    decoded(&gfx, RDPGFX_CODECID_AVC420, &result, 1);
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 0 && !ash_gfx_resume(&s));
    complete_idr[0] = TRUE;
    contaminated = TRUE;
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 0);
    contaminated = FALSE;
    gdi.inGfxFrame = TRUE;
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 0);
    gdi.inGfxFrame = FALSE;
    assert(redraw(&s, 64, 16, copied, 1, trusted) < 0 && !ash_gfx_resume(&s));
    assert(redraw(&s, 64, 16, copied, 2, trusted) == 2 && ash_gfx_resume(&s));
    result.status = FREERDP_DECODE_FAILED;
    decoded(&gfx, RDPGFX_CODECID_AVC444, &result, 1);
    caps.version = RDPGFX_CAPVERSION_8;
    caps.length = 4;
    assert(confirm(&gfx, &p) == CHANNEL_RC_OK && s.graphics.recovery == ASH_GFX_FATAL);
    assert(redraw(&s, 64, 16, copied, 2, trusted) < 0 && !ash_gfx_resume(&s));
    DeleteCriticalSection(&gfx.mux);
    DeleteCriticalSection(&s.lock);
    return 0;
}
