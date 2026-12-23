//! A message-only window on the bounded offer worker. No UI thread waits
//! for network data on our behalf and WM_RENDERALLFORMATS never starts I/O.
use super::{Result, DROP, FAILED};
use ::windows::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::DataExchange::{
            AddClipboardFormatListener, GetClipboardOwner, RemoveClipboardFormatListener,
        },
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE,
                WM_CLIPBOARDUPDATE, WM_RENDERFORMAT,
            },
        },
    },
};
use std::cell::{Cell, OnceCell};

// The app setup thread owns this message window for the UI loop's lifetime.
// File workers keep their separate, short-lived render windows.
struct Listener {
    owner: Owner,
}
thread_local! {
    static LISTENER: OnceCell<Listener> = const { OnceCell::new() };
}
impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            let _ = RemoveClipboardFormatListener(self.owner.0);
        }
    }
}

pub(super) fn listen() -> Result<()> {
    LISTENER.with(|slot| {
        if slot.get().is_some() {
            return Ok(());
        }
        let owner = Owner::new()?;
        unsafe { AddClipboardFormatListener(owner.0) }.map_err(|_| FAILED)?;
        slot.set(Listener { owner }).map_err(|_| FAILED)
    })
}

pub(super) struct Owner(pub(super) HWND);

impl Owner {
    pub(super) fn new() -> Result<Self> {
        // SAFETY: created, pumped and destroyed on this worker only.
        unsafe {
            let window = Self(
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!(""),
                    Default::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
                .map_err(|_| FAILED)?,
            );
            if !SetWindowSubclass(window.0, Some(message), 1, 0).as_bool() {
                return Err(FAILED);
            }
            Ok(window)
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

// Only a synchronous sent message inside PeekMessage may consume this
// stack borrow. Never store a Rust pointer in window data or message params.
type Callback = (HWND, *mut (), unsafe fn(*mut ()));
thread_local! {
    static ACTIVE: Cell<Option<Callback>> = const { Cell::new(None) };
}
struct Clear;
impl Drop for Clear {
    fn drop(&mut self) {
        ACTIVE.set(None);
    }
}

pub(super) fn pump(hwnd: HWND, fetch: impl FnOnce() -> Result<()>) -> Option<Result<()>> {
    unsafe fn call<F: FnOnce()>(ptr: *mut ()) {
        // SAFETY: installed below with the same F and consumed once.
        if let Some(f) = unsafe { &mut *ptr.cast::<Option<F>>() }.take() {
            f();
        }
    }
    fn install<F: FnOnce()>(hwnd: HWND, f: &mut Option<F>) -> Clear {
        ACTIVE.set(Some((hwnd, std::ptr::from_mut(f).cast(), call::<F>)));
        Clear
    }
    let mut result = None;
    {
        let mut action = Some(|| {
            result = Some(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(fetch))
                    .unwrap_or(Err(FAILED)),
            );
        });
        let _clear = install(hwnd, &mut action);
        // PeekMessage delivers sent messages before looking at posted ones.
        // Posted WM_RENDERFORMAT messages must not trigger a transfer.
        unsafe {
            let _ = PeekMessageW(&mut MSG::default(), Some(hwnd), 0, 0, PM_REMOVE);
        }
    }
    result
}

unsafe extern "system" fn message(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        // No clipboard access, session locks, or I/O on the window thread.
        if LISTENER
            .try_with(|s| s.get().is_some_and(|v| v.owner.0 == hwnd))
            .unwrap_or(false)
        {
            super::super::desktop::CHANGED.notify_one();
        }
        return LRESULT(0);
    }
    if msg == WM_RENDERFORMAT {
        if w.0 == DROP as usize && unsafe { GetClipboardOwner().ok() } == Some(hwnd) {
            if let Some((owner, ptr, call)) = ACTIVE.take() {
                if hwnd == owner {
                    // SAFETY: TLS is cleared before the borrow ends and
                    // take prevents reentrant calls during the transfer.
                    unsafe {
                        call(ptr);
                    }
                }
            }
        }
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}
