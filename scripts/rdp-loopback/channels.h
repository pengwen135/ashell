/* Fixed test vectors only. No requests use paths supplied by a peer. */
#include <freerdp/server/cliprdr.h>
#include <freerdp/server/rdpdr.h>
#include <winpr/file.h>
#include <stdlib.h>
#include <freerdp/server/disp.h>
#include <freerdp/channels/wtsvc.h>

static DispServerContext* display;

static UINT layout_received(DispServerContext* ctx, const DISPLAY_CONTROL_MONITOR_LAYOUT_PDU* pdu)
{
    if (!pdu || pdu->NumMonitors != 1 || !pdu->Monitors ||
        pdu->Monitors[0].Width != 320 || pdu->Monitors[0].Height != 240 ||
        pdu->Monitors[0].Flags != DISPLAY_CONTROL_MONITOR_PRIMARY)
        return ERROR_INVALID_DATA;
    puts("DISP_LAYOUT");
    return CHANNEL_RC_OK;
}

static BOOL start_display(freerdp_peer* p)
{
    if (display || !getenv("ASHELL_FIXTURE_DISP") ||
        WTSVirtualChannelManagerGetDrdynvcState(vcm) != DRDYNVC_STATE_READY)
        return TRUE;
    display = disp_server_context_new(vcm);
    if (!display) return FALSE;
    display->rdpcontext = p->context;
    display->MaxNumMonitors = 1;
    display->MaxMonitorAreaFactorA = 8192;
    display->MaxMonitorAreaFactorB = 8192;
    display->DispMonitorLayout = layout_received;
    return display->Open(display) == CHANNEL_RC_OK;
}

static CliprdrServerContext* clip;
static RdpdrServerContext* drive;
static UINT32 dev_id, file_id;
static int writing;
static const char content[] = "ashell-loopback-file";

static UINT list_received(CliprdrServerContext* c, const CLIPRDR_FORMAT_LIST* list)
{
    CLIPRDR_FORMAT_LIST_RESPONSE ack = {0};
    ack.common.msgType = CB_FORMAT_LIST_RESPONSE;
    ack.common.msgFlags = CB_RESPONSE_OK;
    UINT rc = c->ServerFormatListResponse(c, &ack);
    if (rc) return rc;
    if (!list->numFormats) {
        puts("CLIP_READY");
        return 0;
    }
    if (list->numFormats != 1 || list->formats[0].formatId != CF_UNICODETEXT)
        return ERROR_INVALID_DATA;
    CLIPRDR_FORMAT_DATA_REQUEST request = {0};
    request.common.msgType = CB_FORMAT_DATA_REQUEST;
    request.requestedFormatId = CF_UNICODETEXT;
    return c->ServerFormatDataRequest(c, &request);
}

static UINT text_received(CliprdrServerContext* c, const CLIPRDR_FORMAT_DATA_RESPONSE* response)
{
    const WCHAR expected[] = L"client-text";
    if (!(response->common.msgFlags & CB_RESPONSE_OK) ||
        response->common.dataLen != sizeof(expected) || !response->requestedFormatData ||
        memcmp(response->requestedFormatData, expected, sizeof(expected)))
        return ERROR_INVALID_DATA;
    puts("CLIP_IN");
    CLIPRDR_FORMAT fmt = { CF_UNICODETEXT, NULL };
    CLIPRDR_FORMAT_LIST list = {0};
    list.common.msgType = CB_FORMAT_LIST;
    list.numFormats = 1;
    list.formats = &fmt;
    return c->ServerFormatList(c, &list);
}

static UINT text_requested(CliprdrServerContext* c, const CLIPRDR_FORMAT_DATA_REQUEST* request)
{
    if (request->requestedFormatId != CF_UNICODETEXT) return ERROR_INVALID_DATA;
    static const WCHAR reply[] = L"server-text";
    CLIPRDR_FORMAT_DATA_RESPONSE response = {0};
    response.common.msgType = CB_FORMAT_DATA_RESPONSE;
    response.common.msgFlags = CB_RESPONSE_OK;
    response.common.dataLen = sizeof(reply);
    response.requestedFormatData = (const BYTE*)reply;
    return c->ServerFormatDataResponse(c, &response);
}

