/* Produce a real RDP paint for the Tauri retained-binding check. */
static BOOL repaint(freerdp_peer* p)
{
    static unsigned serial = 1;
    if (!active || serial > 2) return TRUE;
    char signal[24];
    snprintf(signal, sizeof(signal), "repaint-%u", serial);
    if (GetFileAttributesA(signal) == INVALID_FILE_ATTRIBUTES) return TRUE;
    if (!DeleteFileA(signal)) return FALSE;
    BYTE pixels[32 * 32 * 3];
    for (size_t i = 0; i < sizeof(pixels); i += 3) {
        pixels[i] = 0x51;
        pixels[i+1] = 0x7a;
        pixels[i+2] = (BYTE)(0x70 + serial);
    }
    BITMAP_DATA rect = { .destRight=31, .destBottom=31, .width=32, .height=32,
                         .bitsPerPixel=24, .bitmapLength=sizeof(pixels), .bitmapDataStream=pixels };
    BITMAP_UPDATE update = { .number=1, .rectangles=&rect, .skipCompression=TRUE };
    if (!p->context->update->BitmapUpdate(p->context, &update)) return FALSE;
    printf("REPAINT %u\n", serial++);
    return TRUE;
}
