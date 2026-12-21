/* Independent control for the synthetic peer. This is not the AShell helper. */
#include <freerdp/freerdp.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/crypto/certificate.h>
#include <freerdp/channels/channels.h>
#include <freerdp/client/channels.h>
#include <freerdp/client/cmdline.h>
#include <freerdp/client/cliprdr.h>
#include <freerdp/addin.h>
#include <freerdp/event.h>
#include <freerdp/input.h>
#include <freerdp/settings.h>
#include <winpr/winsock.h>
#include <stdio.h>
#define REQUIRE(x) do { if (!(x)) { printf("FAIL %d\n", __LINE__); return 1; } } while(0)
static char pin[65];
static unsigned port;
static BOOL pinned;
static volatile LONG clip_received;

static int verify(freerdp* f, const BYTE* data, size_t len, const char* host, UINT16 n, DWORD flags)
{
    if (!data || !len || len > 65536 || !host || strcmp(host,"127.0.0.1") || n != port ||
        (flags & (VERIFY_CERT_FLAG_GATEWAY | VERIFY_CERT_FLAG_REDIRECT | VERIFY_CERT_FLAG_HTTP)))
        return -1;
    char* pem = calloc(len+1,1);
    if (!pem) return -1;
    memcpy(pem,data,len);
    rdpCertificate* cert = freerdp_certificate_new_from_pem(pem);
    free(pem);
    if (!cert) return -1;
    char* fp = freerdp_certificate_get_fingerprint_by_hash_ex(cert,"sha256",FALSE);
    pinned = fp && !_stricmp(fp,pin);
    free(fp);
    freerdp_certificate_free(cert);
    if (pinned) puts("PIN");
    return pinned ? 1 : -1;
}

static BOOL no_redirect(freerdp* f) { return FALSE; }

static BOOL load(freerdp* f)
{
    return freerdp_client_load_addins(f->context->channels,f->context->settings);
}

static BOOL post(freerdp* f)
{
    rdpSettings* s = f->context->settings;
    UINT32 protocol = freerdp_settings_get_uint32(s,FreeRDP_SelectedProtocol);
    BOOL nla = freerdp_settings_get_bool(s,FreeRDP_NlaSecurity);
    BOOL tlsOnly = freerdp_settings_get_bool(s,FreeRDP_TlsSecurity);
    printf("SELECTED_%u_NLA_%d_TLS_OPTION_%d\n",protocol,nla,tlsOnly);
    /* PROTOCOL_HYBRID is the TLS-protected CredSSP protocol. */
    return pinned && protocol == 2 && nla && !tlsOnly && gdi_init(f,PIXEL_FORMAT_RGBX32);
}

static UINT monitor(CliprdrClientContext* c,const CLIPRDR_MONITOR_READY* msg)
{
    CLIPRDR_GENERAL_CAPABILITY_SET general = {
        CB_CAPSTYPE_GENERAL,CB_CAPSTYPE_GENERAL_LEN,CB_CAPS_VERSION_2,CB_USE_LONG_FORMAT_NAMES };
    CLIPRDR_CAPABILITIES caps = {0};
    caps.common.msgType = CB_CLIP_CAPS;
    caps.cCapabilitiesSets = 1;
    caps.capabilitySets = (CLIPRDR_CAPABILITY_SET*)&general;
    UINT rc = c->ClientCapabilities(c,&caps);
    if (rc) return rc;
    CLIPRDR_FORMAT format = {CF_UNICODETEXT,NULL};
    CLIPRDR_FORMAT_LIST list = {0};
    list.common.msgType = CB_FORMAT_LIST;
    list.numFormats = 1;
    list.formats = &format;
    return c->ClientFormatList(c,&list);
}

static UINT request(CliprdrClientContext* c,const CLIPRDR_FORMAT_DATA_REQUEST* msg)
{
    if (msg->requestedFormatId != CF_UNICODETEXT) return ERROR_INVALID_DATA;
    static const WCHAR text[] = L"client-text";
    CLIPRDR_FORMAT_DATA_RESPONSE reply = {0};
    reply.common.msgType = CB_FORMAT_DATA_RESPONSE;
    reply.common.msgFlags = CB_RESPONSE_OK;
    reply.common.dataLen = sizeof(text);
    reply.requestedFormatData = (const BYTE*)text;
    return c->ClientFormatDataResponse(c,&reply);
}

