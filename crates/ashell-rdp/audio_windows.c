//go:build windows && cgo

/* FreeRDP 3.35 handles RDPSND negotiation, DSP decoding and wave confirms.
 * Its stock winmm backend calls waveOutSetVolume on open and on server
 * volume changes. Use the public device interface and scale private PCM
 * instead. Each SVC/DVC device owns its buffers until WinMM releases them. */
#include "native.h"
#include <mmsystem.h>
#include <freerdp/addin.h>
#include <freerdp/client/cmdline.h>
#include <freerdp/client/rdpsnd.h>
#include <freerdp/settings.h>

typedef struct {
    rdpsndDevicePlugin plugin;
    ash_session* session;
    HWAVEOUT output;
    WAVEFORMATEX format;
    WAVEHDR* slots[16];
    BOOL available;
    ULONGLONG retry;
} ash_speaker;

static void availability(ash_speaker* speaker, BOOL available)
{
    if (speaker->available != available)
    {
        speaker->available = available;
        InterlockedExchangeAdd(&speaker->session->audio_devices, available ? 1 : -1);
    }
}

static BOOL pcm(rdpsndDevicePlugin* plugin, const AUDIO_FORMAT* f)
{
    (void)plugin;
    return f && f->wFormatTag == WAVE_FORMAT_PCM &&
           (f->wBitsPerSample == 8 || f->wBitsPerSample == 16) &&
           (f->nChannels == 1 || f->nChannels == 2) &&
           f->nSamplesPerSec >= 8000 && f->nSamplesPerSec <= 192000;
}

/* Publish readiness after negotiation even before the first audible packet.
 * WAVE_FORMAT_QUERY never opens a device. Open/Write remain authoritative. */
static UINT speaker_formats(rdpsndDevicePlugin* plugin, const AUDIO_FORMAT* formats, size_t count)
{
    ash_speaker* speaker = (ash_speaker*)plugin;
    BOOL supported = FALSE;
    for (size_t i = 0; i < count && i < 128; ++i)
    {
        const AUDIO_FORMAT* f = &formats[i];
        if (!pcm(plugin, f))
            continue;
        WAVEFORMATEX fmt = {0};
        fmt.wFormatTag = WAVE_FORMAT_PCM;
        fmt.nChannels = f->nChannels;
        fmt.nSamplesPerSec = f->nSamplesPerSec;
        fmt.wBitsPerSample = f->wBitsPerSample;
        fmt.nBlockAlign = fmt.nChannels * fmt.wBitsPerSample / 8;
        fmt.nAvgBytesPerSec = fmt.nSamplesPerSec * fmt.nBlockAlign;
        if (waveOutOpen(NULL, WAVE_MAPPER, &fmt, 0, 0, WAVE_FORMAT_QUERY) == MMSYSERR_NOERROR)
        {
            supported = TRUE;
            break;
        }
    }
    availability(speaker, supported);
    return CHANNEL_RC_OK;
}

static void scale_pcm(BYTE* dst, const BYTE* src, size_t size, WORD bits, LONG volume)
{
    if (volume == 100)
        memcpy(dst, src, size);
    else if (bits == 8)
    {
        for (size_t i = 0; i < size; ++i)
            dst[i] = (BYTE)(128 + ((int)src[i] - 128) * volume / 100);
    }
    else
    {
        for (size_t i = 0; i + 1 < size; i += 2)
        {
            INT16 sample;
            memcpy(&sample, src + i, sizeof(sample));
            sample = (INT16)(sample * volume / 100);
            memcpy(dst + i, &sample, sizeof(sample));
        }
    }
}

static BOOL release_slot(ash_speaker* speaker, WAVEHDR** slot)
{
    if (!*slot)
        return TRUE;
    if (waveOutUnprepareHeader(speaker->output, *slot, sizeof(WAVEHDR)) != MMSYSERR_NOERROR)
        return FALSE;
    free(*slot);
    *slot = NULL;
    return TRUE;
}

static void speaker_close(rdpsndDevicePlugin* plugin)
{
    ash_speaker* speaker = (ash_speaker*)plugin;
    availability(speaker, FALSE);
    if (!speaker->output)
        return;
    waveOutReset(speaker->output);
    for (size_t i = 0; i < ARRAYSIZE(speaker->slots); ++i)
        release_slot(speaker, &speaker->slots[i]);
    if (waveOutClose(speaker->output) == MMSYSERR_NOERROR)
        speaker->output = NULL;
}

static void speaker_free(rdpsndDevicePlugin* plugin)
{
    speaker_close(plugin);
    free(plugin);
}

static void try_output(ash_speaker* speaker)
{
    if (GetTickCount64() < speaker->retry || !speaker->format.nBlockAlign)
        return;
    speaker->retry = GetTickCount64() + 2000;
    if (speaker->output)
        speaker_close(&speaker->plugin);
    if (speaker->output)
        return;
    HWAVEOUT output = NULL;
    if (waveOutOpen(&output, WAVE_MAPPER, &speaker->format, 0, 0, CALLBACK_NULL) == MMSYSERR_NOERROR)
    {
        speaker->output = output;
        availability(speaker, TRUE);
    }
}

