//go:build cgo

#include "native.h"
#include <freerdp/addin.h>
#include <freerdp/client/channels.h>
#include <winpr/cast.h>
#include <winpr/sysinfo.h>
#include <winpr/wtsapi.h>

#define MAP_DENIED 0xc0000022u
#define MAP_LIMIT 131072u

static BOOL live(const ash_mapping* m)
{
    return m->registered && !m->retired && m->state == ASH_ALLOWED &&
           m->guard && m->guard(m->session->token, 0);
}

/* Complete only enqueues a channel write in this SDK. Never wait for Rust
 * or retain a pointer into Go while holding the short device lock. */
static UINT finish_irp(IRP* irp, UINT32 status, const BYTE* bytes, size_t length)
{
    const BOOL padding = irp->MajorFunction == IRP_MJ_CREATE ||
                         irp->MajorFunction == IRP_MJ_WRITE ||
                         (irp->MajorFunction == IRP_MJ_DIRECTORY_CONTROL &&
                          irp->MinorFunction != IRP_MN_NOTIFY_CHANGE_DIRECTORY);
    if (!Stream_EnsureRemainingCapacity(irp->output, status ? 5 : length))
    {
        irp->Discard(irp);
        return CHANNEL_RC_NO_MEMORY;
    }
    irp->IoStatus = (NTSTATUS)status;
    if (status)
    {
        Stream_Write_UINT32(irp->output, 0);
        if (padding)
            Stream_Write_UINT8(irp->output, 0);
    }
    else
        Stream_Write(irp->output, bytes, length);
    return irp->Complete(irp);
}

static BOOL read_operation(const IRP* irp)
{
    switch (irp->MajorFunction)
    {
        case IRP_MJ_CREATE:
        case IRP_MJ_CLOSE:
        case IRP_MJ_READ:
        case IRP_MJ_QUERY_INFORMATION:
        case IRP_MJ_QUERY_VOLUME_INFORMATION:
            return irp->MinorFunction == 0;
        case IRP_MJ_DIRECTORY_CONTROL:
            return irp->MinorFunction == IRP_MN_QUERY_DIRECTORY ||
                   irp->MinorFunction == IRP_MN_NOTIFY_CHANGE_DIRECTORY;
        default:
            return FALSE;
    }
}

static UINT map_irp(DEVICE* device, IRP* irp)
{
    ash_mapping* m = (ash_mapping*)device;
    ash_session* s = m->session;
    EnterCriticalSection(&s->lock);
    UINT rc = CHANNEL_RC_OK;
    BOOL duplicate = m->pending_until && m->pending_id == irp->CompletionId;
    for (UINT32 i = 0; i < m->rejected; i++)
        if (m->rejected_ids[i] == irp->CompletionId)
            duplicate = TRUE;
    for (UINT32 i = 0; i < m->count; i++)
        if (m->slots[(m->head + i) % ASH_MAP_QUEUE].irp->CompletionId == irp->CompletionId)
            duplicate = TRUE;
    if (duplicate || m->serial >= MAP_LIMIT || m->rejected >= 32)
    {
        map_retire(m, s->token, ASH_UNKNOWN);
        rc = irp->Discard(irp);
    }
    /* In create mode serialize even unsupported operations on a file:
     * Go must abort a pending writer before a later CLOSE can publish it.
     * Lost, canceled or oversized operations invalidate the entire lease. */
    else if (m->create_files && live(m) &&
             (m->count >= ASH_MAP_QUEUE || irp->device != device || irp->cancelled ||
              Stream_GetRemainingLength(irp->input) >
                  (irp->MajorFunction == IRP_MJ_WRITE ? ASH_MAP_INPUT : 4130)))
    {
        map_retire(m, s->token, ASH_UNKNOWN);
        m->rejected_ids[m->rejected++] = irp->CompletionId;
        rc = finish_irp(irp, MAP_DENIED, NULL, 0);
    }
    else if (!live(m) || (!read_operation(irp) && !(m->create_files && irp->FileId)) ||
             m->count >= ASH_MAP_QUEUE ||
             irp->device != device || irp->cancelled ||
             Stream_GetRemainingLength(irp->input) > (m->create_files ? ASH_MAP_INPUT : 4130))
    {
        m->rejected_ids[m->rejected++] = irp->CompletionId;
        rc = finish_irp(irp, MAP_DENIED, NULL, 0);
    }
    else
    {
        ash_map_slot* slot = &m->slots[(m->head + m->count++) % ASH_MAP_QUEUE];
        slot->serial = ++m->serial;
        slot->expires = GetTickCount64() + 10000;
        slot->irp = irp;
    }
    LeaveCriticalSection(&s->lock);
    return rc;
}

