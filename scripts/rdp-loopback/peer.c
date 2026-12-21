/* One synthetic peer. No desktop, local account, input injection or OS clipboard APIs. */
#include <freerdp/freerdp.h>
#include <winpr/winsock.h>
#include <stdio.h>
#include <freerdp/peer.h>
#include <freerdp/settings.h>
#include <freerdp/input.h>
#include <freerdp/update.h>
#include <freerdp/crypto/privatekey.h>
#include <freerdp/crypto/certificate.h>
#include <freerdp/channels/channels.h>
#include <winpr/ntlm.h>
#include <winpr/ssl.h>
#include <winpr/wlog.h>
#include <winpr/wtsapi.h>

#define CHECK(x) do { if (!(x)) { printf("FAIL %d\n", __LINE__); return 1; } } while (0)
static HANDLE vcm;
static BOOL active;
#include "channels.h"

static BOOL logon(freerdp_peer* p, const SEC_WINNT_AUTH_IDENTITY* id, BOOL automatic)
{
    if (!automatic || !freerdp_settings_get_bool(p->context->settings, FreeRDP_NlaSecurity) ||
        freerdp_settings_get_uint32(p->context->settings, FreeRDP_SelectedProtocol) != 2 ||
        !id || !(id->Flags & SEC_WINNT_AUTH_IDENTITY_UNICODE) ||
        id->DomainLength != 4 || !id->Domain || memcmp(id->Domain, L"LOOP", 8) ||
        id->UserLength != 7 || !id->User || memcmp(id->User, L"fixture", 14))
        return FALSE;
    puts("NLA");
    return TRUE;
}

static BOOL key(rdpInput* in, UINT16 flags, UINT8 code)
{
    if (code == 30) puts((flags & KBD_FLAGS_RELEASE) ? "KEY_UP" : "KEY_DOWN");
    return TRUE;
}

static BOOL mouse(rdpInput* in, UINT16 flags, UINT16 x, UINT16 y)
{
    if (x == 51 && y == 62 && (flags & PTR_FLAGS_BUTTON1))
        puts((flags & PTR_FLAGS_DOWN) ? "MOUSE_DOWN" : "MOUSE_UP");
    return TRUE;
}

static BOOL activate(freerdp_peer* p)
{
    if (!p->authenticated || active) return FALSE;
    active = TRUE;
    /* Uncompressed BGR tiles. No screen capture. */
    BYTE pixels[256 * 12 * 3];
    BITMAP_DATA rect = { .destRight=255, .width=256, .height=12, .bitsPerPixel=24,
                         .bitmapLength=sizeof(pixels), .bitmapDataStream=pixels };
    BITMAP_UPDATE update = { .number=1, .rectangles=&rect, .skipCompression=TRUE };
    for (size_t i = 0; i < sizeof(pixels); i += 3) {
        pixels[i] = 0x51;
        pixels[i+1] = 0x7a;
        pixels[i+2] = (i/3 % 256 < 128) ? 0x34 : 0xc2;
    }
    for (UINT32 y = 0; y < 240; y += 12) {
        rect.destTop = y;
        rect.destBottom = y + 11;
        if (!p->context->update->BitmapUpdate(p->context, &update)) return FALSE;
    }
    puts("PAINT");
    return TRUE;
}

static BOOL connected(freerdp_peer* p)
{
    if (!p->authenticated) return FALSE;
    puts("CONNECTED");
    channels_start(p);
    if (WTSVirtualChannelManagerIsChannelJoined(vcm, "cliprdr")) puts("CLIP_JOINED");
    if (WTSVirtualChannelManagerIsChannelJoined(vcm, "rdpdr")) puts("DRIVE_JOINED");
    return TRUE;
}

static BOOL context_new(freerdp_peer* p, rdpContext* ctx)
{
    vcm = WTSOpenServerA((LPSTR)ctx);
    return vcm && vcm != INVALID_HANDLE_VALUE;
}

static void context_free(freerdp_peer* p, rdpContext* ctx)
{
    if (vcm && vcm != INVALID_HANDLE_VALUE) WTSCloseServer(vcm);
}

/* Only the disposable WinPR account in this process's private working directory. */
static BOOL account(void)
{
    char secret[65] = {0};
    BYTE verifier[16] = {0};
    if (fread(secret, 1, 64, stdin) != 64 || strspn(secret, "0123456789abcdef") != 64)
        return FALSE;
    BOOL ok = NTOWFv1A(secret, 64, verifier);
    SecureZeroMemory(secret, sizeof(secret));
    if (!ok) return FALSE;
    FILE* f = fopen("fixture.sam", "wbx");
    if (!f) return FALSE;
    fputs("fixture:LOOP::", f);
    for (size_t i=0; i<sizeof(verifier); ++i) fprintf(f, "%02x", verifier[i]);
    SecureZeroMemory(verifier, sizeof(verifier));
    fputs(":::\n", f);
    return fclose(f) == 0;
}

