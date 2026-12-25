#ifndef ASHELL_BRIDGE_H
#define ASHELL_BRIDGE_H
#include <stdint.h>
#include <stdlib.h>

typedef struct ash_session ash_session;

enum { ASH_CURSOR_SIDE = 96, ASH_CURSOR_SLOTS = 128 };
typedef struct {
    uint32_t width, height, hot_x, hot_y;
    uint8_t rgba[ASH_CURSOR_SIDE * ASH_CURSOR_SIDE * 4];
} ash_shape;
typedef struct {
    ash_shape* shape;
    uint64_t revision;
    uint32_t x, y;
    int positioned, hidden;
} ash_cursor;
const ash_cursor* ash_cursor_get(ash_session* s);

ash_session* ash_new(uintptr_t token, const char* home, const char* config, const char* licenses);
int ash_configure(ash_session* s, const char* host, int port, const char* user,
                  const char* domain, const char* password, int width, int height,
                  const char* drive, int to_remote, int from_remote, int file_to, int file_from, int disable_avc);
int ash_connect(ash_session* s);
void ash_audio_enable(ash_session* s);
int ash_audio_update(ash_session* s, int volume);
int ash_drive_listen(ash_session* s);
int ash_drive_warning(ash_session* s);
void ash_drive_file_limit(ash_session* s, uint32_t limit);
void ash_drive_mode(ash_session* s, uint32_t mode);
void ash_wake(ash_session* s);
int ash_poll(ash_session* s, uint32_t wait_ms);
typedef struct {
    uint32_t probe, caps, codec, decoder, pictures, measured, rtt, bandwidth, failed;
    uint64_t adapter;
    uint32_t subresource, recovery;
} ash_graphics;
ash_graphics ash_graphics_snapshot(ash_session* s);
ash_graphics ash_gfx_checkpoint(ash_session* s);
enum { ASH_GFX_NORMAL, ASH_GFX_FAILED, ASH_GFX_SYNC, ASH_GFX_FATAL };
typedef struct { uint32_t x, y, w, h; } ash_blit;
int ash_gfx_recover(ash_session* s, int width, int height, ash_blit* copied, uint32_t capacity);
int ash_gfx_resume(ash_session* s);
enum { ASH_UNKNOWN, ASH_NEGOTIATING, ASH_ALLOWED, ASH_DENIED };
typedef struct { int drive, clip, display; } ash_capabilities;
ash_capabilities ash_snapshot(ash_session* s);

enum { ASH_MAP_READ = 65536, ASH_MAP_INPUT = ASH_MAP_READ + 32 };
typedef struct {
    uint32_t serial, file, major, minor, size, remaining_ms;
    int state, retired;
} ash_map_request;
int ash_map_configure(ash_session* s, int create_files);
int ash_map_enable(ash_session* s, int (*guard)(uintptr_t, int));
ash_map_request ash_map_poll(ash_session* s, uint8_t* input);
int ash_map_reply(ash_session* s, uint32_t serial, uint32_t status,
                  const uint8_t* data, size_t length);
void ash_map_stop(ash_session* s);

enum {
    ASH_FILE_DESCRIPTOR = 1, ASH_FILE_BYTES, ASH_FILE_NEED_LIST,
    ASH_FILE_NEED_SIZE, ASH_FILE_NEED_RANGE, ASH_FILE_FAILED,
    ASH_FILE_IMAGE, ASH_FILE_NEED_IMAGE
};
enum {
    ASH_FILE_STOP = 1, ASH_FILE_RESET, ASH_FILE_FETCH, ASH_FILE_OFFER,
    ASH_FILE_SIZE, ASH_FILE_RANGE, ASH_FILE_REPLY, ASH_FILE_REJECT_SOURCE,
    ASH_FILE_IMAGE_RANGE, ASH_FILE_OFFER_IMAGE
};
typedef struct {
    uint32_t revision, index, offset, length;
    int to, from, transport, published, event, failed;
} ash_file_snapshot;
ash_file_snapshot ash_file_poll(ash_session* s, uint8_t* data, size_t capacity);
int ash_file_action(ash_session* s, uint32_t revision, int op, uint32_t index,
                    uint32_t offset, uint32_t count, const uint8_t* data, size_t size);
int ash_error(ash_session* s);
void ash_abort(ash_session* s);
void ash_destroy(ash_session* s);
void ash_secret_free(char* text);

uint8_t* ash_pixels(ash_session* s, int width, int height, uint32_t* stride);
int ash_key(ash_session* s, int code, int extended, int down);
int ash_text(ash_session* s, const uint16_t* text, size_t length);
int ash_mouse(ash_session* s, int x, int y, int flags);
int ash_layout(ash_session* s, int width, int height);
void ash_reset_text(ash_session* s);
int ash_paste_begin(ash_session* s, const uint8_t* data, size_t length);
int ash_publish_begin(ash_session* s, const uint8_t* data, size_t length);
int ash_paste_status(ash_session* s, int action);
uint32_t ash_clip_sequence(void);
void ash_track_text(ash_session* s);
int ash_clipboard(ash_session* s, const uint8_t* data, size_t length);
#endif
