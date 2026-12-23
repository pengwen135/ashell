//! Only explicit foreground activation may select a controller.
//! Delayed reads and writes must never switch the active tab back.
use super::{Boundary, Result, Session, State, Window, CHANGED, DENIED};
use ::windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{GetForegroundWindow, IsWindowVisible},
};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex, Weak,
};

struct Active {
    session: Weak<Session>,
    socket: String,
    generation: u64,
    label: String,
    hwnd: usize,
    lease: u64,
}

impl Active {
    fn matches(&self, session: &Session, socket: &str, generation: u64, hwnd: usize) -> bool {
        self.hwnd == hwnd
            && self.socket == socket
            && self.generation == generation
            && std::ptr::eq(self.session.as_ptr(), session)
    }
}

#[derive(Default)]
struct Selection {
    active: Option<Active>,
    order: u64,
}

impl Selection {
    fn update(&mut self, next: Active, activate: bool) -> bool {
        if next.lease <= self.order {
            return false;
        }
        if !activate
            && !self.active.as_ref().is_some_and(|a| {
                a.session.ptr_eq(&next.session)
                    && a.hwnd == next.hwnd
                    && a.socket == next.socket
                    && a.generation == next.generation
            })
        {
            return false;
        }
        self.order = next.lease;
        self.active = activate.then_some(next);
        true
    }
}

static ACTIVE: Mutex<Selection> = Mutex::new(Selection {
    active: None,
    order: 0,
});
static ORDER: AtomicU64 = AtomicU64::new(1);
static LISTENING: AtomicBool = AtomicBool::new(false);

pub(super) fn order() -> u64 {
    ORDER.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn install() {
    if super::super::windows::listen().is_ok() && !LISTENING.swap(true, Ordering::AcqRel) {
        tauri::async_runtime::spawn(async {
            loop {
                CHANGED.notified().await;
                // Never take a session lock while holding ACTIVE.
                let owner = ACTIVE
                    .lock()
                    .unwrap()
                    .active
                    .as_ref()
                    .and_then(|a| a.session.upgrade());
                if let Some(session) = owner {
                    session.local_change();
                }
            }
        });
    }
}

pub(in crate::service::rdp) fn listening() -> bool {
    LISTENING.load(Ordering::Acquire)
}

pub(in crate::service::rdp) fn text_sequence() -> Option<u32> {
    super::super::windows::sequence().ok()
}

pub(super) fn destroyed(label: &str) {
    let mut selection = ACTIVE.lock().unwrap();
    if selection.active.as_ref().is_some_and(|a| a.label == label) {
        selection.active = None;
        selection.order = order();
    }
}

fn foreground(hwnd: usize) -> bool {
    let hwnd = HWND(hwnd as *mut _);
    unsafe { GetForegroundWindow() == hwnd && IsWindowVisible(hwnd).as_bool() }
}

pub(in crate::service::rdp) fn focused(session: &Session, state: &State) -> Option<u64> {
    let active = ACTIVE.lock().unwrap();
    let a = active.active.as_ref()?;
    let view = state.view.as_ref()?;
    (!view.tx.is_closed()
        && a.matches(session, &view.key, state.authority.generation, a.hwnd)
        && foreground(a.hwnd))
    .then_some(a.lease)
}

pub(super) fn bind(
    session: &Arc<Session>,
    window: &Window,
    args: &Boundary,
    order: u64,
) -> Result<bool> {
    let activate = args.action == "activate";
    let pin = window.pin.as_ref().ok_or(DENIED)?;
    let hwnd = pin.hwnd().map_err(|_| DENIED)?.0 as usize;
    if activate && (!pin.is_focused().unwrap_or(false) || !pin.is_visible().unwrap_or(false)) {
        return Ok(false);
    }
    let mut state = session.lock();
    // Cleanup is still allowed during a resize, handover or permission loss.
    if !state.paste.sync
        || !state.owns_window(&window.label, &args.view_id, args.generation)
        || !args.permitted(
            session.sharing.for_view(state.guest),
            session.boundary_text_allowed(&state),
        )
    {
        return Err(DENIED);
    }
    let socket = if activate {
        super::save::owner(&state, window, args.generation)?.to_owned()
    } else {
        state.view.as_ref().ok_or(DENIED)?.key.clone()
    };
    if order <= state.paste.activity_order {
        return Ok(false);
    }
    state.paste.activity_order = order;
    let mut selection = ACTIVE.lock().unwrap();
    // The webview can activate before the renderer acknowledges its first frame.
    if activate && (!foreground(hwnd) || *session.stop.borrow()) {
        return Ok(false);
    }
    let changed = selection.update(
        Active {
            session: Arc::downgrade(session),
            label: window.label.clone(),
            generation: args.generation,
            socket,
            hwnd,
            lease: order,
        },
        activate,
    );
    // Replay rechecks focused(), which takes ACTIVE again.
    drop(selection);
    if changed {
        if activate {
            session.activate_text(&mut state, order);
        } else {
            session.cancel_text_frame(&mut state);
        }
    }
    Ok(changed)
}

#[cfg(test)]
#[tokio::test]
async fn split_panes_share_hwnd_but_never_activity() {
    let left = super::tests::pane_session();
    let right = super::tests::pane_session();
    let pane = |s: &Arc<Session>, generation, lease| Active {
        session: Arc::downgrade(s),
        socket: "socket".into(),
        label: "main".into(),
        hwnd: 7,
        generation,
        lease,
    };
    let mut selection = Selection::default();
    assert!(selection.update(pane(&left, 1, 1), true));
    assert!(selection.update(pane(&right, 2, 3), true));
    assert!(!selection.update(pane(&left, 1, 2), true));
    assert!(!selection.update(pane(&left, 1, 4), false));
    assert!(!selection.update(pane(&right, 1, 5), false));
    let current = selection.active.as_ref().unwrap();
    assert!(current.matches(&right, "socket", 2, 7));
    assert!(!current.matches(&left, "socket", 2, 7));
    assert!(!current.matches(&right, "other", 2, 7));
    assert!(selection.update(pane(&right, 2, 7), false));
    assert!(!selection.update(pane(&right, 2, 6), true));
    assert!(selection.active.is_none());
}
