//go:build cgo

#include "native.h"
#include "_cgo_export.h"
#include <freerdp/addin.h>
#include <freerdp/channels/channels.h>
#include <freerdp/client/channels.h>
#include <freerdp/client/cmdline.h>
#include <freerdp/error.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/input.h>
#include <freerdp/settings.h>
#include <freerdp/update.h>
#include <winpr/wlog.h>
#include <winpr/handle.h>

static BOOL load_channels(freerdp* f)
{
    if (!ash_map_provider_ok((ash_session*)f->context))
        return FALSE;
#ifdef _WIN32
    ash_audio_channels((ash_session*)f->context);
#endif
    return freerdp_client_load_addins(f->context->channels, f->context->settings);
}

void ash_audio_enable(ash_session* s)
{
#ifdef _WIN32
    s->audio_enabled = TRUE;
    InterlockedExchange(&s->audio_volume, 100);
#else
    (void)s;
#endif
}

int ash_audio_update(ash_session* s, int volume)
{
#ifdef _WIN32
    if (volume >= 0 && volume <= 100)
        InterlockedExchange(&s->audio_volume, volume);
    if (InterlockedCompareExchange(&s->audio_devices, 0, 0) > 0)
        return 1;
    return InterlockedCompareExchange(&s->audio_failures, 0, 0) > 0 ? -1 : 0;
#else
    (void)s;
    (void)volume;
    return 0;
#endif
}

static BOOL pre_connect(freerdp* f)
{
    ash_gfx_network((ash_session*)f->context);
    /* freerdp_connect resets its internal abort event before PreConnect. */
    return !goCancelled(((ash_session*)f->context)->token);
}

static BOOL reject_redirect(freerdp* f)
{
    (void)f;
    return FALSE; /* The parent only authorized the configured endpoint. */
}

/* MS-RDPBCGR PROTOCOL_HYBRID. This client advertises NLA without
 * HYBRID_EX. The protocol constants are private to FreeRDP's nego.h. */
static BOOL selected_nla(const rdpSettings* settings)
{
    return freerdp_settings_get_uint32(settings, FreeRDP_SelectedProtocol) == 0x00000002u &&
           freerdp_settings_get_bool(settings, FreeRDP_Authentication) &&
           freerdp_settings_get_bool(settings, FreeRDP_NlaSecurity) &&
           freerdp_settings_get_uint16(settings, FreeRDP_TLSMinVersion) >= 0x0303;
}

static int verify_certificate(freerdp* f, const BYTE* data, size_t size, const char* host,
                              UINT16 port, DWORD flags)
{
    ash_session* s = (ash_session*)f->context;
    s->certificate_accepted = FALSE;
    if (!selected_nla(f->context->settings))
    {
        s->failure = 5;
        return -1;
    }
    if (!data || !size || size > 1024 * 1024 || !host ||
        (flags & (VERIFY_CERT_FLAG_GATEWAY | VERIFY_CERT_FLAG_REDIRECT | VERIFY_CERT_FLAG_HTTP)))
    {
        s->failure = 8;
        return -1;
    }
    s->certificate_accepted = goCertificate(s->token, (uint8_t*)data, size, (char*)host, port,
                                             (flags & VERIFY_CERT_FLAG_CHANGED) != 0,
                                             (flags & VERIFY_CERT_FLAG_MISMATCH) != 0,
                                             (flags & VERIFY_CERT_FLAG_MATCH_LEGACY_SHA1) != 0);
    return s->certificate_accepted ? 1 : -1;
}

static BOOL begin_paint(rdpContext* ctx)
{
    HGDI_WND wnd = ctx->gdi->primary->hdc->hwnd;
    if (!wnd || !wnd->invalid)
        return FALSE;
    wnd->invalid->null = TRUE;
    wnd->ninvalid = 0;
    return TRUE;
}

