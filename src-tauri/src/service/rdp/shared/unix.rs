//! Per-child capability channel. Only this endpoint crosses exec, never a
//! numeric slot supplied by IPC. A successful bind owns a fresh object.
use super::{bad, host, Slot};
use std::{
    fs::File,
    io, mem,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::net::UnixDatagram,
    },
    sync::{Arc, Weak},
};
use tokio::process::Command;

use super::super::native::Binding;
use super::super::{Frame, Session, State};
use tokio::sync::mpsc;

fn owner(state: &State, key: &str, generation: u64) -> bool {
    state.started
        && !state.closed
        && !state.revoked
        && state.detached.is_none()
        && state.certificate.is_none()
        && state.size.is_some()
        && state.authority.generation == generation
        && state
            .view
            .as_ref()
            .is_some_and(|v| v.key == key && !v.tx.is_closed())
}

// Owned by the platform worker, outside the session lock. A dropped worker
// must also cancel a pending presentation when the desktop is idle.
pub(in super::super) struct UnixFrames {
    session: Weak<Session>,
    key: String,
    generation: u64,
    id: u64,
    rx: mpsc::Receiver<Frame>,
    pending: Option<(u32, u32, bool, bytes::Bytes)>,
}

impl UnixFrames {
    pub(in super::super) fn discard_queued(&mut self) {
        self.pending = None;
        super::super::native::discard_queued(&mut self.rx);
    }
    pub(in super::super) async fn next(&mut self) -> Option<Frame> {
        while let Some(frame) = self.rx.recv().await {
            let session = self.session.upgrade()?;
            let state = session.lock();
            if !owner(&state, &self.key, self.generation) || !state.bound(self.id) {
                return None;
            }
            if state.flow.epoch() == Some(frame.epoch) && state.flow.pending(frame.seq) {
                // A different session can have the same epoch and sequence.
                // Keep the owned allocation alive as a local receipt.
                self.pending = Some((
                    frame.epoch,
                    frame.seq,
                    frame.full,
                    frame.parts.first()?.data.clone(),
                ));
                return Some(frame);
            }
        }
        None
    }

    #[cfg(test)]
    pub(in super::super) fn complete(&mut self, frame: &Frame) -> bool {
        self.complete_on(frame, None)
    }

    pub(in super::super) fn complete_on(
        &mut self,
        frame: &Frame,
        backend: Option<&'static str>,
    ) -> bool {
        let Some((epoch, seq, full, bytes)) = self.pending.as_ref() else {
            return false;
        };
        if (*epoch, *seq, *full) != (frame.epoch, frame.seq, frame.full)
            || frame
                .parts
                .first()
                .is_none_or(|part| part.data.as_ptr() != bytes.as_ptr())
        {
            return false;
        }
        self.pending = None;
        self.session.upgrade().is_some_and(|session| {
            session.unix_present(&self.key, self.generation, self.id, frame.header(), backend)
        })
    }
}

impl Drop for UnixFrames {
    fn drop(&mut self) {
        if let Some(session) = self.session.upgrade() {
            session.unbind_unix_frames(&self.key, self.generation, self.id);
        }
    }
}

// Production hosts authorize the native window and bind in one critical
// section. The test transport never claims a platform window.
impl Session {
    #[cfg(test)]
    pub(in super::super) fn bind_unix_frames(
        self: &Arc<Self>,
        key: &str,
        generation: u64,
    ) -> io::Result<UnixFrames> {
        let mut state = self.lock();
        let serial = state.shared.last_binding.checked_add(1).ok_or_else(bad)?;
        self.bind_unix_locked(
            &mut state,
            key,
            generation,
            super::super::native::WindowKey { owner: 0, serial },
        )
    }

    pub(in super::super) fn bind_unix_locked(
        self: &Arc<Self>,
        state: &mut State,
        key: &str,
        generation: u64,
        window: super::super::native::WindowKey,
    ) -> io::Result<UnixFrames> {
        if !owner(state, key, generation)
            || state.moving()
            || state.native.is_some()
            || !state.shared.supported()
            || state.shared.in_transit.is_some()
        {
            return Err(bad());
        }
        let id = state.shared.last_binding.checked_add(1).ok_or_else(bad)?;
        let (frames, rx) = mpsc::channel(1);
        state.native = Some(Binding { window, id, frames });
        if self.refresh(state).is_err() || !state.bound(id) || !state.shared.active() {
            state.drop_native();
            return Err(bad());
        }
        Ok(UnixFrames {
            session: Arc::downgrade(self),
            key: key.to_owned(),
            generation,
            id,
            rx,
            pending: None,
        })
    }