void ash_map_stop(ash_session* s)
{
    if (!s->mapping.configured)
        return;
    EnterCriticalSection(&s->lock);
    map_retire(&s->mapping, s->token, ASH_UNKNOWN);
    LeaveCriticalSection(&s->lock);
}

static UINT map_free(DEVICE* device)
{
    ash_mapping* m = (ash_mapping*)device;
    ash_session* s = m->session;
    EnterCriticalSection(&s->lock);
    map_retire(m, s->token, ASH_UNKNOWN);
    m->registered = FALSE;
    Stream_Free(device->data, TRUE);
    device->data = NULL;
    LeaveCriticalSection(&s->lock);
    return CHANNEL_RC_OK;
}

static UINT VCAPITYPE map_entry(PDEVICE_SERVICE_ENTRY_POINTS ep)
{
    if (!ep || !ep->rdpcontext || !ep->devman || !ep->RegisterDevice || !ep->device ||
        ep->device->Type != RDPDR_DTYP_FILESYSTEM || !ep->device->Name)
        return ERROR_INVALID_PARAMETER;
    ash_session* s = (ash_session*)ep->rdpcontext;
    ash_mapping* m = &s->mapping;
    if (!m->configured || (ep->device != m->configured && ep->device != m->exchange))
        return ERROR_INVALID_PARAMETER;
    const RDPDR_DRIVE* drive = (const RDPDR_DRIVE*)ep->device;
    if (!drive->Path || drive->automount)
        return ERROR_INVALID_PARAMETER;
    if (ep->device == m->exchange && !strcmp(ep->device->Name, "AShell") && drive->Path[0] &&
        strcmp(drive->Path, "*") && strcmp(drive->Path, "%") &&
        strcmp(drive->Path, "DynamicDrives"))
    {
        PVIRTUALCHANNELENTRY original = freerdp_channels_load_static_addin_entry(
            "drive", NULL, "DeviceServiceEntry", 0);
        PDEVICE_SERVICE_ENTRY entry = WINPR_FUNC_PTR_CAST(original, PDEVICE_SERVICE_ENTRY);
        return entry ? entry(ep) : ERROR_INVALID_FUNCTION;
    }
    if (ep->device != m->configured || strcmp(ep->device->Name, ASH_MAP_NAME) ||
        drive->Path[0] || ep->device->Id)
        return ERROR_INVALID_PARAMETER;
    EnterCriticalSection(&s->lock);
    UINT rc = ERROR_INVALID_PARAMETER;
    if (!m->registered && !m->retired && m->guard && m->guard(s->token, 0))
    {
        DEVICE* d = &m->device;
        d->type = RDPDR_DTYP_FILESYSTEM;
        d->name = ASH_MAP_DOS;
        d->IRPRequest = map_irp;
        d->Free = map_free;
        d->data = Stream_New(NULL, sizeof(ASH_MAP_NAME));
        rc = CHANNEL_RC_NO_MEMORY;
        if (d->data)
        {
            Stream_Write(d->data, ASH_MAP_NAME, sizeof(ASH_MAP_NAME));
            rc = ep->RegisterDevice(ep->devman, d);
            if (rc == CHANNEL_RC_OK)
            {
                ep->device->Id = d->id;
                m->registered = TRUE;
            }
            else
            {
                Stream_Free(d->data, TRUE);
                d->data = NULL;
            }
        }
    }
    LeaveCriticalSection(&s->lock);
    return rc;
}

static PVIRTUALCHANNELENTRY provider(LPCSTR name, LPCSTR subsystem, LPCSTR type, DWORD flags)
{
    /* Never return NULL for a drive service lookup: the SDK would then
     * try a dynamic provider. Dispatch the exchange by exact object only. */
    if (name && !strcmp(name, "drive") && type && !strcmp(type, "DeviceServiceEntry"))
    {
        PDEVICE_SERVICE_ENTRY entry = map_entry;
        return WINPR_FUNC_PTR_CAST(entry, PVIRTUALCHANNELENTRY);
    }
    return freerdp_channels_load_static_addin_entry(name, subsystem, type, flags);
}