static UINT formats(CliprdrClientContext* c,const CLIPRDR_FORMAT_LIST* list)
{
    if (list->numFormats != 1 || list->formats[0].formatId != CF_UNICODETEXT)
        return ERROR_INVALID_DATA;
    CLIPRDR_FORMAT_LIST_RESPONSE ack = {0};
    ack.common.msgType = CB_FORMAT_LIST_RESPONSE;
    ack.common.msgFlags = CB_RESPONSE_OK;
    UINT rc = c->ClientFormatListResponse(c,&ack);
    if (rc) return rc;
    CLIPRDR_FORMAT_DATA_REQUEST req = {0};
    req.common.msgType = CB_FORMAT_DATA_REQUEST;
    req.requestedFormatId = CF_UNICODETEXT;
    return c->ClientFormatDataRequest(c,&req);
}

static UINT response(CliprdrClientContext* c,const CLIPRDR_FORMAT_DATA_RESPONSE* msg)
{
    static const WCHAR expected[] = L"server-text";
    if (msg->common.msgFlags != CB_RESPONSE_OK || msg->common.dataLen != sizeof(expected) ||
        !msg->requestedFormatData || memcmp(msg->requestedFormatData,expected,sizeof(expected)))
        return ERROR_INVALID_DATA;
    puts("CLIP_OUT");
    InterlockedExchange(&clip_received,1);
    return 0;
}

static void channel(void* ctx,const ChannelConnectedEventArgs* e)
{
    if (!e->pInterface || strcmp(e->name,CLIPRDR_SVC_CHANNEL_NAME)) return;
    CliprdrClientContext* c = e->pInterface;
    c->custom = ctx;
    c->MonitorReady = monitor;
    c->ServerFormatList = formats;
    c->ServerFormatDataRequest = request;
    c->ServerFormatDataResponse = response;
}

static BOOL pixels(rdpGdi* g)
{
    if (!g || !g->primary_buffer || g->width!=256 || g->height!=240) return FALSE;
    for (int y=0;y<240;y++)
        for (int x=0;x<256;x++) {
            BYTE* p=g->primary_buffer+g->stride*y+x*4;
            if (p[0]!=(x<128?0x34:0xc2) || p[1]!=0x7a || p[2]!=0x51) return FALSE;
        }
    return TRUE;
}

