/* Included only in the isolated peer, after channels.h. DISP runs on a
 * channel thread. Only the peer event loop may initiate reactivation. */
static volatile LONG pending_width;
static unsigned phase, input_step;
static UINT32 width = 256;

static UINT request_layout(DispServerContext* ctx, const DISPLAY_CONTROL_MONITOR_LAYOUT_PDU* pdu)
{
    if (!pdu || pdu->NumMonitors != 1 || !pdu->Monitors ||
        pdu->Monitors[0].Flags != DISPLAY_CONTROL_MONITOR_PRIMARY ||
        pdu->Monitors[0].Left || pdu->Monitors[0].Top || pdu->Monitors[0].Height != 240 ||
        (pdu->Monitors[0].Width != 320 && pdu->Monitors[0].Width != 256) ||
        InterlockedCompareExchange(&pending_width, pdu->Monitors[0].Width, 0) != 0) {
        puts("FAIL_LAYOUT");
        return ERROR_INVALID_DATA;
    }
    return CHANNEL_RC_OK;
}

static BOOL apply_layout(freerdp_peer* p)
{
    LONG next = InterlockedExchange(&pending_width, 0);
    if (!next) return TRUE;
    if (!active || phase >= 2 || input_step != 4 || next != (phase ? 256 : 320))
        return FALSE;
    active = FALSE;
    phase++;
    input_step = 0;
    width = next;
    printf("LAYOUT %u %u\n", phase, width);
    rdpContext* ctx = p->context;
    return freerdp_settings_set_uint32(ctx->settings, FreeRDP_DesktopWidth, width) &&
           freerdp_settings_set_uint32(ctx->settings, FreeRDP_DesktopHeight, 240) &&
           ctx->update->DesktopResize(ctx);
}

static BOOL activate(freerdp_peer* p)
{
    rdpContext* ctx = p->context;
    if (!p->authenticated || active ||
        freerdp_settings_get_uint32(ctx->settings, FreeRDP_DesktopWidth) != width ||
        freerdp_settings_get_uint32(ctx->settings, FreeRDP_DesktopHeight) != 240)
        return FALSE;
    active = TRUE;
    BYTE pixels[320 * 12 * 3];
    BITMAP_DATA rect = { .destRight=width-1, .width=width, .height=12, .bitsPerPixel=24,
                         .bitmapLength=width*12*3, .bitmapDataStream=pixels };
    BITMAP_UPDATE update = { .number=1, .rectangles=&rect, .skipCompression=TRUE };
    for (UINT32 y = 0; y < 240; y += 12) {
        for (UINT32 i = 0; i < width*12; i++) {
            pixels[3*i] = 0x51 + phase;
            pixels[3*i+1] = phase ? y+1 : 0x7a;
            pixels[3*i+2] = i%width < 128 ? 0x34 : (i%width < 256 ? 0xc2 : 0xe7);
        }
        rect.destTop = y;
        rect.destBottom = y + 11;
        if (!ctx->update->BitmapUpdate(ctx, &update)) return FALSE;
    }
    printf("PAINTED %u %u\n", phase, width);
    return TRUE;
}

static BOOL key(rdpInput* in, UINT16 flags, UINT8 code)
{
    if (!active || code != 30+phase || input_step >= 2 ||
        !!(flags & KBD_FLAGS_RELEASE) != (input_step == 1)) return FALSE;
    printf("INPUT %u %u\n", phase, input_step++);
    return TRUE;
}

static BOOL mouse(rdpInput* in, UINT16 flags, UINT16 x, UINT16 y)
{
    if (!(flags & PTR_FLAGS_BUTTON1)) return TRUE;
    if (!active || x != width-1 || y != 239 || (input_step != 2 && input_step != 3) ||
        !!(flags & PTR_FLAGS_DOWN) != (input_step == 2)) return FALSE;
    printf("INPUT %u %u\n", phase, input_step++);
    if (input_step != 4) return TRUE;
    /* A new delta based on the acknowledged image must reach the pipe. */
    BYTE marker[4*4*3];
    memset(marker, 0xd0+phase, sizeof(marker));
    BITMAP_DATA rect = { .destLeft=width-4, .destRight=width-1, .destTop=236, .destBottom=239,
                         .width=4, .height=4, .bitsPerPixel=24, .bitmapLength=sizeof(marker),
                         .bitmapDataStream=marker };
    BITMAP_UPDATE update = { .number=1, .rectangles=&rect, .skipCompression=TRUE };
    return in->context->update->BitmapUpdate(in->context, &update);
}