BOOL ash_map_provider_ok(ash_session* s)
{
    if (!s->mapping.configured)
        return TRUE;
    rdpSettings* settings = s->context.settings;
    const UINT32 index = s->mapping.exchange ? 1 : 0;
    const RDPDR_DRIVE* d = (const RDPDR_DRIVE*)s->mapping.configured;
    return freerdp_get_current_addin_provider() == provider &&
           !freerdp_settings_get_bool(settings, FreeRDP_SupportMultitransport) &&
           !freerdp_settings_get_bool(settings, FreeRDP_AsyncChannels) &&
           d->device.Type == RDPDR_DTYP_FILESYSTEM && d->device.Name &&
           !strcmp(d->device.Name, ASH_MAP_NAME) && d->Path && !d->Path[0] && !d->automount &&
           (!index || freerdp_settings_get_pointer_array_writable(
                          settings, FreeRDP_DeviceArray, 0) == s->mapping.exchange) &&
           freerdp_settings_get_uint32(settings, FreeRDP_DeviceCount) == index + 1 &&
           freerdp_settings_get_pointer_array_writable(settings, FreeRDP_DeviceArray, index) ==
               s->mapping.configured &&
           !freerdp_settings_get_bool(settings, FreeRDP_RedirectDrives) &&
           !freerdp_settings_get_bool(settings, FreeRDP_RedirectHomeDrive) &&
           !freerdp_settings_get_string(settings, FreeRDP_DrivesToRedirect);
}

int ash_map_enable(ash_session* s, int (*guard)(uintptr_t, int))
{
    rdpSettings* settings = s->context.settings;
    ash_mapping* m = &s->mapping;
    if (!guard || m->configured || freerdp_settings_get_uint32(settings, FreeRDP_DeviceCount) !=
        (m->exchange ? 1u : 0u))
        return 0;
    if (!s->send_channel)
        ash_observe_drive(s);
    if (!s->send_channel || !s->receive_channel ||
        !freerdp_settings_set_bool(settings, FreeRDP_DeviceRedirection, TRUE) ||
        freerdp_register_addin_provider(provider, 0) != CHANNEL_RC_OK)
        return 0;
    /* Non-NULL empty path passes rdpdr_add_devices, but cannot register a
     * filesystem in drive_register_drive_path even if dispatch is lost. */
    const char* args[] = { ASH_MAP_NAME, "" };
    RDPDR_DEVICE* device = freerdp_device_new(RDPDR_DTYP_FILESYSTEM, 2, args);
    if (!device || !freerdp_device_collection_add(settings, device))
    {
        freerdp_device_free(device);
        return 0;
    }
    m->configured = device;
    m->session = s;
    m->guard = guard;
    return ash_map_provider_ok(s);
}

ash_map_request ash_map_poll(ash_session* s, uint8_t* input)
{
    ash_mapping* m = &s->mapping;
    ash_map_request q = { 0 };
    EnterCriticalSection(&s->lock);
    if (m->pending_until && GetTickCount64() >= m->pending_until)
        map_retire(m, s->token, ASH_UNKNOWN);
    if (live(m) && m->count && !m->pending_until)
    {
        const ash_map_slot* slot = &m->slots[m->head];
        const IRP* irp = slot->irp;
        const UINT64 now = GetTickCount64();
        if (irp->cancelled || now >= slot->expires)
            map_retire(m, s->token, ASH_UNKNOWN);
        else
        {
            q.serial = slot->serial;
            q.file = irp->FileId;
            q.major = irp->MajorFunction;
            q.minor = irp->MinorFunction;
            q.remaining_ms = (UINT32)(slot->expires - now);
            q.size = (UINT32)Stream_GetRemainingLength(irp->input);
            if (q.size)
                memcpy(input, Stream_ConstPointer(irp->input), q.size);
        }
    }
    q.state = m->state;
    q.retired = m->retired;
    LeaveCriticalSection(&s->lock);
    return q;
}

int ash_map_reply(ash_session* s, uint32_t serial, uint32_t status,
                  const uint8_t* data, size_t length)
{
    ash_mapping* m = &s->mapping;
    int ok = 0;
    EnterCriticalSection(&s->lock);
    if (live(m) && m->count && !m->pending_until && (!status || m->rejected < 32) &&
        (status || (data && length >= 4 && length <= ASH_MAP_READ + 4)))
    {
        ash_map_slot* slot = &m->slots[m->head];
        if (slot->serial == serial && !slot->irp->cancelled && GetTickCount64() < slot->expires)
        {
            IRP* irp = slot->irp;
            if (!status)
            {
                m->pending_id = irp->CompletionId;
                m->pending_until = slot->expires;
            }
            else
                m->rejected_ids[m->rejected++] = irp->CompletionId;
            slot->irp = NULL;
            m->head = (m->head + 1) % ASH_MAP_QUEUE;
            m->count--;
            ok = finish_irp(irp, status, data, length) == CHANNEL_RC_OK;
        }
    }
    if (!ok)
        map_retire(m, s->token, ASH_UNKNOWN);
    LeaveCriticalSection(&s->lock);
    return ok;
}