int main(void)
{
    setvbuf(stdout,NULL,_IONBF,0);
    char pwd[65]={0};
    REQUIRE(scanf("%u %64[0-9A-F] %64[0-9a-f]",&port,pin,pwd)==3 &&
            port>0 && port<=65535 && strlen(pin)==64 && strlen(pwd)==64);
    WSADATA w;
    REQUIRE(WSAStartup(MAKEWORD(2,2),&w)==0);
    REQUIRE(freerdp_register_addin_provider(freerdp_channels_load_static_addin_entry,0)==0);
    freerdp* f=freerdp_new();
    REQUIRE(f && freerdp_context_new(f));
    f->VerifyX509Certificate=verify;
    f->Redirect=no_redirect;
    f->LoadChannels=load;
    f->PostConnect=post;
    f->PostDisconnect=gdi_free;
    rdpContext* ctx=f->context;
    rdpSettings* s=ctx->settings;
#define SET(t,n,v) REQUIRE(freerdp_settings_set_##t(s,FreeRDP_##n,v))
    SET(string,ServerHostname,"127.0.0.1");
    SET(uint32,ServerPort,port);
    SET(string,Username,"fixture");
    SET(string,Domain,"LOOP");
    SET(string,Password,pwd);
    SecureZeroMemory(pwd,sizeof(pwd));
    SET(bool,Authentication,TRUE);
    SET(bool,NegotiateSecurityLayer,TRUE);
    SET(bool,NlaSecurity,TRUE);
    SET(bool,TlsSecurity,FALSE);
    SET(bool,RdpSecurity,FALSE);
    SET(bool,ExtSecurity,FALSE);
    SET(bool,AadSecurity,FALSE);
    SET(bool,RdstlsSecurity,FALSE);
    SET(bool,GatewayEnabled,FALSE);
    SET(bool,AutoReconnectionEnabled,FALSE);
    SET(bool,IgnoreCertificate,FALSE);
    SET(bool,AutoAcceptCertificate,FALSE);
    SET(bool,ExternalCertificateManagement,TRUE);
    SET(uint16,TLSMinVersion,0x303);
    SET(uint32,DesktopWidth,256);
    SET(uint32,DesktopHeight,240);
    SET(uint32,ColorDepth,32);
    SET(bool,SoftwareGdi,TRUE);
    SET(bool,SupportGraphicsPipeline,FALSE);
    SET(bool,SupportMultitransport,FALSE);
    SET(bool,SupportMultitransportUdp,FALSE);
    SET(bool,AudioCapture,FALSE);
    SET(bool,AudioPlayback,FALSE);
    SET(bool,RedirectDrives,FALSE);
    SET(bool,RedirectHomeDrive,FALSE);
    SET(bool,RedirectSmartCards,FALSE);
    SET(bool,RedirectPrinters,FALSE);
    SET(bool,RedirectSerialPorts,FALSE);
    SET(bool,RedirectParallelPorts,FALSE);
    SET(bool,RedirectWebAuthN,FALSE);
    SET(bool,SupportSSHAgentChannel,FALSE);
    SET(bool,RedirectClipboard,TRUE);
    SET(uint32,ClipboardFeatureMask,CLIPRDR_FLAG_LOCAL_TO_REMOTE|CLIPRDR_FLAG_REMOTE_TO_LOCAL);
    SET(bool,DeviceRedirection,TRUE);
    REQUIRE(!freerdp_settings_get_uint32(s,FreeRDP_DeviceCount) &&
            !freerdp_settings_get_string(s,FreeRDP_DrivesToRedirect) &&
            !freerdp_settings_get_string(s,FreeRDP_CertificateAcceptedFingerprints));
    char path[MAX_PATH];
    DWORD size=GetFullPathNameA("share",MAX_PATH,path,NULL);
    REQUIRE(size && size<MAX_PATH);
    const char* args[]={"AShell",path};
    RDPDR_DEVICE* device=freerdp_device_new(RDPDR_DTYP_FILESYSTEM,2,args);
    REQUIRE(device && freerdp_device_collection_add(s,device));
    REQUIRE(PubSub_SubscribeChannelConnected(ctx->pubSub,channel)>=0);
    REQUIRE(freerdp_connect(f));
    BOOL sent=FALSE;
    ULONGLONG limit=GetTickCount64()+8000;
    while (GetTickCount64()<limit) {
        HANDLE events[64];
        DWORD n=freerdp_get_event_handles(ctx,events,64);
        REQUIRE(n && n<=64);
        DWORD status=WaitForMultipleObjects(n,events,FALSE,40);
        REQUIRE(status!=WAIT_FAILED);
        if (status!=WAIT_TIMEOUT && !freerdp_check_event_handles(ctx)) break;
        if (!sent && pixels(ctx->gdi)) {
            puts("PIXELS");
            sent=TRUE;
            REQUIRE(freerdp_input_send_keyboard_event(ctx->input,0,30));
            REQUIRE(freerdp_input_send_keyboard_event(ctx->input,KBD_FLAGS_RELEASE,30));
            REQUIRE(freerdp_input_send_mouse_event(ctx->input,0x9000,51,62));
            REQUIRE(freerdp_input_send_mouse_event(ctx->input,0x1000,51,62));
        }
        if (sent && clip_received &&
            GetFileAttributesW(L"share\\下载\\from-server.bin")!=INVALID_FILE_ATTRIBUTES &&
            limit>GetTickCount64()+1000) limit=GetTickCount64()+1000;
    }
    REQUIRE(freerdp_disconnect(f));
    freerdp_context_free(f);
    freerdp_free(f);
    WSACleanup();
    return sent && clip_received ? 0 : 1;
}
