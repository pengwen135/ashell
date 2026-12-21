/* Included only by the disposable loopback peer. Each signal is created by
 * the test after the previous state has actually reached the consumer. */
#include <freerdp/pointer.h>

static BOOL cursor_step(freerdp_peer* peer)
{
    static unsigned step;
    static const char* const signals[] = {
        "cursor-new", "cursor-position", "cursor-hidden", "cursor-default", "cursor-cached"
    };
    if (!active || step >= sizeof(signals) / sizeof(*signals) ||
        GetFileAttributesA(signals[step]) == INVALID_FILE_ATTRIBUTES)
        return TRUE;
    rdpContext* ctx = peer->context;
    rdpPointerUpdate* pointer = ctx->update->pointer;
    BOOL ok = FALSE;
    switch (step) {
    case 0: {
        /* 32-bit bottom-up BGRA. Transparent border, translucent last row
         * inside it, and one distinct pixel exactly at the hotspot. */
        BYTE pixels[16 * 16 * 4] = {0};
        BYTE mask[16 * 2] = {0};
        for (unsigned y = 1; y < 15; y++) {
            for (unsigned x = 1; x < 15; x++) {
                BYTE* out = pixels + 4 * (16 * (15 - y) + x);
                out[0] = 0x80 + y;
                out[1] = 0x20 + x;
                out[2] = x == 3 && y == 5 ? 0xff : 0x60;
                out[3] = y == 14 ? 128 : 255;
            }
        }
        POINTER_NEW_UPDATE value = {32, {
            .cacheIndex=4, .hotSpotX=3, .hotSpotY=5, .width=16, .height=16,
            .lengthXorMask=sizeof(pixels), .xorMaskData=pixels,
            .lengthAndMask=sizeof(mask), .andMaskData=mask
        }};
        ok = pointer->PointerNew(ctx, &value);
        break;
    }
    case 1: {
        POINTER_POSITION_UPDATE value = {171, 93};
        ok = pointer->PointerPosition(ctx, &value);
        break;
    }
    case 2:
    case 3: {
        POINTER_SYSTEM_UPDATE value = {step == 2 ? SYSPTR_NULL : SYSPTR_DEFAULT};
        ok = pointer->PointerSystem(ctx, &value);
        break;
    }
    case 4: {
        POINTER_CACHED_UPDATE value = {4};
        ok = pointer->PointerCached(ctx, &value);
        break;
    }
    }
    if (ok) puts(signals[step++]);
    return ok;
}
