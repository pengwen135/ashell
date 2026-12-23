#ifndef ASHELL_NATIVE_H
#define ASHELL_NATIVE_H
#include "bridge.h"
#include <freerdp/config.h>
#include <freerdp/freerdp.h>
#include <freerdp/client/cliprdr.h>
#include <freerdp/client/disp.h>
#include <freerdp/client/rdpgfx.h>
#include <winpr/synch.h>
#include <string.h>
#include "file_clipboard.h"
#include "mapping.h"

void ash_gfx_connect(ash_session* s, RdpgfxClientContext* gfx);
void ash_gfx_disconnect(ash_session* s);
void ash_gfx_network(ash_session* s);
UINT32 ash_gfx_probe(void);
UINT32 ash_gfx_filter(BOOL avc444);
UINT32 ash_gfx_no_avc_filter(void);

struct ash_session {
    rdpContext context; /* freerdp_context_new allocates the whole structure */
    uintptr_t token;
    BOOL connected, certificate_accepted;
#ifdef _WIN32
    BOOL audio_enabled;
    volatile LONG audio_volume, audio_devices, audio_failures;
#endif
    HANDLE input_event;
    ash_graphics graphics;
    RdpgfxClientContext* gfx;
    UINT64 gfx_damage_generation; /* Last observed for this gfx, including after recovery. */
    pcRdpgfxCapsConfirm confirm;
    pcRdpgfxDecodeResult decode;
    pNetworkCharacteristicsResult net_result;
    int failure;
    CRITICAL_SECTION lock;
    pSendChannelData send_channel;
    pReceiveChannelData receive_channel;
    UINT32 drive_id, drive_mode, drive_file_limit;
    BOOL drive_reject, drive_warning;
    BYTE drive_prefix[64];
    size_t drive_prefix_used;
    int drive_state;
    ash_mapping mapping;
    void (*drive_event)(uintptr_t, int, const BYTE*, size_t, size_t);
    BOOL drive_started;
    size_t drive_total, drive_used;
    BYTE drive_header[466]; /* 56 + (prefix, 200 units, NUL), no WRITE body */
    DispClientContext* display;
    UINT64 max_area;
    CliprdrClientContext* clip;
    ash_files files;
    BOOL to_remote, from_remote;
    BOOL clip_ready, requesting, superseded, request_again;
    /* The anonymous in-flight reply and the latest deferred list differ. */
    UINT64 text_offer, text_request;
    UINT32 text_offer_sequence;
    void (*observe_list)(ash_session*, UINT32);
    /* Anonymous format-list receipts are shared with file publications. */
    int paste_status; /* 0 idle, 1 waiting, 2 accepted, 3 draining old ACKs, -1 refused */
    BYTE* text;
    UINT32 text_size;
    ash_cursor cursor;
    ash_shape* shapes[ASH_CURSOR_SLOTS];
};
void ash_cursor_register(ash_session* s);
#ifdef _WIN32
void ash_audio_channels(ash_session* s);
#endif
void ash_cursor_free(ash_session* s);
void ash_observe_drive(ash_session* s);
BOOL ash_subscribe(ash_session* s);
void ash_clear_text(ash_session* s);
#endif