static BOOL end_paint(rdpContext* ctx)
{
    ash_session* s = (ash_session*)ctx;
    HGDI_WND wnd = ctx->gdi->primary->hdc->hwnd;
    if (!wnd || !wnd->invalid)
        return FALSE;
    if (!wnd->invalid->null)
    {
        /* A highly fragmented paint is cheaper as one bounding rectangle. */
        const BOOL split = wnd->cinvalid && wnd->ninvalid > 0 && wnd->ninvalid <= 128;
        const int count = split ? wnd->ninvalid : 1;
        const GDI_RGN* r = split ? wnd->cinvalid : wnd->invalid;
        for (int i = 0; i < count; i++)
            goDirty(s->token, r[i].x, r[i].y, r[i].w, r[i].h, i == 0);
    }
    wnd->ninvalid = 0;
    wnd->invalid->null = TRUE;
    return TRUE;
}

static BOOL init_desktop(rdpContext* ctx, BOOL initial)
{
    ash_session* s = (ash_session*)ctx;
    const UINT32 w = freerdp_settings_get_uint32(ctx->settings, FreeRDP_DesktopWidth);
    const UINT32 h = freerdp_settings_get_uint32(ctx->settings, FreeRDP_DesktopHeight);
    if (w < 200 || h < 200 || w > 8192 || h > 8192 || w*h > 16777216)
        return FALSE;
    if (!initial && ctx->gdi->width == (INT32)w && ctx->gdi->height == (INT32)h)
        return TRUE;
    if (initial ? !gdi_init(ctx->instance, PIXEL_FORMAT_RGBX32) : !gdi_resize(ctx->gdi, w, h))
        return FALSE;
    /* The first paint can cover only part of a newly allocated desktop. */
    if (!ctx->gdi->primary_buffer || ctx->gdi->stride < w*4 || ctx->gdi->stride > 65536)
        return FALSE;
    memset(ctx->gdi->primary_buffer, 0, (size_t)ctx->gdi->stride * h);
    s->cursor.positioned = FALSE;
    return goDesktop(s->token, w, h, initial);
}

static BOOL resize_desktop(rdpContext* ctx)
{
    if (init_desktop(ctx, FALSE))
        return TRUE;
    ((ash_session*)ctx)->failure = 6;
    return FALSE;
}

static void post_disconnect(freerdp* f)
{
    ash_session* s = (ash_session*)f->context;
    ash_gfx_disconnect(s);
    if (s->context.autodetect)
        s->context.autodetect->NetworkCharacteristicsResult = s->net_result;
    gdi_free(f);
}

static BOOL post_connect(freerdp* f)
{
    rdpContext* ctx = f->context;
    ash_session* s = (ash_session*)ctx;
    /* PostConnect follows successful rdp_client_connect. TlsSecurity is
     * the policy for TLS-only fallback, not the outcome of CredSSP. */
    if (!selected_nla(ctx->settings) || !s->certificate_accepted)
    {
        s->failure = s->certificate_accepted ? 5 : 8;
        return FALSE;
    }
    /* Confirm Active may still be followed by finalization PDUs. */
    if (!freerdp_is_active_state(ctx) ||
        freerdp_get_last_error(ctx) != FREERDP_ERROR_SUCCESS)
        return FALSE;
    if (!init_desktop(ctx, TRUE))
    {
        s->failure = 6;
        return FALSE;
    }
    ctx->update->BeginPaint = begin_paint;
    ctx->update->EndPaint = end_paint;
    ctx->update->DesktopResize = resize_desktop;
    ash_cursor_register(s);
    return TRUE;
}

ash_session* ash_new(uintptr_t token, const char* home, const char* config, const char* licenses)
{
    if (!WLog_SetLogLevel(WLog_GetRoot(), WLOG_OFF))
        return NULL;
    if (freerdp_register_addin_provider(freerdp_channels_load_static_addin_entry, 0) != CHANNEL_RC_OK)
        return NULL;
    freerdp* f = freerdp_new();
    if (!f)
        return NULL;
    f->ContextSize = sizeof(ash_session);
    /* Pin all writable paths before rdp_new snapshots the settings.
     * Never rely on Shell folder lookup returning the requested profile. */
    rdpSettings* settings = freerdp_settings_new(0);
    if (!settings || !freerdp_settings_set_string(settings, FreeRDP_HomePath, home) ||
        !freerdp_settings_set_string(settings, FreeRDP_ConfigPath, config) ||
        !freerdp_settings_set_string(settings, FreeRDP_LicenseStorePath, licenses) ||
        !freerdp_settings_set_string(settings, FreeRDP_ActionScript, NULL))
    {
        freerdp_settings_free(settings);
        freerdp_free(f);
        return NULL;
    }
    if (!freerdp_context_new_ex(f, settings))
    {
        freerdp_free(f);
        return NULL;
    }
    ash_session* s = (ash_session*)f->context;
    s->token = token;
    /* Optional. Fall back to short polling if the platform cannot create it. */
    s->input_event = CreateEvent(NULL, TRUE, FALSE, NULL);
    InitializeCriticalSection(&s->lock);
    f->PreConnect = pre_connect;
    f->LoadChannels = load_channels;
    f->PostConnect = post_connect;
    f->PostDisconnect = post_disconnect;
    f->VerifyX509Certificate = verify_certificate;
    f->Redirect = reject_redirect;
    return s;
}

