//! One slot per native binding. Windows duplicates a page-file section.
//! Unix passes a bounded shared object on a private socket. Only the
//! validated private copy goes to the native frame queue.
//! The peer never selects a mapping, a process or a local address.
use super::{
    frame::{Frame, Part},
    host, Session,
};
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io, sync::Arc, time::Instant};
#[cfg(windows)]
mod texture;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
use std::{
    os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
#[cfg(windows)]
pub(super) use texture::Job;
#[cfg(unix)]
pub(super) use unix::prepare_child;
#[cfg(unix)]
pub(super) use unix::UnixFrames;
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{DuplicateHandle, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::Debug::ReadProcessMemory,
        Memory::{
            CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
            MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
        },
        Threading::{GetCurrentProcess, PROCESS_DUP_HANDLE},
    },
};

#[derive(Default)]
pub(super) struct Link {
    #[cfg(windows)]
    child: Option<OwnedHandle>,
    #[cfg(windows)]
    pub(super) texture: texture::Transport,
    #[cfg(unix)]
    child: Option<std::os::unix::net::UnixDatagram>,
    #[cfg(unix)]
    last_binding: u64,
    pub(super) negotiated: bool,
    pipeline: bool,
    active: Option<Arc<Slot>>,
    // A descriptor may already be queued while its pipe command is pending.
    // Never queue another object until the helper consumes the first one.
    in_transit: Option<u64>,
    // A single ordered pipe carries all frames (including retired bindings).
    // Go starts at 1 and advances once per publication, never on a refresh.
    publications: u32,
}

impl Link {
    pub(super) fn negotiate(&mut self, ready: &Value) {
        self.pipeline = ready["sharedPipeline"].as_u64() == Some(1);
        #[cfg(windows)]
        {
            self.negotiated = ready["sharedFrames"] == 1;
            self.texture.enabled =
                self.negotiated && self.pipeline && ready["textureV1"] == "ashell-dx-shared-v1";
        }
        #[cfg(unix)]
        {
            self.negotiated = self.child.is_some() && ready["unixSharedFrames"].as_u64() == Some(1);
            if !self.negotiated {
                self.child = None;
            }
        }
    }

    #[cfg(unix)]
    pub(super) fn set_channel(&mut self, channel: std::os::unix::net::UnixDatagram) {
        self.child = Some(channel);
    }

    #[cfg(windows)]
    pub(super) fn set_child(&mut self, child: BorrowedHandle<'_>) {
        let mut limited = null_mut();
        // SAFETY: duplicate a borrowed process handle locally. This is the
        // process returned by spawn, never a PID looked up after the fact.
        unsafe {
            let this = GetCurrentProcess();
            if DuplicateHandle(
                this,
                child.as_raw_handle(),
                this,
                &mut limited,
                PROCESS_DUP_HANDLE,
                0,
                0,
            ) != 0
            {
                self.child = Some(OwnedHandle::from_raw_handle(limited));
            }
        }
    }
    pub(super) fn supported(&self) -> bool {
        cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
            && self.negotiated
            && self.child.is_some()
    }
    pub(super) fn observe_frame(&mut self) -> Option<u32> {
        self.publications = self.publications.checked_add(1)?;
        Some(self.publications)
    }

    pub(super) fn active(&self) -> bool {
        self.active.is_some()
    }
    pub(super) fn retire(&mut self) {
        self.active = None;
        #[cfg(windows)]
        self.texture.retire();
    }

