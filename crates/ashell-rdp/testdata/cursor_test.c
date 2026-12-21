/* Link cursor.c against the FreeRDP SDK. No transport or login. */
#include "../native.h"
#include <freerdp/gdi/gdi.h>
#include <freerdp/update.h>
#include <assert.h>
#include <stdio.h>

int main(void)
{
    ash_session s = {0};
    rdpUpdate update = {0};
    rdpPointerUpdate p = {0};
    rdpGdi gdi = {0};
    rdpContext* ctx = &s.context;
    ctx->update = &update;
    update.pointer = &p;
    ctx->gdi = &gdi;
    gdi.width = 200;
    gdi.height = 300;
    ash_cursor_register(&s);
    const ash_cursor* c = ash_cursor_get(&s);
    assert(!c->shape && !c->hidden && !c->positioned);
    POINTER_POSITION_UPDATE pos = {199, 299};
    assert(p.PointerPosition(ctx, &pos));
    assert(c->positioned && c->x == 199 && c->y == 299);
    BYTE pixels[] = {1,2,3,255,4,5,6,128,7,8,9,255,10,11,12,255};
    POINTER_NEW_UPDATE n = {32, {.cacheIndex=4, .hotSpotX=1, .hotSpotY=1,
        .width=2, .height=2, .lengthXorMask=sizeof(pixels), .xorMaskData=pixels}};
    assert(p.PointerNew(ctx, &n));
    BYTE expected[] = {9,8,7,255,12,11,10,255,3,2,1,255,6,5,4,128};
    assert(c->shape && c->shape->hot_x == 1 && c->shape->hot_y == 1);
    assert(memcmp(expected, c->shape->rgba, sizeof(expected)) == 0);
    memset(pixels, 0, sizeof(pixels));
    POINTER_SYSTEM_UPDATE sys = {SYSPTR_NULL};
    assert(p.PointerSystem(ctx, &sys) && c->hidden && !c->shape);
    POINTER_CACHED_UPDATE slot = {4};
    assert(p.PointerCached(ctx, &slot) && !c->hidden && c->shape);
    assert(memcmp(expected, c->shape->rgba, sizeof(expected)) == 0);
    UINT64 rev = c->revision;
    assert(p.PointerCached(ctx, &slot) && c->revision == rev);
    sys.type = SYSPTR_DEFAULT;
    assert(p.PointerSystem(ctx, &sys) && !c->hidden && !c->shape && c->positioned);

    BYTE bgr[] = {1,2,3,0}, mask[] = {0,0};
    POINTER_COLOR_UPDATE color = {.cacheIndex=2,.width=1,.height=1,
        .lengthXorMask=4,.xorMaskData=bgr,.lengthAndMask=2,.andMaskData=mask};
    assert(p.PointerColor(ctx, &color) && c->shape);
    assert(memcmp(c->shape->rgba, expected + 8, 4) == 0);
    BYTE mono[] = {0x80,0};
    POINTER_LARGE_UPDATE large = {.cacheIndex=3,.xorBpp=1,.width=2,.height=1,
        .lengthXorMask=2,.xorMaskData=mono,.lengthAndMask=2,.andMaskData=mask};
    mask[0] = 0x40;
    assert(p.PointerLarge(ctx, &large) && c->shape);
    assert(c->shape->rgba[0] == 255 && c->shape->rgba[3] == 255 && c->shape->rgba[7] == 0);
    pos.xPos = 200;
    assert(p.PointerPosition(ctx, &pos) && !c->positioned && !c->shape && !c->hidden);

    assert(p.PointerCached(ctx, &slot) && c->shape);
    n.colorPtrAttr.lengthXorMask--;
    assert(p.PointerNew(ctx, &n) && !c->shape);
    assert(p.PointerCached(ctx, &slot) && !c->shape);
    slot.cacheIndex = UINT32_MAX;
    assert(p.PointerCached(ctx, &slot) && !c->shape);
    color.hotSpotX = 1;
    assert(p.PointerColor(ctx, &color) && !c->shape);
    color.hotSpotX = 0;
    color.andMaskData = NULL;
    assert(p.PointerColor(ctx, &color) && !c->shape);
    large.lengthAndMask = 1;
    assert(p.PointerLarge(ctx, &large) && !c->shape);
    large.lengthAndMask = 2;
    large.xorBpp = 15;
    assert(p.PointerLarge(ctx, &large) && !c->shape);
    large.xorBpp = 1;
    large.width = 0;
    assert(p.PointerLarge(ctx, &large) && !c->shape);
    large.width = 97;
    assert(p.PointerLarge(ctx, &large) && !c->shape);
    BYTE max_pixels[96*96*4] = {0};
    large = (POINTER_LARGE_UPDATE){.cacheIndex=127,.xorBpp=32,.width=96,.height=96,
        .lengthXorMask=sizeof(max_pixels),.xorMaskData=max_pixels};
    assert(p.PointerLarge(ctx, &large) && c->shape && c->shape->height == 96);
    large.cacheIndex = 128;
    assert(p.PointerLarge(ctx, &large) && !c->shape);
    ash_cursor_free(&s);
    puts("PASS six SDK callbacks, RGBA, cache, hotspot, position and fallback");
    return 0;
}