    #[cfg(test)]
    pub(in super::super) fn unix_frame_complete(
        &self,
        key: &str,
        generation: u64,
        id: u64,
        epoch: u32,
        seq: u32,
    ) -> bool {
        self.unix_present(
            key,
            generation,
            id,
            super::super::flow::Header {
                epoch,
                seq,
                full: true,
                base: 0,
            },
            None,
        )
    }

    fn unix_present(
        &self,
        key: &str,
        generation: u64,
        id: u64,
        header: super::super::flow::Header,
        backend: Option<&'static str>,
    ) -> bool {
        let state = self.lock();
        if !owner(&state, key, generation)
            || !state.bound(id)
            || !state.shared.active()
            || state.moving()
            || *self.stop.borrow()
        {
            return false;
        }
        self.finish_present(state, id, header.epoch, header.seq, header.full, backend)
    }

    fn unbind_unix_frames(&self, key: &str, generation: u64, id: u64) {
        let mut state = self.lock();
        if state.bound(id)
            && state.authority.generation == generation
            && state.view.as_ref().is_some_and(|v| v.key == key)
        {
            self.fallback(&mut state, "unix_detach");
        }
    }
}

pub(in super::super) fn prepare_child(command: &mut Command) -> io::Result<UnixDatagram> {
    let (parent, child) = UnixDatagram::pair()?;
    if parent.as_raw_fd() < 3 || child.as_raw_fd() < 3 {
        return Err(bad());
    }
    parent.set_nonblocking(true)?;
    child.set_nonblocking(true)?;
    let cookie = super::super::secret();
    if parent.send(cookie.as_bytes())? != cookie.len() {
        return Err(bad());
    }
    command.env(
        "ASHELL_RDP_SHARED_SOCKET",
        format!("1:{}:{}", child.as_raw_fd(), cookie),
    );
    // SAFETY: no dup2 over a guard or stdio. Only this child's descriptor
    // table changes. Both parent descriptors keep CLOEXEC throughout.
    unsafe {
        command.pre_exec(move || {
            // Failure leaves CLOEXEC set. The helper then cannot authenticate
            // the socket and will send a normal canvas-only ready event.
            libc::fcntl(child.as_raw_fd(), libc::F_SETFD, 0);
            Ok(())
        });
    }
    Ok(parent)
}

pub(super) fn create(
    channel: &UnixDatagram,
    id: u64,
    size: (u32, u32),
    epoch: u32,
) -> io::Result<Slot> {
    host::validate_size(size.0.into(), size.1.into()).map_err(|_| bad())?;
    let capacity = (size.0 * size.1 * 4) as usize;
    let (file, region) = allocate(capacity)?;
    let mut tag = [0u8; 20];
    tag[..8].copy_from_slice(&id.to_le_bytes());
    tag[8..12].copy_from_slice(&epoch.to_le_bytes());
    tag[12..16].copy_from_slice(&size.0.to_le_bytes());
    tag[16..].copy_from_slice(&size.1.to_le_bytes());
    send(channel, &file, &mut tag)?;
    Ok(Slot {
        id,
        size,
        capacity,
        region,
        first_epoch: epoch,
    })
}

fn send(channel: &UnixDatagram, file: &File, tag: &mut [u8]) -> io::Result<()> {
    let mut iov = libc::iovec {
        iov_base: tag.as_mut_ptr().cast(),
        iov_len: tag.len(),
    };
    let mut control = [0usize; 8];
    // SAFETY: zeroed sockaddr-less message, aligned CMSG buffer, one live
    // descriptor. sendmsg duplicates it before returning, or sends nothing.
    unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        let width = mem::size_of::<libc::c_int>() as u32;
        let space = libc::CMSG_SPACE(width) as usize;
        if space > mem::size_of_val(&control) {
            return Err(bad());
        }
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let header = libc::CMSG_FIRSTHDR(&msg);
        if header.is_null() {
            return Err(bad());
        }
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(width) as _;
        libc::CMSG_DATA(header)
            .cast::<libc::c_int>()
            .write_unaligned(file.as_raw_fd());
        let n = libc::sendmsg(channel.as_raw_fd(), &msg, libc::MSG_DONTWAIT);
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n as usize != tag.len() {
            return Err(bad());
        }
    }
    Ok(())
}

// Linux: tmpfs-backed, size sealed before transfer. No mmap loads or stores
// on either side. Short reads, truncation and ENOSPC are ordinary errors.
#[cfg(target_os = "linux")]
pub(super) struct Region(File);

