/* Standalone WinMM double. No playback device, microphone or remote endpoint. */
#include "../native.h"
#include <mmsystem.h>
#include <assert.h>

static BOOL present, fail_write;
static unsigned writes, closes;
static INT16 captured[2];

static MMRESULT test_open(LPHWAVEOUT out, UINT id, LPCWAVEFORMATEX format,
                          DWORD_PTR callback, DWORD_PTR user, DWORD flags)
{
    assert(id == WAVE_MAPPER && !callback && !user);
    assert(format->nBlockAlign == 4 && format->nAvgBytesPerSec == 192000);
    if (!present)
        return MMSYSERR_NODRIVER;
    if (flags == WAVE_FORMAT_QUERY)
        assert(!out);
    else
        *out = (HWAVEOUT)(uintptr_t)1;
    return MMSYSERR_NOERROR;
}

static MMRESULT test_write(HWAVEOUT out, WAVEHDR* hdr, UINT size)
{
    assert(out && size == sizeof(*hdr) && hdr->dwBufferLength == sizeof(captured));
    if (fail_write)
        return MMSYSERR_ERROR;
    memcpy(captured, hdr->lpData, sizeof(captured));
    hdr->dwFlags |= WHDR_DONE;
    writes++;
    return MMSYSERR_NOERROR;
}

#define waveOutOpen test_open
#define waveOutWrite test_write
#define waveOutPrepareHeader(out, hdr, size) MMSYSERR_NOERROR
#define waveOutUnprepareHeader(out, hdr, size) MMSYSERR_NOERROR
#define waveOutReset(out) ((void)0)
#define waveOutClose(out) (closes++, MMSYSERR_NOERROR)
#include "../audio_windows.c"

int main(void)
{
    ash_session session = {0};
    session.audio_volume = 100;
    ash_speaker speaker = {0};
    speaker.session = &session;
    rdpsndDevicePlugin* plugin = &speaker.plugin;
    AUDIO_FORMAT format = {0};
    format.wFormatTag = WAVE_FORMAT_PCM;
    format.nChannels = 2;
    format.wBitsPerSample = 16;
    format.nSamplesPerSec = 48000;
    const INT16 samples[] = { -30000, 20000 };
    assert(!session.audio_devices && !session.audio_failures);
    assert(speaker_open(plugin, &format, 0));
    assert(!session.audio_devices && !speaker.output && session.audio_failures == 1);
    speaker_play(plugin, (const BYTE*)samples, sizeof(samples));
    assert(writes == 0);
    present = TRUE;
    speaker.retry = 0;
    session.audio_volume = 0;
    speaker_play(plugin, (const BYTE*)samples, sizeof(samples));
    assert(session.audio_devices == 1 && !session.audio_failures);
    assert(writes == 1 && !captured[0] && !captured[1]);
    const LONG levels[] = { 100, 37, 0, 37 };
    for (size_t i = 0; i < ARRAYSIZE(levels); ++i)
    {
        session.audio_volume = levels[i];
        speaker_play(plugin, (const BYTE*)samples, sizeof(samples));
        assert(writes == i + 2);
        assert(captured[0] == -300 * levels[i] && captured[1] == 200 * levels[i]);
    }
    fail_write = TRUE;
    speaker_play(plugin, (const BYTE*)samples, sizeof(samples));
    assert(!session.audio_devices && !speaker.output && closes == 1);
    speaker_close(plugin);
    assert(closes == 1 && writes == 5 && !session.audio_failures);
    BYTE mono[] = {0, 128, 255};
    scale_pcm(mono, mono, sizeof(mono), 8, 0);
    assert(mono[0] == 128 && mono[1] == 128 && mono[2] == 128);
    return 0;
}
