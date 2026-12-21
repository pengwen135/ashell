//! Private, per-process revocation fence for ordinary Unix downloads.
//! The helper sends invalidations before handing the final request fragment
//! to FreeRDP. Drain synchronously at use, never via the control-event FIFO.
use super::{conflict, storage, AppResult, Drive, HashMap, Task, LIMITS};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
};
use tokio::process::Command;

const RECORD: usize = 104;
const PINS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Object {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: u64,
    mns: u64,
    ctime: u64,
    cns: u64,
    leaf: [u8; 32],
}

impl Object {
    pub(super) fn proof_in(self, live: &HashMap<(u64, u64), Proof>) -> Option<Proof> {
        live.get(&(self.dev, self.ino))
            .copied()
            .filter(|p| p.object == self)
    }

    pub(super) fn read(name: &str, file: &File) -> Option<Self> {
        let m = file.metadata().ok()?;
        storage::stamp(&m).ok()?;
        Some(Self {
            #[cfg(target_os = "macos")]
            dev: m.dev() as u32 as u64,
            #[cfg(not(target_os = "macos"))]
            dev: m.dev() as u64,
            ino: m.ino(),
            size: m.len(),
            mtime: m.mtime() as u64,
            mns: m.mtime_nsec() as u64,
            ctime: m.ctime() as u64,
            cns: m.ctime_nsec() as u64,
            leaf: Sha256::digest(name.as_bytes()).into(),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Proof {
    seq: u64,
    object: Object,
}

#[derive(Default)]
pub(super) struct Gate {
    stream: Option<UnixStream>,
    negotiated: bool,
    seq: u64,
    live: HashMap<(u64, u64), Proof>,
}

impl Gate {
    pub(super) fn disable(&mut self) {
        self.stream = None;
        self.live.clear();
        self.negotiated = false;
    }

    fn accept(&mut self, data: &[u8; RECORD]) -> bool {
        let field = |i: usize| u64::from_le_bytes(data[i * 8..i * 8 + 8].try_into().unwrap());
        let seq = field(0);
        if self.seq.checked_add(1) != Some(seq) {
            return false;
        }
        self.seq = seq;
        let object = Object {
            dev: field(2),
            ino: field(3),
            size: field(4),
            mtime: field(5),
            mns: field(6),
            ctime: field(7),
            cns: field(8),
            leaf: data[72..].try_into().unwrap(),
        };
        let key = (object.dev, object.ino);
        match field(1) {
            0 if data[16..].iter().all(|b| *b == 0) => self.live.clear(),
            1 => return self.live.remove(&key).is_some_and(|p| p.object == object),
            2 if object.ino != 0
                && object.size <= 256 * 1024 * 1024
                && object.mns < 1_000_000_000
                && object.cns < 1_000_000_000
                && self.live.len() < PINS
                && !self.live.contains_key(&key) =>
            {
                self.live.insert(key, Proof { seq, object });
            }
            _ => return false,
        }
        true
    }

    // A partial record, EOF, gap or sustained flood must not leave even a
    // previously valid receipt usable. One bounded pass, no waiting/retry.
    fn drain(&mut self) {
        if !self.negotiated {
            return;
        }
        let mut data = [0; RECORD];
        for _ in 0..256 {
            let Some(stream) = self.stream.as_mut() else {
                break;
            };
            let read = stream.read(&mut data);
            match read {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Ok(RECORD) if self.accept(&data) => (),
                _ => break,
            }
        }
        self.disable();
    }

    pub(super) fn available(&mut self) -> bool {
        self.drain();
        self.negotiated || !self.live.is_empty()
    }

    pub(super) fn snapshot(&mut self) -> HashMap<(u64, u64), Proof> {
        self.drain();
        self.live.clone()
    }

    fn find(&mut self, name: &str, file: &File) -> Option<Proof> {
        let object = Object::read(name, file)?;
        self.drain();
        object.proof_in(&self.live)
    }
}

impl Drive {
    pub(in super::super) fn prepare_close(&self, command: &mut Command) -> io::Result<()> {
        let (mut parent, child) = UnixStream::pair()?;
        if parent.as_raw_fd() < 3 || child.as_raw_fd() < 3 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        parent.set_nonblocking(true)?;
        child.set_nonblocking(true)?;
        let cookie = super::secret();
        parent.write_all(cookie.as_bytes())?;
        let mut gate = self.close_gate.lock().unwrap();
        if gate.stream.is_some() || gate.seq != 0 {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        command.env(
            "ASHELL_RDP_DRIVE_CLOSE",
            format!("1:{}:{}", child.as_raw_fd(), cookie),
        );
        // SAFETY: change only the socket owned by this closure in this child's
        // fd table. No dup2 over a guard or the shared-frame channel.
        unsafe {
            command.pre_exec(move || {
                // On failure CLOEXEC stays set. The missing cookie/EOF
                // disables receipts without breaking the display session.
                let _ = libc::fcntl(child.as_raw_fd(), libc::F_SETFD, 0);
                Ok(())
            });
        }
        gate.stream = Some(parent);
        Ok(())
    }

    pub(in super::super) fn negotiate_close(&self, version: Option<u64>) {
        let mut gate = self.close_gate.lock().unwrap();
        if version != Some(1) || gate.negotiated || gate.stream.is_none() {
            gate.disable();
        } else {
            gate.negotiated = true;
        }
    }

    pub(super) fn close_proof(&self, name: &str, file: &File) -> Option<Proof> {
        self.close_gate.lock().unwrap().find(name, file)
    }

    pub(super) fn check_proof(&self, name: &str, proof: Option<Proof>) -> AppResult<()> {
        let expected = proof.ok_or_else(conflict)?;
        self.storage.check_roots()?;
        let (file, stamp) = self.storage.open(name)?;
        if stamp.size > LIMITS.file || self.close_proof(name, &file) != Some(expected) {
            return Err(conflict());
        }
        Ok(())
    }

    pub(super) fn check_task(&self, task: &Task) -> AppResult<()> {
        if task.proof.is_some() {
            self.check_proof(&task.path, task.proof)?;
        }
        Ok(())
    }

    // Existing save/stream fixtures simulate eligibility. There is no
    // production name-only path, even in the helper event dispatcher.
    #[cfg(test)]
    pub(in super::super) fn mark_ready(&self, name: &str) {
        let (file, _) = self.storage.open(name).unwrap();
        let object = Object::read(name, &file).unwrap();
        let mut gate = self.close_gate.lock().unwrap();
        assert!(gate.stream.is_none() && !gate.negotiated);
        gate.seq += 1;
        let seq = gate.seq;
        gate.live
            .insert((object.dev, object.ino), Proof { seq, object });
    }
}

#[cfg(test)]
#[path = "../tests/drive_ready.rs"]
mod tests;
