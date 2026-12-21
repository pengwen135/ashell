//! GTK supplies the display, never an environment guess or a caller string.
//! Only copy scalar identity on GTK's thread. No shared Xlib connection is
//! passed to the Rust X11 client and no native-renderer switch is involved.
use super::{Directions, Job, Result, CHANGED, FAILED};
use crate::service::rdp::{file_clipboard::unix, save::Window};
use gtk::{gdk, prelude::*};
use std::{
    ffi::{c_char, c_int, c_ulong, c_void, CStr},
    os::fd::RawFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, OnceLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

#[link(name = "X11")]
unsafe extern "C" {
    fn XConnectionNumber(display: *mut c_void) -> c_int;
    fn XDisplayString(display: *mut c_void) -> *const c_char;
    fn XDefaultScreen(display: *mut c_void) -> c_int;
    fn XRootWindow(display: *mut c_void, screen: c_int) -> c_ulong;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Peer {
    pid: libc::pid_t,
    uid: libc::uid_t,
    gid: libc::gid_t,
}
pub(super) fn peer(fd: RawFd) -> Option<Peer> {
    // SAFETY: Linux peer credentials for this live, connected AF_UNIX fd.
    unsafe {
        let mut addr: libc::sockaddr_storage = std::mem::zeroed();
        let mut len = std::mem::size_of_val(&addr) as libc::socklen_t;
        if libc::getpeername(fd, std::ptr::addr_of_mut!(addr).cast(), &mut len) != 0
            || addr.ss_family as c_int != libc::AF_UNIX
        {
            return None;
        }
        let mut cred: libc::ucred = std::mem::zeroed();
        len = std::mem::size_of_val(&cred) as libc::socklen_t;
        if libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(cred).cast(),
            &mut len,
        ) != 0
            || len as usize != std::mem::size_of_val(&cred)
            || cred.pid <= 0
        {
            return None;
        }
        Some(Peer {
            pid: cred.pid,
            uid: cred.uid,
            gid: cred.gid,
        })
    }
}

pub(super) fn local(name: &str, screen: usize) -> bool {
    let Some(rest) = name.strip_prefix(':') else {
        return false;
    };
    let (number, suffix) = rest.split_once('.').unwrap_or((rest, "0"));
    let numeric = |s: &str| !s.is_empty() && s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit());
    numeric(number)
        && number.parse::<u16>().is_ok()
        && numeric(suffix)
        && suffix.parse::<usize>() == Ok(screen)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Site {
    pub(super) name: String,
    pub(super) screen: usize,
    pub(super) peer: Peer,
    pub(super) root: u32,
    display: usize,
}

fn identify(display: &gdk::Display) -> Option<Site> {
    // Older Xwayland servers need not expose the XWAYLAND extension.
    // Environment hints may veto, but never establish display identity.
    if !gtk::is_initialized_main_thread()
        || display.is_closed()
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|s| !s.is_empty())
        || std::env::var_os("WAYLAND_SOCKET").is_some()
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|s| s.eq_ignore_ascii_case("wayland"))
    {
        return None;
    }
    let x11 = display.downcast_ref::<gdkx11::X11Display>()?;
    // SAFETY: synchronous getters on the live GDK X11 display, GTK thread only.
    unsafe {
        let d = gdkx11::ffi::gdk_x11_display_get_xdisplay(x11.as_ptr()).cast::<c_void>();
        if d.is_null() {
            return None;
        }
        let ptr = XDisplayString(d);
        if ptr.is_null() {
            return None;
        }
        let name = CStr::from_ptr(ptr).to_str().ok()?;
        let screen = usize::try_from(XDefaultScreen(d)).ok()?;
        if !local(name, screen) {
            return None;
        }
        let root = u32::try_from(XRootWindow(d, screen as c_int)).ok()?;
        if root == 0 {
            return None;
        }
        Some(Site {
            name: name.to_owned(),
            screen,
            peer: peer(XConnectionNumber(d))?,
            root,
            display: d as usize,
        })
    }
}

struct Installed {
    site: Site,
    closed: AtomicBool,
    status: watch::Sender<Option<Directions>>,
}
static INSTALLED: OnceLock<Installed> = OnceLock::new();

pub(super) fn gate(open: bool, matched: bool, xfixes: u32, staging: bool) -> Directions {
    let enabled = open && matched && (1..=5).contains(&xfixes);
    Directions {
        to: enabled,
        from: enabled && staging,
    }
}

pub(in super::super) fn install() -> bool {
    if !gtk::is_initialized_main_thread() {
        return false;
    }
    let Some(display) = gdk::Display::default() else {
        return false;
    };
    let Some(site) = identify(&display) else {
        return false;
    };
    if INSTALLED
        .set(Installed {
            site,
            closed: AtomicBool::new(false),
            status: watch::channel(None).0,
        })
        .is_err()
    {
        return false;
    }
    let Some(installed) = INSTALLED.get() else {
        return false;
    };
    display.connect_closed(move |_, _| {
        installed.closed.store(true, Ordering::Release);
        installed.status.send_replace(Some(Directions::default()));
    });
    // Extension and private-parent metadata only. Never inspect a selection
    // (even its owner) or create a stage during install/capabilities.
    std::thread::Builder::new()
        .name("rdp-x11-availability".into())
        .spawn(move || {
            let result = super::wire::probe(&installed.site)
                .map(|version| {
                    gate(
                        !installed.closed.load(Ordering::Acquire),
                        true,
                        version,
                        unix::private_parent().is_ok(),
                    )
                })
                .unwrap_or_default();
            installed.status.send_replace(Some(result));
        })
        .is_ok()
}

pub(in crate::service::rdp) async fn wait_ready() {
    if let Some(installed) = INSTALLED.get() {
        let mut rx = installed.status.subscribe();
        let _ =
            tokio::time::timeout(Duration::from_millis(650), rx.wait_for(|v| v.is_some())).await;
    }
}

pub(in super::super) fn directions() -> Directions {
    INSTALLED
        .get()
        .filter(|s| !s.closed.load(Ordering::Acquire))
        .and_then(|s| *s.status.borrow())
        .unwrap_or_default()
}

pub(super) fn for_job(job: &Job) -> Result<&'static Site> {
    let s = INSTALLED.get().ok_or(FAILED)?;
    if !directions().supports(job.direction) {
        return Err(CHANGED);
    }
    let until = Instant::now() + Duration::from_secs(2);
    let window = job.window.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    job.window
        .pin
        .as_ref()
        .ok_or(CHANGED)?
        .run_on_main_thread(move || {
            let valid = (|| -> Option<bool> {
                if Instant::now() >= until || !gtk::is_initialized_main_thread() {
                    return None;
                }
                let win = window.pin.as_ref()?;
                if !window.same(&Window::capture(win.as_ref()).ok()?) {
                    return None;
                }
                let top = win.gtk_window().ok()?.upcast::<gtk::Widget>();
                let native = top.window()?;
                Some(
                    !native.is_destroyed()
                        && native.is_viewable()
                        && native.display() == top.display()
                        && identify(&native.display())? == s.site,
                )
            })() == Some(true);
            let _ = tx.try_send(valid);
        })
        .map_err(|_| CHANGED)?;
    if rx.recv_timeout(until.saturating_duration_since(Instant::now())) != Ok(true)
        || Instant::now() >= until
        || s.closed.load(Ordering::Acquire)
    {
        return Err(CHANGED);
    }
    Ok(&s.site)
}
