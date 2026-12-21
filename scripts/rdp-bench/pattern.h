/* Included only by the disposable FreeRDP sample peer. All data is synthetic. */
static unsigned echoes, step;
static UINT64 start_us;
static freerdp_peer* session;

static UINT64 now_us(void)
{
    LARGE_INTEGER t, f;
    QueryPerformanceCounter(&t);
    QueryPerformanceFrequency(&f);
    return (UINT64)((double)t.QuadPart * 1000000 / f.QuadPart);
}

static BOOL stats(void)
{
    UINT64 in, out;
    if (!freerdp_get_stats(session->context->rdp, &in, &out, NULL, NULL)) return FALSE;
    printf("STATS %llu %llu\n", (unsigned long long)in, (unsigned long long)out);
    return TRUE;
}

static BOOL bitmap(UINT16 x, UINT16 y, UINT16 w, UINT16 h, BYTE* data)
{
    BITMAP_DATA r = { .destLeft=x, .destTop=y, .destRight=x+w-1, .destBottom=y+h-1,
        .width=w, .height=h, .bitsPerPixel=24, .bitmapLength=w*h*3, .bitmapDataStream=data };
    BITMAP_UPDATE u = { .number=1, .rectangles=&r, .skipCompression=TRUE };
    return session->context->update->BitmapUpdate(session->context, &u);
}

static BOOL activate(freerdp_peer* p)
{
    if (!p->authenticated || active ||
        freerdp_settings_get_uint32(p->context->settings, FreeRDP_DesktopWidth) != 1920 ||
        freerdp_settings_get_uint32(p->context->settings, FreeRDP_DesktopHeight) != 1080)
        return FALSE;
    active = TRUE;
    session = p;
    BYTE data[1920*2*3];
    for (unsigned i=0; i<1920*2; i++) {
        data[i*3]=81; data[i*3+1]=122; data[i*3+2]=(i%1920 < 960) ? 52 : 194;
    }
    for (unsigned y=0; y<1080; y+=2)
        if (!bitmap(0,y,1920,2,data)) return FALSE;
    puts("PAINT");
    return stats();
}

static BOOL key(rdpInput* in, UINT16 flags, UINT8 code)
{
    if (!active || !session->authenticated) return FALSE;
    if (flags & KBD_FLAGS_RELEASE) return TRUE;
    if (code == 30 && echoes < 100 && !start_us) {
        UINT64 received = now_us();
        BYTE data[32*32*3];
        echoes++;
        for (unsigned i=0; i<32*32; i++) {
            data[i*3]=201; data[i*3+1]=33; data[i*3+2]=echoes;
        }
        if (!bitmap(256,0,32,32,data)) return FALSE;
        printf("ECHO %u %llu %llu\n", echoes, (unsigned long long)received,
               (unsigned long long)now_us());
        return TRUE;
    }
    if (code == 31 && echoes == 100 && !start_us && stats()) {
        start_us = now_us();
        printf("START %llu\n", (unsigned long long)start_us);
        return TRUE;
    }
    return FALSE;
}

/* 30 scheduled positions/s. Never replay a backlog in a burst. Each 8-row
 * strip encodes its absolute sample number and a moving two-colour grating. */
static BOOL tick(DWORD* delay)
{
    *delay = 100;
    if (!start_us || step == 1800) return TRUE;
    UINT64 elapsed = now_us()-start_us;
    unsigned due = (unsigned)(elapsed*30/1000000);
    if (due > 1800) due = 1800;
    if (due > step) {
        step = due;
        BYTE data[128*8*3];
        for (unsigned y=0; y<128; y+=8) {
            for (unsigned i=0; i<128*8; i++) {
                data[3*i] = ((y/8 + step + (i%128)/32) & 3) ? 48 : 240;
                data[3*i+1] = step >> 8;
                data[3*i+2] = step & 255;
            }
            if (!bitmap(0,y,128,8,data)) return FALSE;
        }
        printf("STEP %u\n", step);
        if (step == 1800) return stats();
    }
    UINT64 next = start_us + ((UINT64)(step+1)*1000000+29)/30;
    UINT64 now = now_us();
    *delay = next > now ? (DWORD)((next-now+999)/1000) : 1;
    return TRUE;
}