int main(void)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    WSADATA w;
    CHECK(WSAStartup(MAKEWORD(2,2), &w) == 0);
    CHECK(WTSRegisterWtsApiFunctionTable(FreeRDP_InitWtsApi()));
    CHECK(winpr_InitializeSSL(WINPR_SSL_INIT_DEFAULT));
    CHECK(account());
    SOCKET listener = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    CHECK(listener != INVALID_SOCKET);
    BOOL exclusive = TRUE;
    CHECK(!setsockopt(listener, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (char*)&exclusive, sizeof(exclusive)));
    struct sockaddr_in addr = { .sin_family=AF_INET, .sin_port=0 };
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int size = sizeof(addr);
    CHECK(!bind(listener, (struct sockaddr*)&addr, size));
    CHECK(!getsockname(listener, (struct sockaddr*)&addr, &size));
    CHECK(addr.sin_addr.s_addr == htonl(INADDR_LOOPBACK) && addr.sin_port);
    CHECK(!listen(listener, 1));
    printf("PORT %u\n", (unsigned)ntohs(addr.sin_port));
    fd_set fds;
    FD_ZERO(&fds);
    FD_SET(listener, &fds);
    struct timeval wait = { 10, 0 };
    CHECK(select(0, &fds, NULL, NULL, &wait) == 1);
    SOCKET fd = accept(listener, (struct sockaddr*)&addr, &size);
    closesocket(listener);
    CHECK(fd != INVALID_SOCKET && fd <= INT_MAX && addr.sin_addr.s_addr == htonl(INADDR_LOOPBACK));
    freerdp_peer* p = freerdp_peer_new((int)fd);
    CHECK(p);
    p->ContextSize = sizeof(rdpContext);
    p->ContextNew = context_new;
    p->ContextFree = context_free;
    CHECK(freerdp_peer_context_new(p));
    rdpSettings* s = p->context->settings;
    rdpPrivateKey* k = freerdp_key_new_from_file_enc("key.pem", NULL);
    rdpCertificate* cert = freerdp_certificate_new_from_file("cert.pem");
    CHECK(k && cert);
    CHECK(freerdp_settings_set_pointer_len(s, FreeRDP_RdpServerRsaKey, k, 1));
    CHECK(freerdp_settings_set_pointer_len(s, FreeRDP_RdpServerCertificate, cert, 1));
    CHECK(freerdp_settings_set_string(s, FreeRDP_NtlmSamFile, "fixture.sam"));
    CHECK(freerdp_settings_set_uint16(s, FreeRDP_TLSMinVersion, 0x0303));
    CHECK(freerdp_settings_set_uint32(s, FreeRDP_ColorDepth, 32));
#define OPTION(n,b) CHECK(freerdp_settings_set_bool(s, FreeRDP_##n, b))
    OPTION(Authentication, TRUE);
    OPTION(NlaSecurity, TRUE);
    OPTION(TlsSecurity, FALSE);
    OPTION(RdpSecurity, FALSE);
    OPTION(ExtSecurity, FALSE);
    OPTION(RdstlsSecurity, FALSE);
    OPTION(AadSecurity, FALSE);
    OPTION(SupportMultitransport, FALSE);
    p->Logon = logon;
    p->PostConnect = connected;
    p->Activate = activate;
    p->context->input->KeyboardEvent = key;
    p->context->input->MouseEvent = mouse;
    CHECK(p->Initialize(p));
    ULONGLONG deadline = GetTickCount64() + 20000;
    while (GetTickCount64() < deadline) {
        HANDLE handles[32];
        DWORD n = p->GetEventHandles(p, handles, 31);
        CHECK(n && n <= 31);
        handles[n++] = WTSVirtualChannelManagerGetEventHandle(vcm);
        DWORD status = WaitForMultipleObjects(n, handles, FALSE, 200);
        if (status == WAIT_TIMEOUT) continue;
        CHECK(status != WAIT_FAILED);
        if (!p->CheckFileDescriptor(p)) break;
        /* FreeRDP initializes drdynvc only once. The DISP fixture must wait
           for the static channel to join before opening the manager. */
        if (getenv("ASHELL_FIXTURE_DISP")) {
            if (!WTSVirtualChannelManagerCheckFileDescriptorEx(vcm, active)) break;
            if (active) CHECK(start_display(p));
        } else if (!WTSVirtualChannelManagerCheckFileDescriptor(vcm)) break;
    }
    channels_stop();
    p->Disconnect(p);
    freerdp_peer_context_free(p);
    freerdp_peer_free(p);
    WSACleanup();
    puts("EXIT");
    return 0;
}