    pub(super) fn start(
        &mut self,
        id: u64,
        size: (u32, u32),
        epoch: u32,
    ) -> io::Result<(&'static str, Value)> {
        if !self.supported() || id == 0 || epoch == 0 {
            return Err(bad());
        }
        if self
            .active
            .as_ref()
            .is_some_and(|m| m.id == id && m.size == size)
        {
            #[cfg(windows)]
            self.texture.retire();
            return Ok(("sharedRefresh", json!({"id":id,"epoch":epoch})));
        }
        if self.in_transit.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        #[cfg(windows)]
        let (slot, handle) = Slot::create(self.child.as_ref().ok_or_else(bad)?, id, size)?;
        #[cfg(unix)]
        let slot = {
            if id <= self.last_binding || self.active.is_some() {
                return Err(bad());
            }
            let slot = unix::create(self.child.as_ref().ok_or_else(bad)?, id, size, epoch)?;
            self.last_binding = id;
            slot
        };
        self.active = Some(Arc::new(slot));
        self.in_transit = Some(id);
        #[cfg(windows)]
        if let Some(bind) = self.texture.bind(
            self.child.as_ref().ok_or_else(bad)?,
            id,
            epoch,
            size,
            handle,
        ) {
            return Ok(("textureBind", bind));
        }
        #[cfg(windows)]
        return Ok((
            "sharedBind",
            json!({"id":id,"epoch":epoch,"handle":handle,"width":size.0,"height":size.1}),
        ));
        #[cfg(unix)]
        Ok((
            "sharedBind",
            json!({"id":id,"epoch":epoch,"width":size.0,"height":size.1}),
        ))
    }
}

struct Slot {
    id: u64,
    size: (u32, u32),
    capacity: usize,
    #[cfg(windows)]
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    #[cfg(unix)]
    region: unix::Region,
    #[cfg(unix)]
    first_epoch: u32,
}

// SAFETY: view is a read-only section mapped for the lifetime of this object.
// We never form Rust references to mapped storage. The only access is an OS
// copy to owned memory, and the last Arc unmaps after all copies finish.
#[cfg(windows)]
unsafe impl Send for Slot {}
#[cfg(windows)]
unsafe impl Sync for Slot {}
#[cfg(windows)]
impl Drop for Slot {
    fn drop(&mut self) {
        // SAFETY: successful MapViewOfFile, exactly one owner.
        unsafe {
            UnmapViewOfFile(self.view);
        }
    }
}

fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Notice {
    id: u64,
    slot: u32,
    epoch: u32,
    seq: u32,
    base: u32,
    full: bool,
    bytes: u32,
    crc32: u32,
    copy_micros: u64,
    merged: Option<u64>,
    queue_micros: Option<u64>,
    parts: Vec<[u32; 6]>,
}

impl Notice {
    fn validate(&self, id: u64, (width, height): (u32, u32)) -> io::Result<()> {
        if self.id != id
            || self.slot != 0
            || self.epoch == 0
            || self.seq == 0
            || self
                .queue_micros
                .is_some_and(|us| self.merged.is_none() || us > (1 << 53) - 1)
            || self.merged.is_some_and(|n| n > (1 << 53) - 1)
            || self.bytes == 0
            || self.bytes > width * height * 4
            || self.parts.is_empty()
            || self.parts.len() > 4096
        {
            return Err(bad());
        }
        if self.full {
            if self.base != 0
                || self.parts.as_slice() != [[0, 0, width, height, 0, width * 4]]
                || self.bytes != width * height * 4
            {
                return Err(bad());
            }
            return Ok(());
        }
        if self.base == 0 || self.base.checked_add(1) != Some(self.seq) {
            return Err(bad());
        }
        // Go emits a strictly increasing subset of the clipped 128px grid.
        // Require tight packing, no overlaps, holes in the payload or aliases.
        let mut last = None;
        let mut used = 0u32;
        for &[x, y, w, h, offset, stride] in &self.parts {
            if x >= width
                || y >= height
                || x % 128 != 0
                || y % 128 != 0
                || w == 0
                || w > width - x
                || (w % 128 != 0 && w != width - x)
                || (self.merged.is_none() && w != 128.min(width - x))
                || h != 128.min(height - y)
                || stride != w * 4
                || offset != used
                || last.is_some_and(|end| end > (y, x))
            {
                return Err(bad());
            }
            last = Some((y, x + w));
            used = used.checked_add(stride * h).ok_or_else(bad)?;
        }
        if used != self.bytes {
            return Err(bad());
        }
        Ok(())
    }
}

