//go:build cgo

#include "native.h"
#include <freerdp/codec/color.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/update.h>

/* AsyncUpdate is disabled. Callbacks and the snapshot reader run on the
 * same pump. No SDK-owned mask survives its callback. */
static BOOL select_cursor(ash_session* s, ash_shape* shape, BOOL hidden)
{
    s->cursor.shape = shape;
    s->cursor.hidden = hidden;
    s->cursor.revision++;
    return TRUE;
}

static BOOL position(rdpContext* ctx, const POINTER_POSITION_UPDATE* p)
{
    ash_session* s = (ash_session*)ctx;
    if (!p || !ctx->gdi || p->xPos >= (UINT32)ctx->gdi->width ||
        p->yPos >= (UINT32)ctx->gdi->height)
    {
        s->cursor.positioned = FALSE;
        return select_cursor(s, NULL, FALSE);
    }
    s->cursor.positioned = TRUE;
    s->cursor.x = p->xPos;
    s->cursor.y = p->yPos;
    return TRUE;
}

static BOOL system_cursor(rdpContext* ctx, const POINTER_SYSTEM_UPDATE* p)
{
    return select_cursor((ash_session*)ctx, NULL, p && p->type == SYSPTR_NULL);
}

static BOOL cached(rdpContext* ctx, const POINTER_CACHED_UPDATE* p)
{
    ash_session* s = (ash_session*)ctx;
    ash_shape* shape = p && p->cacheIndex < ASH_CURSOR_SLOTS ? s->shapes[p->cacheIndex] : NULL;
    if (shape && shape == s->cursor.shape)
        return TRUE;
    return select_cursor(s, shape, FALSE);
}

static BOOL install(ash_session* s, UINT32 index, UINT32 bpp, UINT32 w, UINT32 h,
                    UINT32 hx, UINT32 hy, const BYTE* xor_data, UINT32 nx,
                    const BYTE* and_data, UINT32 na)
{
    if (index >= ASH_CURSOR_SLOTS)
        return select_cursor(s, NULL, FALSE);
    /* Invalidate the previous entry even if the replacement is malformed. */
    ash_shape* shape = s->shapes[index];
    s->shapes[index] = NULL;
    if (!w || !h || w > ASH_CURSOR_SIDE || h > ASH_CURSOR_SIDE || hx >= w || hy >= h ||
        !(bpp == 1 || bpp == 8 || bpp == 16 || bpp == 24 || bpp == 32))
        goto fallback;
    /* Each scan line is word aligned. Only 32-bit alpha can omit AND. */
    if (!xor_data || nx != ((w * bpp + 15) / 16) * 2 * h ||
        !((bpp == 32 && !na && !and_data) ||
          (and_data && na == ((w + 15) / 16) * 2 * h)))
        goto fallback;
    if (!shape)
        shape = malloc(sizeof(*shape));
    if (!shape || !freerdp_image_copy_from_pointer_data(
                      shape->rgba, PIXEL_FORMAT_RGBA32, w * 4, 0, 0, w, h,
                      xor_data, nx, and_data, na, bpp,
                      s->context.gdi ? &s->context.gdi->palette : NULL))
        goto fallback;
    shape->width = w;
    shape->height = h;
    shape->hot_x = hx;
    shape->hot_y = hy;
    s->shapes[index] = shape;
    return select_cursor(s, shape, FALSE);
fallback:
    free(shape);
    return select_cursor(s, NULL, FALSE);
}

static BOOL color_shape(rdpContext* ctx, const POINTER_COLOR_UPDATE* p, UINT32 bpp)
{
    if (!p)
        return select_cursor((ash_session*)ctx, NULL, FALSE);
    return install((ash_session*)ctx, p->cacheIndex, bpp, p->width, p->height,
                   p->hotSpotX, p->hotSpotY, p->xorMaskData, p->lengthXorMask,
                   p->andMaskData, p->lengthAndMask);
}

static BOOL color(rdpContext* ctx, const POINTER_COLOR_UPDATE* p)
{
    return color_shape(ctx, p, 24);
}

static BOOL new_cursor(rdpContext* ctx, const POINTER_NEW_UPDATE* p)
{
    return color_shape(ctx, p ? &p->colorPtrAttr : NULL, p ? p->xorBpp : 0);
}

static BOOL large(rdpContext* ctx, const POINTER_LARGE_UPDATE* p)
{
    if (!p)
        return select_cursor((ash_session*)ctx, NULL, FALSE);
    return install((ash_session*)ctx, p->cacheIndex, p->xorBpp, p->width, p->height,
                   p->hotSpotX, p->hotSpotY, p->xorMaskData, p->lengthXorMask,
                   p->andMaskData, p->lengthAndMask);
}

/* FreeRDP installs its pointer cache immediately before PostConnect. Own
 * all six callbacks together so a cache miss never fails frame dispatch. */
void ash_cursor_register(ash_session* s)
{
    rdpPointerUpdate* p = s->context.update->pointer;
    p->PointerPosition = position;
    p->PointerSystem = system_cursor;
    p->PointerColor = color;
    p->PointerNew = new_cursor;
    p->PointerLarge = large;
    p->PointerCached = cached;
}

void ash_cursor_free(ash_session* s)
{
    for (size_t i = 0; i < ASH_CURSOR_SLOTS; i++)
        free(s->shapes[i]);
}

const ash_cursor* ash_cursor_get(ash_session* s)
{
    return &s->cursor;
}