#[cfg(target_os = "linux")]
fn allocate(len: usize) -> io::Result<(File, Region)> {
    // SAFETY: static C string. Take ownership only on successful creation.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_memfd_create,
            c"ashell-frame".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        ) as libc::c_int
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(len as u64)?;
    let seals = libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: fd is still owned by file.
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((file.try_clone()?, Region(file)))
}

#[cfg(target_os = "linux")]
impl Region {
    pub(super) fn snapshot(&self, len: usize) -> io::Result<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        if len as u64 > self.0.metadata()?.len() {
            return Err(bad());
        }
        let mut data = private_buffer(len)?;
        self.0.read_exact_at(&mut data, 0)?;
        Ok(data)
    }
}

// Darwin POSIX shm is not a seekable file. Keep a read-only mapping and
// copy through Mach into owned memory. Never dereference shared addresses.
#[cfg(target_os = "macos")]
pub(super) struct Region {
    address: usize,
    len: usize,
}

#[cfg(target_os = "macos")]
fn allocate(len: usize) -> io::Result<(File, Region)> {
    use std::ffi::CString;
    let name = CString::new(format!("/ash{}", &super::super::secret()[..24])).unwrap();
    // SAFETY: O_EXCL, 0600, Darwin shm_open sets FD_CLOEXEC. Unlink before
    // sizing, mapping or sharing. Never put this transient name on the pipe.
    unsafe {
        let fd = libc::shm_open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            0o600,
        );
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = File::from_raw_fd(fd);
        if libc::shm_unlink(name.as_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        file.set_len(len as u64)?;
        let view = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            0,
        );
        if view == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok((
            file,
            Region {
                address: view as usize,
                len,
            },
        ))
    }
}

#[cfg(target_os = "macos")]
impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: last Arc owns exactly the mapping returned above.
        unsafe {
            libc::munmap(self.address as *mut _, self.len);
        }
    }
}

#[cfg(target_os = "macos")]
impl Region {
    pub(super) fn snapshot(&self, len: usize) -> io::Result<Vec<u8>> {
        unsafe extern "C" {
            static mach_task_self_: u32;
            fn mach_vm_read_overwrite(
                task: u32,
                address: u64,
                len: u64,
                data: u64,
                copied: *mut u64,
            ) -> i32;
        }
        if len > self.len {
            return Err(bad());
        }
        let mut data = private_buffer(len)?;
        let mut copied = 0;
        // SAFETY: current task only. Both ranges remain live for the syscall.
        let rc = unsafe {
            mach_vm_read_overwrite(
                mach_task_self_,
                self.address as u64,
                len as u64,
                data.as_mut_ptr() as u64,
                &mut copied,
            )
        };
        if rc != 0 || copied != len as u64 {
            return Err(bad());
        }
        Ok(data)
    }
}

fn private_buffer(len: usize) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    data.try_reserve_exact(len)
        .map_err(|_| io::ErrorKind::OutOfMemory)?;
    data.resize(len, 0);
    Ok(data)
}

// crc32fast is a Windows-only dependency. Same IEEE polynomial as Go.
pub(super) fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut v = i as u32;
            let mut bit = 0;
            while bit < 8 {
                v = (v >> 1) ^ if v & 1 != 0 { 0xedb88320 } else { 0 };
                bit += 1;
            }
            table[i] = v;
            i += 1;
        }
        table
    };
    !data.iter().fold(!0u32, |crc, &b| {
        TABLE[((crc as u8) ^ b) as usize] ^ (crc >> 8)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_shared_exact_size_and_owned_snapshot() {
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        let len = 257 * 201 * 4;
        let (file, region) = allocate(len).unwrap();
        assert!(region.snapshot(len + 1).is_err());
        assert!(file.set_len(0).is_err());
        assert!(file.set_len((len * 2) as u64).is_err());
        let old = region.snapshot(len).unwrap();
        assert!(old.iter().all(|&x| x == 0));
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::FileExt;
            file.write_all_at(b"abcd", 0).unwrap();
            assert_eq!(&region.snapshot(4).unwrap()[..], b"abcd");
            assert_eq!(&old[..4], &[0; 4]);
        }
        drop(file);
        assert_eq!(region.snapshot(len).unwrap().len(), len);
    }

    #[tokio::test]
    async fn unix_shared_channel_cloexec_and_nonblocking() {
        let mut command = Command::new("unused");
        let channel = prepare_child(&mut command).unwrap();
        // SAFETY: query flags on the live parent descriptor only.
        let flags = unsafe { libc::fcntl(channel.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
        assert_eq!(
            channel.recv(&mut [0; 1]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(command);
        assert!(create(&channel, 1, (200, 200), 2).is_err());
    }
}
