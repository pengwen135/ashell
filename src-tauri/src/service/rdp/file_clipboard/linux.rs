//! One isolated X11 connection per explicit offer. XFixes tracks even a
//! re-acquisition by the same window. We never own a selection on GDK.
use super::{
    unix::{self, Board, Clipboard},
    worker::{Job, Platform, Result, CHANGED, FAILED},
    Direction, Directions, Session,
};
use std::{
    cell::RefCell,
    path::PathBuf,
    sync::Weak,
    time::{Duration, Instant},
};

mod display;
mod formats;
mod wire;
pub(in crate::service::rdp) use display::wait_ready;
pub(super) use display::{directions, install};

#[cfg(test)]
#[path = "../tests/file_clipboard/linux.rs"]
mod tests;

#[derive(Clone)]
struct Lease {
    session: Weak<Session>,
    id: String,
    epoch: u32,
    revision: u32,
    direction: Direction,
}
impl Lease {
    fn live(&self) -> Result<()> {
        if !directions().supports(self.direction) {
            return Err(CHANGED);
        }
        let s = self.session.upgrade().ok_or(CHANGED)?;
        let state = s.lock();
        if !s.files_current(&state)
            || state.clips.epoch != self.epoch
            || !(match self.direction {
                Direction::ToRemote => s.sharing.file_to_remote,
                Direction::FromRemote => s.sharing.file_from_remote,
            })
            || state.clips.evidence.revision != self.revision
            || !state
                .clips
                .active
                .as_ref()
                .is_some_and(|a| a.direction == self.direction && a.current(&state, &self.id))
        {
            return Err(CHANGED);
        }
        Ok(())
    }
}

struct XBoard(RefCell<wire::Wire>);
impl Board for XBoard {
    fn check(&self) -> Result<()> {
        self.0.borrow_mut().check()
    }
    fn selection(&self) -> Result<Option<Vec<PathBuf>>> {
        self.0.borrow_mut().selection(false)
    }
    fn verify_selection(&self) -> Result<()> {
        self.0.borrow_mut().selection(true)?.ok_or(CHANGED)?;
        Ok(())
    }
    fn private_parent(&self) -> Result<PathBuf> {
        self.check()?;
        self.0.borrow().inbound()?;
        unix::private_parent()
    }
    fn allow_items(&self, items: &[super::worker::Item]) -> Result<()> {
        items
            .iter()
            .all(|i| formats::safe_file(&i.name))
            .then_some(())
            .ok_or(FAILED)
    }
    fn publish_copy(&mut self, files: &[PathBuf], guard: &dyn Fn() -> Result<()>) -> Result<()> {
        self.0.get_mut().publish(files, guard)
    }
    fn serve(&self, verify: &dyn Fn() -> Result<()>) -> Result<()> {
        self.0.borrow_mut().serve(verify)
    }
}

pub(super) fn open(job: &Job) -> Result<impl Platform> {
    let site = display::for_job(job)?;
    let lease = Lease {
        session: job.session.clone(),
        epoch: job.epoch,
        revision: job.revision,
        id: job.id.clone(),
        direction: job.direction,
    };
    lease.live()?;
    Ok(Clipboard::new(XBoard(RefCell::new(wire::Wire::open(
        site, lease,
    )?))))
}

// A server timestamp is modulo 2^32. Each lease lasts minutes, far less
// than half a wrap. Zero is CurrentTime and cannot pin a claim.
fn newer(a: u32, b: u32) -> bool {
    a != 0 && b != 0 && (a.wrapping_sub(b) as i32) > 0
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Snapshot,
    Claiming,
    Owned,
}

struct Version {
    owner: u32,
    window: u32,
    time: u32,
    phase: Phase,
}
impl Version {
    fn observed(&mut self, owner: u32, at: u32) -> Result<()> {
        // Every other XFixes notice invalidates this lease, including
        // repeated ownership with identical XID and millisecond timestamp.
        if self.phase != Phase::Claiming
            || owner != self.window
            || self.time == 0
            || at != self.time
        {
            return Err(CHANGED);
        }
        self.phase = Phase::Owned;
        self.owner = owner;
        Ok(())
    }
    fn matches(&self, actual: u32) -> Result<()> {
        if self.phase == Phase::Claiming || self.owner != actual {
            return Err(CHANGED);
        }
        Ok(())
    }
    fn claim(&mut self, guard: &dyn Fn() -> Result<()>) -> Result<u32> {
        if self.phase != Phase::Snapshot
            || self.time == 0
            || self.window == 0
            || self.window == self.owner
        {
            return Err(CHANGED);
        }
        guard()?;
        self.phase = Phase::Claiming;
        Ok(self.time)
    }
    fn request(&self, owner: u32, at: u32) -> bool {
        self.phase == Phase::Owned
            && owner == self.window
            && (at == 0 || at == self.time || newer(at, self.time))
    }
}

fn bounded(until: Instant) -> Result<()> {
    if Instant::now() >= until {
        Err("expired")
    } else {
        Ok(())
    }
}