int ash_configure(ash_session* s, const char* host, int port, const char* user,
                  const char* domain, const char* password, int width, int height,
                  const char* drive, int to_remote, int from_remote, int file_to, int file_from, int disable_avc)
{
    rdpSettings* settings = s->context.settings;
#define SET(type, key, value) \
    do { if (!freerdp_settings_set_##type(settings, FreeRDP_##key, value)) return 0; } while (0)
    SET(string, ServerHostname, host);
    SET(uint32, ServerPort, port);
    SET(string, Username, user);
    SET(string, Domain, domain);
    SET(string, Password, password);
    SET(uint32, TcpConnectTimeout, 15000);
    SET(bool, Authentication, TRUE);
    SET(bool, NegotiateSecurityLayer, TRUE);
    SET(bool, NlaSecurity, TRUE);
    /* NLA includes TLS. TlsSecurity enables the separate TLS-only fallback. */
    SET(bool, TlsSecurity, FALSE);
    SET(bool, RdpSecurity, FALSE);
    SET(bool, ExtSecurity, FALSE);
    SET(bool, RdstlsSecurity, FALSE);
    SET(bool, AadSecurity, FALSE);
    SET(uint16, TLSMinVersion, 0x0303);
    SET(bool, IgnoreCertificate, FALSE);
    SET(bool, AutoAcceptCertificate, FALSE);
    SET(bool, ExternalCertificateManagement, TRUE);
    SET(bool, AutoReconnectionEnabled, FALSE);
    SET(bool, GatewayEnabled, FALSE);
    SET(bool, CredentialsFromStdin, FALSE);
    SET(bool, UseCommonStdioCallbacks, FALSE);
    SET(bool, BitmapCachePersistEnabled, FALSE);
    SET(uint32, DesktopWidth, width);
    SET(uint32, DesktopHeight, height);
    SET(uint32, ColorDepth, 32);
    SET(bool, SoftwareGdi, TRUE);
    SET(bool, DeactivateClientDecoding, FALSE);
    SET(bool, AsyncUpdate, FALSE);
    SET(uint32, PointerCacheSize, ASH_CURSOR_SLOTS);
    SET(uint32, ColorPointerCacheSize, ASH_CURSOR_SLOTS);
    SET(uint32, LargePointerFlag, LARGE_POINTER_FLAG_96x96);
    SET(bool, AsyncChannels, FALSE);
    SET(bool, UnicodeInput, TRUE);
    s->graphics.probe = disable_avc ? 0 : ash_gfx_probe();
    const BOOL avc420 = (s->graphics.probe & 1) != 0;
    const BOOL avc444 = avc420 && (s->graphics.probe & 2);
#ifdef CHANNEL_RDPGFX_CLIENT
    SET(bool, SupportGraphicsPipeline, TRUE);
#else
    SET(bool, SupportGraphicsPipeline, FALSE);
#endif
    SET(bool, GfxH264, avc420);
    SET(bool, GfxAVC444, avc444);
    SET(bool, GfxAVC444v2, avc444);
    SET(uint32, GfxCapsFilter, disable_avc ? ash_gfx_no_avc_filter() : ash_gfx_filter(avc444));
    SET(bool, NetworkAutoDetect, TRUE);
    SET(bool, SupportHeartbeatPdu, FALSE);
    SET(bool, SupportMultitransport, FALSE);
    SET(bool, SupportMultitransportUdp, FALSE);
    SET(bool, SupportSSHAgentChannel, FALSE);
    SET(bool, MultiTouchInput, FALSE);
    SET(bool, SupportGeometryTracking, FALSE);
    SET(bool, SupportVideoOptimized, FALSE);
    SET(bool, SynchronousDynamicChannels, TRUE);
    SET(bool, SupportDynamicChannels, TRUE);
    SET(bool, SupportDisplayControl, TRUE);
    SET(bool, DynamicResolutionUpdate, TRUE);
    SET(bool, AudioPlayback, FALSE);
    SET(bool, RemoteConsoleAudio, FALSE);
    SET(bool, AudioCapture, FALSE);
    SET(bool, RedirectDrives, FALSE);
    SET(bool, RedirectHomeDrive, FALSE);
    SET(bool, RedirectPrinters, FALSE);
    SET(bool, RedirectSmartCards, FALSE);
    SET(bool, RedirectSerialPorts, FALSE);
    SET(bool, RedirectParallelPorts, FALSE);
    SET(bool, RedirectWebAuthN, FALSE);
    SET(bool, DeviceRedirection, FALSE);
    s->to_remote = to_remote != 0;
    s->from_remote = from_remote != 0;
    s->files.to = file_to != 0;
    s->files.from = file_from != 0;
    if (file_to || file_from)
        s->files.changed = goFileRevision;
    const UINT32 mask = (to_remote ? CLIPRDR_FLAG_LOCAL_TO_REMOTE : 0) |
                        (from_remote ? CLIPRDR_FLAG_REMOTE_TO_LOCAL : 0) |
                        (file_to ? CLIPRDR_FLAG_LOCAL_TO_REMOTE_FILES : 0) |
                        (file_from ? CLIPRDR_FLAG_REMOTE_TO_LOCAL_FILES : 0);
    SET(bool, RedirectClipboard, mask != 0);
    SET(uint32, ClipboardFeatureMask, mask);
    if (freerdp_settings_get_uint32(settings, FreeRDP_ClipboardFeatureMask) != mask ||
        !!freerdp_settings_get_bool(settings, FreeRDP_RedirectClipboard) != (mask != 0))
        return 0;
#undef SET
    if (freerdp_settings_get_uint32(settings, FreeRDP_DeviceCount) ||
        freerdp_settings_get_string(settings, FreeRDP_DrivesToRedirect) ||
        freerdp_settings_get_string(settings, FreeRDP_CertificateAcceptedFingerprints))
        return 0;
    if (drive && *drive)
    {
        const char* args[] = { "AShell", drive };
        ash_observe_drive(s);
        if (!freerdp_settings_set_bool(settings, FreeRDP_DeviceRedirection, TRUE))
            return 0;
        RDPDR_DEVICE* device = freerdp_device_new(RDPDR_DTYP_FILESYSTEM, 2, args);
        if (!device)
            return 0;
        if (!freerdp_device_collection_add(settings, device))
        {
            freerdp_device_free(device);
            return 0;
        }
        s->mapping.exchange = device;
    }
    return ash_subscribe(s);
}

int ash_map_configure(ash_session* s, int create_files)
{
    if (s->mapping.configured || (create_files != 0 && create_files != 1))
        return 0;
    s->mapping.create_files = create_files != 0;
    return ash_map_enable(s, goMappingGuard);
}

static void drive_event(uintptr_t token, int kind, const BYTE* fields, size_t length, size_t total)
{
    goDriveEvent(token, kind, (uint8_t*)fields, length, total);
}

int ash_drive_listen(ash_session* s)
{
    if (!s->send_channel || !s->receive_channel)
        return 0;
    s->drive_event = drive_event;
    return 1;
}

int ash_connect(ash_session* s)
{
    s->connected = freerdp_connect(s->context.instance);
    return s->connected;
}

void ash_wake(ash_session* s)
{
    if (s->input_event)
        SetEvent(s->input_event);
}

int ash_poll(ash_session* s, uint32_t wait_ms)
{
    HANDLE events[MAXIMUM_WAIT_OBJECTS];
    rdpContext* ctx = &s->context;
    if (freerdp_shall_disconnect_context(ctx))
        return 0;
    DWORD n = freerdp_get_event_handles(ctx, events, MAXIMUM_WAIT_OBJECTS);
    if (!n || n > MAXIMUM_WAIT_OBJECTS)
        return -1;
    /* Keep transport handles first so continuous input cannot starve GDI. */
    const BOOL wake = s->input_event && n < MAXIMUM_WAIT_OBJECTS;
    if (wake)
        events[n] = s->input_event;
    DWORD result = WaitForMultipleObjects(n + wake, events, FALSE, wake ? wait_ms : (wait_ms < 2 ? wait_ms : 2));
    if (wake && result == WAIT_OBJECT_0 + n)
    {
        ResetEvent(s->input_event);
        return 1;
    }
    if (result == WAIT_FAILED)
        return -1;
    if (result != WAIT_TIMEOUT && !freerdp_check_event_handles(ctx))
        return freerdp_shall_disconnect_context(ctx) ? 0 : -1;
    return 1;
}

int ash_error(ash_session* s)
{
    if (s->failure)
        return s->failure;
    switch (freerdp_get_last_error(&s->context))
    {
        case FREERDP_ERROR_SUCCESS: return 0;
        case FREERDP_ERROR_AUTHENTICATION_FAILED:
        case FREERDP_ERROR_CONNECT_LOGON_FAILURE:
        case FREERDP_ERROR_CONNECT_WRONG_PASSWORD:
        case FREERDP_ERROR_CONNECT_ACCOUNT_LOCKED_OUT:
        case FREERDP_ERROR_CONNECT_ACCOUNT_DISABLED:
        case FREERDP_ERROR_CONNECT_PASSWORD_EXPIRED:
        case FREERDP_ERROR_CONNECT_NO_OR_MISSING_CREDENTIALS: return 1;
        case FREERDP_ERROR_TLS_CONNECT_FAILED: return 2;
        case FREERDP_ERROR_PRE_CONNECT_FAILED: return 4;
        case FREERDP_ERROR_SECURITY_NEGO_CONNECT_FAILED: return 5;
        case FREERDP_ERROR_POST_CONNECT_FAILED: return 7;
        default: return 3;
    }
}

void ash_abort(ash_session* s)
{
    freerdp_abort_connect_context(&s->context);
}

void ash_destroy(ash_session* s)
{
    freerdp* f = s->context.instance;
    ash_map_stop(s);
    if (s->connected)
        freerdp_disconnect(f);
    ash_clear_text(s);
    ash_files_close(s);
    ash_cursor_free(s);
    if (s->input_event)
        CloseHandle(s->input_event);
    DeleteCriticalSection(&s->lock);
    freerdp_context_free(f);
    freerdp_free(f);
}

void ash_secret_free(char* text)
{
    if (text)
    {
        volatile char* p = text;
        while (*p)
            *p++ = 0;
        free(text);
    }
}

uint8_t* ash_pixels(ash_session* s, int width, int height, uint32_t* stride)
{
    rdpGdi* g = s->context.gdi;
    if (!g || g->dstFormat != PIXEL_FORMAT_RGBX32 || g->width != width || g->height != height ||
        g->stride < (UINT32)width*4 || g->stride > 65536)
        return NULL;
    *stride = g->stride;
    return g->primary_buffer;
}

int ash_key(ash_session* s, int code, int extended, int down)
{
    UINT16 flags = down ? 0 : KBD_FLAGS_RELEASE;
    if (extended)
        flags |= KBD_FLAGS_EXTENDED;
    return freerdp_input_send_keyboard_event(s->context.input, flags, (UINT8)code);
}

int ash_text(ash_session* s, const uint16_t* text, size_t length)
{
    if (!freerdp_settings_get_bool(s->context.settings, FreeRDP_UnicodeInput))
        return -1;
    for (size_t i = 0; i < length; i++)
    {
        if (!freerdp_input_send_unicode_keyboard_event(s->context.input, 0, text[i]) ||
            !freerdp_input_send_unicode_keyboard_event(s->context.input, KBD_FLAGS_RELEASE, text[i]))
            return 0;
    }
    return 1;
}

int ash_mouse(ash_session* s, int x, int y, int flags)
{
    return freerdp_input_send_mouse_event(s->context.input, (UINT16)flags, (UINT16)x, (UINT16)y);
}