impl Slot {
    #[cfg(windows)]
    fn create(child: &OwnedHandle, id: u64, size: (u32, u32)) -> io::Result<(Self, usize)> {
        host::validate_size(size.0.into(), size.1.into()).map_err(|_| bad())?;
        let bytes = size.0 * size.1 * 4;
        // SAFETY: bounded page-file section, no name, no handle inheritance.
        // Transfer only SECTION_MAP_WRITE. The returned number is solely a
        // child-table handle; closing that number in this process is invalid.
        unsafe {
            let raw = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                0,
                bytes,
                null(),
            );
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let section = OwnedHandle::from_raw_handle(raw);
            let view = MapViewOfFile(section.as_raw_handle(), FILE_MAP_READ, 0, 0, bytes as usize);
            if view.Value.is_null() {
                return Err(io::Error::last_os_error());
            }
            let slot = Self {
                id,
                size,
                capacity: bytes as usize,
                view,
            };
            let mut remote = null_mut();
            if DuplicateHandle(
                GetCurrentProcess(),
                section.as_raw_handle(),
                child.as_raw_handle(),
                &mut remote,
                FILE_MAP_WRITE,
                0,
                0,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok((slot, remote as usize))
        }
    }

    fn copy(&self, n: Notice) -> io::Result<Frame> {
        n.validate(self.id, self.size)?;
        let len = n.bytes as usize;
        if len > self.capacity {
            return Err(bad());
        }
        let start = Instant::now();
        #[cfg(unix)]
        let data = self.region.snapshot(len)?;
        #[cfg(windows)]
        let data = {
            let mut data = Vec::<u8>::with_capacity(len);
            let mut copied = 0;
            // SAFETY: read only this process's own read-only view, never remote
            // memory. The OS copies exactly len bytes into unaliased capacity.
            // A faulty peer can at worst corrupt bytes; it cannot invalidate Rust
            // borrows or change data after validation.
            unsafe {
                if ReadProcessMemory(
                    GetCurrentProcess(),
                    self.view.Value,
                    data.as_mut_ptr().cast(),
                    len,
                    &mut copied,
                ) == 0
                    || copied != len
                {
                    return Err(bad());
                }
                data.set_len(len);
            }
            data
        };
        let elapsed = start.elapsed();
        #[cfg(test)]
        eprintln!(
            "shared seq={} bytes={} producer_us={} snapshot_us={}",
            n.seq,
            len,
            n.copy_micros,
            elapsed.as_micros()
        );
        #[cfg(windows)]
        let digest = crc32fast::hash(&data);
        #[cfg(unix)]
        let digest = unix::crc32(&data);
        if digest != n.crc32 {
            return Err(bad());
        }
        log::trace!(
            "RDP shared RGBA bytes={} GDI={}us snapshot={:?} checked={:?}",
            len,
            n.copy_micros,
            elapsed,
            start.elapsed()
        );
        let pixels = Bytes::from(data);
        let parts = n
            .parts
            .into_iter()
            .map(|[x, y, width, height, offset, stride]| Part {
                x,
                y,
                width,
                height,
                codec: 0,
                data: pixels.slice(offset as usize..(offset + stride * height) as usize),
            })
            .collect();
        // No wire representation: this batch can only enter the native queue.
        Ok(Frame {
            epoch: n.epoch,
            seq: n.seq,
            base: n.base,
            full: n.full,
            parts,
            bytes: Bytes::new(),
        })
    }
}

