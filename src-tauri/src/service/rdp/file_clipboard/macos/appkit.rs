use super::super::{
    desktop::Phase,
    unix::{self, Board, Clipboard},
    worker::{Item, Job},
    Direction, Directions, Session,
};
use super::{current, finder_info, paths, Result, CHANGED, FAILED, URI_LIMIT};
use crate::service::rdp::save::Window;
use objc2::{
    msg_send,
    rc::{autoreleasepool, Retained},
    runtime::{AnyObject, Bool},
    ClassType,
};
use objc2_app_kit::NSPasteboard;
use objc2_foundation::{MainThreadMarker, NSData, NSString};
use std::{
    fs::File,
    os::fd::AsRawFd,
    path::PathBuf,
    sync::{mpsc, OnceLock, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{watch, Semaphore};

#[path = "sheet.rs"]
mod sheet;

static READY: OnceLock<watch::Sender<Option<Directions>>> = OnceLock::new();
const MARKER: &str = "org.ashell.rdp.files.v1";
const URL: &str = "public.file-url";

pub(in super::super) fn install() {
    // No pasteboard access or file creation during registration.
    if MainThreadMarker::new().is_none() || READY.set(watch::channel(None).0).is_err() {
        return;
    }
    let Some(status) = READY.get() else { return };
    let sheet = sheet::available();
    if !sheet
        || std::thread::Builder::new()
            .name("rdp-finder-availability".into())
            .spawn(move || {
                status.send_replace(Some(super::gate(unix::private_parent().is_ok(), sheet)));
            })
            .is_err()
    {
        status.send_replace(Some(super::gate(false, sheet)));
    }
}

pub(in crate::service::rdp) async fn wait_ready() {
    if let Some(status) = READY.get() {
        let mut rx = status.subscribe();
        let _ =
            tokio::time::timeout(Duration::from_millis(650), rx.wait_for(|v| v.is_some())).await;
    }
}

pub(in super::super) fn directions() -> Directions {
    READY
        .get()
        .and_then(|s| *s.borrow())
        .unwrap_or_else(|| super::gate(false, false))
}

// A hung provider or a stopped event loop cannot build up unbounded callbacks.
// The worker waits only for its own reply; no AppKit object leaves the pool.
static UI: Semaphore = Semaphore::const_new(16);
const LIMIT: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct Lease {
    session: Weak<Session>,
    id: String,
    epoch: u32,
    revision: u32,
    direction: Direction,
    window: Window,
}

impl Lease {
    fn validate(&self, copy: bool) -> Result<Instant> {
        let session = self.session.upgrade().ok_or(CHANGED)?;
        let state = session.lock();
        let a = state.clips.active.as_ref().ok_or(CHANGED)?;
        if !session.files_current(&state)
            || !(match self.direction {
                Direction::ToRemote => session.sharing.file_to_remote,
                Direction::FromRemote => session.sharing.file_from_remote && directions().from,
            })
            || state.clips.epoch != self.epoch
            || state.clips.evidence.revision != self.revision
            || !state
                .clips
                .owner
                .as_ref()
                .is_some_and(|w| w.same(&self.window))
            || a.direction != self.direction
            || !a.current(&state, &self.id)
            || (copy
                && (self.direction != Direction::FromRemote
                    || !state.flow.interactive()
                    || a.phase != Phase::Live))
        {
            return Err(CHANGED);
        }
        Ok(a.deadline())
    }

    fn live(&self, until: Instant) -> Result<()> {
        if Instant::now() >= until {
            return Err("expired");
        }
        self.validate(false).map(|_| ())
    }

    fn copy_deadline(&self) -> Result<Instant> {
        self.validate(true)
    }

    fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Self, &NSPasteboard, Instant) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let until = Instant::now() + LIMIT;
        let permit = UI.try_acquire().map_err(|_| FAILED)?;
        let lease = self.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        self.window
            .pin
            .as_ref()
            .ok_or(CHANGED)?
            .run_on_main_thread(move || {
                let _permit = permit;
                let result: Result<T> = autoreleasepool(|_| {
                    MainThreadMarker::new().ok_or(FAILED)?;
                    lease.live(until)?;
                    let pin = lease.window.pin.as_ref().ok_or(CHANGED)?;
                    if !lease
                        .window
                        .same(&Window::capture(pin.as_ref()).map_err(|_| CHANGED)?)
                    {
                        return Err(CHANGED);
                    }
                    lease.live(until)?;
                    // AppKit may have no pasteboard server during shutdown.
                    let board: Option<Retained<NSPasteboard>> =
                        unsafe { msg_send![NSPasteboard::class(), generalPasteboard] };
                    let board = board.ok_or(FAILED)?;
                    let value = work(&lease, &board, until)?;
                    lease.live(until)?;
                    Ok(value)
                });
                let _ = tx.try_send(result);
            })
            .map_err(|_| CHANGED)?;
        let result = rx
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .map_err(|_| "expired")??;
        self.live(until)?;
        Ok(result)
    }
}

fn sequence(board: &NSPasteboard) -> isize {
    // NSInteger, never truncate the counter to the Windows DWORD width.
    unsafe { msg_send![board, changeCount] }
}

struct Finder {
    lease: Lease,
    version: isize,
    copied: bool,
}

