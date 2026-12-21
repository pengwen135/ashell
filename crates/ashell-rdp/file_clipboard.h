#ifndef ASHELL_FILE_CLIPBOARD_H
#define ASHELL_FILE_CLIPBOARD_H

/* All accesses under ash_session.lock. There is exactly one outstanding
 * content request. The SDK owns its buffers only for the callback. */
typedef struct {
    BOOL to, from, caps, streams, locks, ready, failed, transport;
    BOOL published, described, descriptor_wait, discard, renew;
    BOOL locked, peer_locked, require_lock, poison;
    UINT32 revision, format, next_id, lock_id, peer_id, stream, expected;
    UINT32 acks, local_format, last_format, pending_stream;
    UINT32* used_locks;
    size_t lock_count;
    int proof, inbound, awaiting, pending;
    pcCliprdrClientFormatListResponse ack;
    void (*changed)(uintptr_t, uint32_t);
    ash_file_snapshot mail;
    BYTE* bytes;
} ash_files;

void ash_files_bind(ash_session* s);
void ash_files_close(ash_session* s);
void ash_files_changed(ash_session* s, const CLIPRDR_FORMAT_LIST* list);
UINT32 ash_files_flags(ash_session* s);
void ash_files_announced(ash_session* s, BOOL initial, UINT result);
BOOL ash_files_descriptor(ash_session* s, const CLIPRDR_FORMAT_DATA_RESPONSE* response);
BOOL ash_files_requested(ash_session* s, UINT32 format);
#endif