impl Session {
    pub(super) async fn receive_shared(&self, kind: &str, payload: Value) -> io::Result<()> {
        let (mapping, expected) = {
            let mut state = self.lock();
            #[cfg(unix)]
            if !state.shared.supported() {
                return Ok(());
            }
            if matches!(kind, "sharedBound" | "sharedFailed") {
                #[cfg(unix)]
                if payload.as_object().is_none_or(|o| o.len() != 1)
                    || payload["id"]
                        .as_u64()
                        .is_none_or(|v| v == 0 || v > state.shared.last_binding)
                    || (kind == "sharedBound" && payload["id"].as_u64() != state.shared.in_transit)
                {
                    // The command/rights pairing can no longer be trusted.
                    state.shared = Link::default();
                    self.fallback(&mut state, "shared_metadata");
                    return Ok(());
                }
                if state
                    .shared
                    .in_transit
                    .is_some_and(|id| payload["id"] == id)
                {
                    state.shared.in_transit = None;
                }
                if kind == "sharedBound" {
                    return Ok(());
                }
            }
            // Count even discarded notices. Never let a corrupt full-frame
            // sequence advance the flow watermark past future canvas frames.
            let published = if kind == "sharedFrame" {
                state.shared.observe_frame()
            } else {
                None
            };
            let Some(m) = state.shared.active.clone() else {
                return Ok(());
            };
            if payload["id"].as_u64().is_some_and(|id| id != m.id) {
                // An old publication can precede the new ordered bind receipt,
                // but never follow it. A wrong ID must not strand an active slot.
                #[cfg(unix)]
                if kind == "sharedFrame"
                    && (state.shared.in_transit.is_none()
                        || payload["id"]
                            .as_u64()
                            .is_some_and(|id| id == 0 || id > m.id))
                {
                    self.fallback(&mut state, "shared_metadata");
                }
                return Ok(());
            }
            if kind == "sharedFailed" {
                self.fallback(&mut state, "shared_mapping");
                return Ok(());
            }
            if published.is_none()
                || payload["seq"].as_u64() != published.map(u64::from)
                || state.shared.in_transit.is_some()
            {
                self.fallback(&mut state, "shared_sequence");
                return Ok(());
            }
            #[cfg(windows)]
            if payload["epoch"].as_u64() == state.flow.epoch().map(u64::from) {
                if state.shared.texture.slot.is_some() {
                    state.shared.texture.retire();
                }
            }
            (m, state.flow.epoch())
        };
        let Ok(notice) = serde_json::from_value::<Notice>(payload) else {
            let mut state = self.lock();
            if state.bound(mapping.id) {
                self.fallback(&mut state, "shared_metadata");
            }
            return Ok(());
        };
        let (epoch, seq, merged) = (notice.epoch, notice.seq, notice.merged);
        let wait = notice.queue_micros.unwrap_or_default();
        // A delayed notification still owns its slot. Windows can skip an
        // obsolete copy. Unix verifies the snapshot even across refresh.
        let release = || {
            self.command(
                "sharedRelease",
                json!({"id":mapping.id,"slot":0,"epoch":epoch,"seq":seq}),
            )
            .map_err(|_| bad())
        };
        #[cfg(windows)]
        if expected.is_some_and(|e| epoch < e) && notice.validate(mapping.id, mapping.size).is_ok()
        {
            return release();
        }
        #[cfg(unix)]
        if epoch < mapping.first_epoch || expected.is_none_or(|e| epoch > e) {
            let mut state = self.lock();
            if state.bound(mapping.id) {
                self.fallback(&mut state, "shared_epoch");
            }
            return Ok(());
        }
        let reader = mapping.clone();
        let result = tokio::task::spawn_blocking(move || reader.copy(notice)).await;
        let mut state = self.lock();
        if !state.bound(mapping.id)
            || !state
                .shared
                .active
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &mapping))
        {
            // A retired section is never rebound. Its writer is unmapped by
            // the mode change, resize, sharedStop or helper exit.
            return Ok(());
        }
        let Ok(Ok(frame)) = result else {
            self.fallback(&mut state, "shared_invalid");
            return Ok(());
        };
        // Refresh and resize are the only sources of new epochs. A future
        // epoch must never poison the flow watermark or disable canvas fallback.
        if state.flow.epoch().is_none_or(|expected| epoch > expected) {
            self.fallback(&mut state, "shared_epoch");
            return Ok(());
        }
        if state.shared.pipeline != merged.is_some() {
            self.fallback(&mut state, "shared_metadata");
            return Ok(());
        }
        if state.flow.epoch() == Some(epoch) {
            if state.shared.pipeline && state.flow.pending(frame.base) {
                // Slot::copy has returned owned Bytes. Release only the slot,
                // never the predecessor's presentation receipt.
                if !state.flow.stage(frame, merged) {
                    self.fallback(&mut state, "shared_base");
                    return Ok(());
                }
                state.flow.helper_wait(seq, wait);
                return release();
            }
            let valid_base = if frame.full {
                state.flow.waiting_for_full()
            } else {
                state.flow.caught_up(frame.base)
            };
            if !valid_base {
                self.fallback(&mut state, "shared_base");
                return Ok(());
            }
        }
        // Even a stale descriptor must free its slot after a concurrent
        // refresh. This is NOT a presentation ACK and cannot enable input.
        release()?;
        if state.flow.offer(&frame) {
            state.flow.set_merged(merged);
            state.flow.helper_wait(seq, wait);
            use super::frame::FrameConsumer;
            if state
                .native
                .as_ref()
                .is_none_or(|b| b.submit(frame).is_err())
            {
                self.fallback(&mut state, "native_busy");
            }
        } else if state.flow.needs_refresh() {
            self.refresh(&mut state).map_err(|_| bad())?;
        } else if cfg!(unix) && state.flow.epoch() == Some(epoch) {
            self.fallback(&mut state, "shared_sequence");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_malformed_shared_ranges_and_noncanonical_coverage() {
        let size = (257, 201);
        let n = Notice {
            id: 5,
            slot: 0,
            epoch: 3,
            seq: 2,
            base: 1,
            full: false,
            bytes: 128 * 128 * 4 + 73 * 4,
            copy_micros: 0,
            merged: None,
            queue_micros: None,
            crc32: 0,
            parts: vec![[0, 0, 128, 128, 0, 512], [256, 128, 1, 73, 65536, 4]],
        };
        assert!(n.validate(5, size).is_ok());
        assert!(n.validate(4, size).is_err());
        let mut run = Notice {
            bytes: 257 * 128 * 4,
            parts: vec![[0, 0, 257, 128, 0, 1028]],
            ..n.clone()
        };
        assert!(run.validate(5, size).is_err());
        run.merged = Some(0);
        assert!(run.validate(5, size).is_ok());
        run.parts.push([128, 0, 128, 128, run.bytes, 512]);
        run.bytes += 128 * 128 * 4;
        assert!(run.validate(5, size).is_err());
        for bad in [
            Notice {
                slot: 1,
                ..n.clone()
            },
            Notice {
                epoch: 0,
                ..n.clone()
            },
            Notice {
                seq: 0,
                ..n.clone()
            },
            Notice {
                base: 0,
                ..n.clone()
            },
            Notice {
                base: u32::MAX,
                ..n.clone()
            },
            Notice {
                bytes: n.bytes + 1,
                ..n.clone()
            },
            Notice {
                bytes: u32::MAX,
                ..n.clone()
            },
            Notice {
                parts: vec![],
                ..n.clone()
            },
            Notice {
                full: true,
                base: 0,
                ..n.clone()
            },
            Notice {
                parts: vec![[0; 6]; 4097],
                ..n.clone()
            },
        ] {
            assert!(bad.validate(5, size).is_err());
        }
        for column in 0..6 {
            let mut bad = n.clone();
            bad.parts[1][column] = u32::MAX;
            assert!(bad.validate(5, size).is_err());
        }
        let duplicate = Notice {
            parts: vec![[256, 128, 1, 73, 0, 4], [256, 128, 1, 73, 292, 4]],
            bytes: 584,
            ..n
        };
        assert!(duplicate.validate(5, size).is_err());
        let mut full = Notice {
            full: true,
            base: 0,
            parts: vec![[0, 0, 257, 201, 0, 1028]],
            bytes: 257 * 201 * 4,
            ..duplicate
        };
        assert!(full.validate(5, size).is_ok());
        full.parts[0][2] -= 1;
        assert!(full.validate(5, size).is_err());
    }
}