pub(in super::super) fn open(job: &Job) -> Result<impl super::super::worker::Platform> {
    if !directions().supports(job.direction) {
        return Err(FAILED);
    }
    let lease = Lease {
        session: job.session.clone(),
        id: job.id.clone(),
        epoch: job.epoch,
        revision: job.revision,
        direction: job.direction,
        window: job.window.clone(),
    };
    let version = lease.call(|lease, board, until| {
        if lease.direction == Direction::FromRemote {
            sheet::parent(lease)?;
        }
        let v = sequence(board);
        current(v, v, until)?;
        Ok(v)
    })?;
    Ok(Clipboard::new(Finder {
        lease,
        version,
        copied: false,
    }))
}

impl Board for Finder {
    fn check(&self) -> Result<()> {
        let version = self.version;
        let require_focus = self.lease.direction == Direction::FromRemote && !self.copied;
        self.lease.call(move |lease, board, until| {
            if require_focus {
                sheet::parent(lease)?;
            }
            current(version, sequence(board), until)
        })
    }
    fn private_parent(&self) -> Result<PathBuf> {
        self.lease.copy_deadline()?;
        unix::private_parent()
    }
    fn allow_items(&self, items: &[Item]) -> Result<()> {
        if self.lease.direction != Direction::FromRemote
            || self.copied
            || items.iter().any(|i| {
                !unix::component(&i.name)
                    || [".alias", ".fileloc", ".inetloc", ".webloc"]
                        .iter()
                        .any(|s| i.name.to_ascii_lowercase().ends_with(s))
            })
        {
            return Err(FAILED);
        }
        Ok(())
    }
    fn publish_copy(&mut self, files: &[PathBuf], guard: &dyn Fn() -> Result<()>) -> Result<()> {
        if self.copied {
            return Err(CHANGED);
        }
        let until = self.lease.copy_deadline()?;
        let urls = files
            .iter()
            .map(|p| super::file_url(p))
            .collect::<Result<Vec<_>>>()?;
        self.version = sheet::confirm(&self.lease, self.version, until, urls, guard)?;
        self.copied = true;
        Ok(())
    }
    fn selection(&self) -> Result<Option<Vec<PathBuf>>> {
        if self.lease.direction != Direction::ToRemote {
            return Err(FAILED);
        }
        let version = self.version;
        let items = self.lease.call(move |lease, board, until| {
            let pin = lease.window.pin.as_ref().ok_or(CHANGED)?;
            if !pin.is_visible().unwrap_or(false) || !pin.is_focused().unwrap_or(false) {
                return Err(CHANGED);
            }
            let check = || {
                lease.live(until)?;
                current(version, sequence(board), until)
            };
            check()?;
            // Read the original item array, not readObjectsForClasses:
            // class conversion can skip entries and resolve aliases.
            // SAFETY: immutable NSArray/NSPasteboardItem objects are retained
            // on the main thread. NSUInteger indices are bounded by count.
            unsafe {
                let list: Option<Retained<AnyObject>> = msg_send![board, pasteboardItems];
                let list = list.ok_or(FAILED)?;
                let count: usize = msg_send![&*list, count];
                if count > 64 {
                    return Err(FAILED);
                }
                let flavor = NSString::from_str(URL);
                let marker = NSString::from_str(MARKER);
                let mut entries = Vec::with_capacity(count);
                let mut total = 0usize;
                for i in 0..count {
                    check()?;
                    let item: Retained<AnyObject> = msg_send![&*list,objectAtIndex:i];
                    let types: Retained<AnyObject> = msg_send![&*item, types];
                    let ours: Bool = msg_send![&*types,containsObject:&*marker];
                    if ours.as_bool() {
                        return Err(FAILED);
                    }
                    let has: Bool = msg_send![&*types,containsObject:&*flavor];
                    if !has.as_bool() {
                        entries.push(None);
                        continue;
                    }
                    check()?;
                    let data: Option<Retained<NSData>> = msg_send![&*item,dataForType:&*flavor];
                    let data = data.ok_or(FAILED)?;
                    let len: usize = msg_send![&*data, length];
                    if !(1..=URI_LIMIT).contains(&len) {
                        return Err(FAILED);
                    }
                    total += len;
                    if total > 512 * 1024 {
                        return Err(FAILED);
                    }
                    entries.push(Some(data.to_vec()));
                }
                check()?;
                Ok(entries)
            }
        })?;
        paths(items)
    }
}

// Worker only. Check the actual opened spelling (including case and Unicode)
// and Finder alias flag without asking Launch Services to resolve the URL.
pub(in super::super) fn ordinary(file: &File, expected: &str) -> Result<()> {
    let mut path = [0u8; libc::PATH_MAX as usize];
    let mut info = [0u8; 32];
    // SAFETY: F_GETPATH takes MAXPATHLEN bytes. fgetxattr writes at most
    // the supplied buffer size, and missing metadata is the only benign error.
    unsafe {
        if libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) != 0
            || path.split(|&v| v == 0).next() != Some(expected.as_bytes())
        {
            return Err(CHANGED);
        }
        let n = libc::fgetxattr(
            file.as_raw_fd(),
            c"com.apple.FinderInfo".as_ptr(),
            info.as_mut_ptr().cast(),
            info.len(),
            0,
            0,
        );
        if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOATTR) {
            return Ok(());
        }
        if n != info.len() as isize || !finder_info(&info) {
            return Err(FAILED);
        }
    }
    Ok(())
}