static UINT attached(RdpdrServerContext* c, const RdpdrDevice* d)
{
    if (_strnicmp(d->PreferredDosName, "AShell", 7)) return ERROR_INVALID_DATA;
    if (getenv("ASHELL_FIXTURE_DENY_DRIVE")) {
        puts("DRIVE_DENIED");
        return ERROR_ACCESS_DENIED;
    }
    puts("DRIVE_READY");
    dev_id = d->DeviceId;
    return c->DriveOpenFile(c, c, dev_id, "\\上传\\from-client.bin", GENERIC_READ, FILE_OPEN);
}

static void opened(RdpdrServerContext* c, void* data, UINT32 status, UINT32 device, UINT32 file)
{
    if (status || device != dev_id) { printf("OPEN_%08x\n",status); return; }
    file_id = file;
    UINT rc = writing ? c->DriveWriteFile(c,c,device,file,content,sizeof(content)-1,0)
                      : c->DriveReadFile(c,c,device,file,sizeof(content)-1,0);
    if (rc) printf("IO_%08x\n",rc);
}

static void received(RdpdrServerContext* c, void* data, UINT32 status, const char* buf, UINT32 len)
{
    if (status || len != sizeof(content)-1 || !buf || memcmp(buf,content,len)) {
        puts("READ_FAILED");
        return;
    }
    puts("FILE_IN");
    if (c->DriveCloseFile(c,c,dev_id,file_id)) puts("CLOSE_FAILED");
}

static void sent(RdpdrServerContext* c, void* data, UINT32 status, UINT32 len)
{
    if (status || len != sizeof(content)-1) { puts("WRITE_FAILED"); return; }
    if (c->DriveCloseFile(c,c,dev_id,file_id)) puts("CLOSE_FAILED");
}

static void closed(RdpdrServerContext* c, void* data, UINT32 status)
{
    if (status) { puts("CLOSE_FAILED"); return; }
    if (writing) { puts("FILE_OUT"); return; }
    writing = 1;
    if (c->DriveOpenFile(c,c,dev_id,"\\下载\\from-server.bin",GENERIC_WRITE,FILE_CREATE))
        puts("CREATE_FAILED");
}

static void channels_start(freerdp_peer* p)
{
    if (getenv("ASHELL_FIXTURE_SILENT_CHANNELS")) return;
    if (WTSVirtualChannelManagerIsChannelJoined(vcm,"cliprdr")) {
        clip = cliprdr_server_context_new(vcm);
        if (clip) {
            clip->rdpcontext = p->context;
            clip->useLongFormatNames = TRUE;
            clip->streamFileClipEnabled = FALSE;
            clip->ClientFormatList = list_received;
            clip->ClientFormatDataResponse = text_received;
            clip->ClientFormatDataRequest = text_requested;
            if (clip->Start(clip)) puts("CLIP_FAILED");
        }
    }
    if (WTSVirtualChannelManagerIsChannelJoined(vcm,"rdpdr")) {
        drive = rdpdr_server_context_new(vcm);
        if (drive) {
            drive->supported = RDPDR_DTYP_FILESYSTEM;
            drive->OnDriveCreate = attached;
            drive->OnDriveOpenFileComplete = opened;
            drive->OnDriveReadFileComplete = received;
            drive->OnDriveWriteFileComplete = sent;
            drive->OnDriveCloseFileComplete = closed;
            if (drive->Start(drive)) puts("DRIVE_FAILED");
        }
    }
}

static void channels_stop(void)
{
    if (display) disp_server_context_free(display);
    if (clip) {
        clip->Stop(clip);
        cliprdr_server_context_free(clip);
    }
    if (drive) {
        drive->Stop(drive);
        rdpdr_server_context_free(drive);
    }
}