static BOOL speaker_open(rdpsndDevicePlugin* plugin, const AUDIO_FORMAT* f, UINT32 latency)
{
    (void)latency;
    ash_speaker* speaker = (ash_speaker*)plugin;
    ZeroMemory(&speaker->format, sizeof(speaker->format));
    if (pcm(plugin, f))
    {
        WAVEFORMATEX* fmt = &speaker->format;
        fmt->wFormatTag = WAVE_FORMAT_PCM;
        fmt->nChannels = f->nChannels;
        fmt->nSamplesPerSec = f->nSamplesPerSec;
        fmt->wBitsPerSample = f->wBitsPerSample;
        fmt->nBlockAlign = fmt->nChannels * fmt->wBitsPerSample / 8;
        fmt->nAvgBytesPerSec = fmt->nSamplesPerSec * fmt->nBlockAlign;
        speaker->retry = 0;
        try_output(speaker);
    }
    /* A device error must not become a fatal RDPSND channel error. */
    return TRUE;
}

static UINT speaker_play(rdpsndDevicePlugin* plugin, const BYTE* data, size_t size)
{
    ash_speaker* speaker = (ash_speaker*)plugin;
    const WAVEFORMATEX* fmt = &speaker->format;
    if (!data || !size || !fmt->nBlockAlign || size % fmt->nBlockAlign || size > 256 * 1024)
        return 0;
    if (!speaker->available)
        try_output(speaker);
    if (!speaker->available)
        return 0;
    WAVEHDR** slot = NULL;
    size_t queued = 0;
    for (size_t i = 0; i < ARRAYSIZE(speaker->slots); ++i)
    {
        WAVEHDR** current = &speaker->slots[i];
        if (*current && ((*current)->dwFlags & WHDR_DONE))
            release_slot(speaker, current);
        if (*current)
            queued += (*current)->dwBufferLength;
        else
            slot = current;
    }
    if (!slot || queued >= fmt->nAvgBytesPerSec / 5)
        return 0;
    WAVEHDR* wave = calloc(1, sizeof(WAVEHDR) + size);
    if (!wave)
        return 0;
    wave->lpData = (LPSTR)(wave + 1);
    wave->dwBufferLength = (DWORD)size;
    const LONG volume = InterlockedCompareExchange(&speaker->session->audio_volume, 0, 0);
    scale_pcm((BYTE*)wave->lpData, data, size, fmt->wBitsPerSample, volume);
    if (waveOutPrepareHeader(speaker->output, wave, sizeof(*wave)) == MMSYSERR_NOERROR)
    {
        *slot = wave;
        if (waveOutWrite(speaker->output, wave, sizeof(*wave)) == MMSYSERR_NOERROR)
            return (UINT)(queued * 1000 / fmt->nAvgBytesPerSec);
    }
    else
        free(wave);
    speaker_close(plugin);
    speaker->retry = GetTickCount64() + 2000;
    return 0;
}

static UINT32 speaker_volume(rdpsndDevicePlugin* plugin)
{
    (void)plugin;
    return UINT32_MAX;
}

static UINT VCAPITYPE speaker_entry(PFREERDP_RDPSND_DEVICE_ENTRY_POINTS entry)
{
    ash_speaker* speaker = calloc(1, sizeof(*speaker));
    if (!speaker)
        return CHANNEL_RC_NO_MEMORY;
    speaker->session = (ash_session*)freerdp_rdpsnd_get_context(entry->rdpsnd);
    speaker->plugin.ServerFormatAnnounce = speaker_formats;
    speaker->plugin.FormatSupported = pcm;
    speaker->plugin.Open = speaker_open;
    speaker->plugin.GetVolume = speaker_volume;
    speaker->plugin.Play = speaker_play;
    speaker->plugin.Close = speaker_close;
    speaker->plugin.Free = speaker_free;
    entry->pRegisterRdpsndDevice(entry->rdpsnd, &speaker->plugin);
    return CHANNEL_RC_OK;
}

/* One helper per connection. Chain the validated drive provider unchanged. */
static FREERDP_LOAD_CHANNEL_ADDIN_ENTRY_FN previous_provider;
static PVIRTUALCHANNELENTRY audio_provider(LPCSTR name, LPCSTR subsystem, LPCSTR type, DWORD flags)
{
    if (name && !strcmp(name, "rdpsnd") && subsystem &&
        (!strcmp(subsystem, "ashell") || !strcmp(subsystem, "winmm")))
    {
        PFREERDP_RDPSND_DEVICE_ENTRY entry = speaker_entry;
        return WINPR_FUNC_PTR_CAST(entry, PVIRTUALCHANNELENTRY);
    }
    return previous_provider(name, subsystem, type, flags);
}

void ash_audio_channels(ash_session* s)
{
    if (!s->audio_enabled)
        return;
    rdpSettings* settings = s->context.settings;
    const char* const args[] = { "rdpsnd", "sys:ashell" };
    if (freerdp_get_current_addin_provider() != audio_provider)
    {
        previous_provider = freerdp_get_current_addin_provider();
        if (!previous_provider || freerdp_register_addin_provider(audio_provider, 0) != CHANNEL_RC_OK)
            return;
    }
    if (!freerdp_client_add_static_channel(settings, ARRAYSIZE(args), args) ||
        !freerdp_client_add_dynamic_channel(settings, ARRAYSIZE(args), args))
        return;
    /* load_addins also enables RDPDR from the two explicit RDPSND entries. */
    if (!freerdp_settings_set_bool(settings, FreeRDP_AudioPlayback, TRUE))
        return;
}
