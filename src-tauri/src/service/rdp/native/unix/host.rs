//! No NSView/GTK handles in a session or in a worker. The UI owns children
//! indexed by token. A lease may hide one, only the last GPU pin removes it.
use super::super::super::{Control, SESSIONS};
use super::super::{cursor::Link, Layout, Session, WindowKey};
use super::{
    enabled,
    platform::{self, Target},
    worker::Worker,
    Pinned, Placement, Route,
};
use rdp_renderer::{Screen, SurfaceFactory};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};
use tauri::{Manager, WebviewWindow, WindowEvent};
use tokio::{
    sync::{oneshot, Semaphore, SemaphorePermit},
    time::timeout,
};

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);
// A blocked drawable retains its own slot. Never grow an unbounded list
// of pending opens or orphaned render threads on a wedged driver.
static SLOTS: Semaphore = Semaphore::const_new(10);
static PROBE: Semaphore = Semaphore::const_new(1);
pub(super) const LIMIT: Duration = Duration::from_secs(5);

pub fn register(win: &WebviewWindow) {
    let _ = APP.set(win.app_handle().clone());
}

fn opted_in() -> bool {
    enabled(
        std::env::var("ASHELL_RDP_UNIX_SHARED").ok().as_deref(),
        std::env::var("ASHELL_RDP_NATIVE").ok().as_deref(),
    )
}

pub(crate) struct Lease {
    pub(super) token: u64,
    pub(super) place: Placement,
    pub(super) revision: u64,
}
impl Lease {
    pub(crate) fn hide(&self) {
        let token = self.token;
        if let Some(app) = APP.get() {
            let _ = app.run_on_main_thread(move || platform::hide(token));
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.hide()
    }
}

pub(super) struct Pin {
    pub token: u64,
    _slot: SemaphorePermit<'static>,
}
impl Drop for Pin {
    fn drop(&mut self) {
        let token = self.token;
        if let Some(app) = APP.get() {
            let _ = app.run_on_main_thread(move || platform::release(token));
        }
    }
}
type Task = Box<dyn FnOnce(&mut Screen) + Send>;
pub(super) struct Canvas {
    pub token: u64,
    pub backend: &'static str,
    pub live: Arc<std::sync::atomic::AtomicBool>,
    queue: std::sync::mpsc::SyncSender<Task>,
}
impl Canvas {
    pub async fn execute(
        &self,
        task: impl FnOnce(&mut Screen) -> Option<bool> + Send + 'static,
    ) -> Option<bool> {
        let (tx, rx) = oneshot::channel();
        self.queue
            .try_send(Box::new(move |screen| {
                if !tx.is_closed() {
                    let _ = tx.send(task(screen));
                }
            }))
            .ok()?;
        timeout(LIMIT, rx).await.ok()?.ok()?
    }
}

pub(super) async fn ui<T: Send + 'static>(
    win: &WebviewWindow,
    task: impl FnOnce(&Target) -> Option<T> + Send + 'static,
) -> Option<T> {
    let (tx, rx) = oneshot::channel();
    let label = win.label().to_owned();
    let window = win.clone();
    win.with_webview(move |webview| {
        if !tx.is_closed() {
            let result = catch_unwind(AssertUnwindSafe(|| {
                let target = Target::read(&webview, &label, &window)?;
                task(&target)
            }));
            let _ = tx.send(result.ok().flatten());
        }
    })
    .ok()?;
    timeout(LIMIT, rx).await.ok()?.ok()?
}

pub(super) async fn open(
    win: &WebviewWindow,
    key: WindowKey,
    place: Placement,
    source: (u32, u32),
    probe: bool,
    current: impl FnOnce() -> bool + Send + 'static,
) -> Option<Canvas> {
    let slot = SLOTS.try_acquire().ok()?;
    let token = NEXT
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
        .ok()?;
    let win = win.clone();
    let live = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (tx, rx) = oneshot::channel();
    let (queue, jobs) = std::sync::mpsc::sync_channel::<Task>(1);
    // A driver blocked in open, nextDrawable, poll or Drop must not keep
    // Tokio shutdown waiting. Only this bounded thread owns the Screen.
    std::thread::Builder::new()
        .name("rdp-surface".into())
        .spawn(move || {
            let screen = platform::pool(|| {
                let factory = SurfaceFactory::new().ok()?;
                if tx.is_closed() {
                    return None;
                }
                // Cancellation of the caller must never drop a bound
                // surface on GTK. Only this bounded thread receives it.
                // The outer deadline returns to the caller independently.
                let (send, receive) = std::sync::mpsc::sync_channel(1);
                let owner = win.clone();
                let ui_factory = factory.clone();
                #[cfg(target_os = "linux")]
                let stop = live.clone();
                let deadline = std::time::Instant::now() + LIMIT;
                win.with_webview(move |webview| {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let target = Target::read(&webview, owner.label(), &owner)?;
                        if target.key != key || std::time::Instant::now() >= deadline || !current()
                        {
                            return None;
                        }
                        #[cfg(target_os = "linux")]
                        let gpu = target.bind(token, place, &ui_factory, probe, stop)?;
                        #[cfg(target_os = "macos")]
                        let gpu = target.bind(token, place, &ui_factory, probe)?;
                        Some(Pinned {
                            gpu,
                            pin: Pin { token, _slot: slot },
                        })
                    }));
                    drop(ui_factory);
                    let _ = send.send(result.ok().flatten());
                })
                .ok()?;
                let bound = receive.recv().ok()??;
                if tx.is_closed() || !live.load(Ordering::Acquire) {
                    return None;
                }
                bound.map(|surface| {
                    let size = (place.rect.width, place.rect.height);
                    let screen = futures::executor::block_on(surface.open(size, source)).ok()?;
                    screen.check().ok()?;
                    (screen.backend_name() == platform::BACKEND).then_some(screen)
                })
            });
            let Some(mut screen) = screen else { return };
            let backend = screen.gpu.backend_name();
            if tx
                .send(Canvas {
                    token: screen.pin.token,
                    backend,
                    live,
                    queue,
                })
                .is_ok()
            {
                for task in jobs {
                    platform::pool(|| task(&mut screen.gpu));
                }
            }
            platform::pool(|| drop(screen));
        })
        .ok()?;
    rx.await.ok()
}

pub async fn available() -> bool {
    if !opted_in() {
        return false;
    }
    let Ok(_permit) = PROBE.try_acquire() else {
        return false;
    };
    let probe = async {
        let app = APP.get()?;
        let win = app.get_webview_window("main").or_else(|| {
            app.webview_windows()
                .into_values()
                .find(|w| super::super::guest_id(w.label()).is_some() && super::super::trusted(w))
        })?;
        if !super::super::trusted(&win) {
            return None;
        }
        let (key, place) = ui(&win, |target| {
            Some((target.key, target.placement([0., 0., 32., 32.])?))
        })
        .await?;
        let screen = open(&win, key, place, (64, 64), true, || true).await?;
        let token = screen.token;
        let valid = ui(&win, move |target| {
            (target.key == key && target.valid(token, place)).then_some(())
        })
        .await;
        drop(screen);
        valid
    };
    matches!(timeout(LIMIT, probe).await, Ok(Some(())))
}

pub(crate) async fn detach(win: &WebviewWindow, control: &Control, view: &str) -> bool {
    let session = control.session.clone();
    let label = win.label().to_owned();
    let Some(request) = session
        .lock()
        .capture_detach(&label, view, control.generation)
    else {
        return false;
    };
    let view = view.to_owned();
    ui(win, move |target| {
        let mut state = session.lock();
        if !state.can_detach(target.key, &label, &view, &request) {
            return None;
        }
        if let Some(pane) = &state.unix_pane {
            platform::hide(pane.token);
        }
        if state.drop_native().is_some() {
            session.refresh(&mut state).ok()?;
        }
        Some(())
    })
    .await
    .is_some()
}

struct Pending {
    route: Route,
    session: Arc<Session>,
    revision: u64,
    place: Placement,
}
impl Drop for Pending {
    fn drop(&mut self) {
        let mut state = self.session.lock();
        if self.route.pending(&state, self.revision) {
            state.layout_pending = None;
        }
    }
}

enum Action {
    Applied,
    Open(Pending),
}

pub(crate) async fn layout(
    win: WebviewWindow,
    session: Arc<Session>,
    generation: u64,
    layout: Layout,
) -> bool {
    if !opted_in() || APP.get().is_none() {
        return false;
    }
    let label = win.label().to_owned();
    let socket = {
        let s = session.lock();
        if !s.owns_window(&label, &layout.view_id, generation)
            || s.moving()
            || !s.shared.supported()
        {
            return false;
        }
        let Some(v) = &s.view else { return false };
        v.key.clone()
    };
    let revision = layout.revision;
    let action = ui(&win, move |target| {
        let place = target
            .placement([layout.x, layout.y, layout.width, layout.height])
            .filter(|_| layout.visible);
        let focused = target.focused();
        let key = target.key;
        let existing = session
            .lock()
            .unix_pane
            .as_ref()
            .map(|p| (p.token, p.place));
        let reusable =
            existing.filter(|(token, prior)| Some(*prior) == place && target.valid(*token, *prior));
        let mut state = session.lock();
        let route = Route {
            key,
            socket,
            label,
            view: layout.view_id.clone(),
            generation,
            source: state.size?,
        };
        if !route.owns(&state)
            || !state.shared.supported()
            || *session.stop.borrow()
            || (layout.cursor_version.is_some() && state.native.is_none())
            || !state.reserve(key, &route.label, &route.view, generation, revision)
        {
            return None;
        }
        if let Some(pane) = &mut state.unix_pane {
            if reusable == Some((pane.token, pane.place)) {
                pane.revision = revision;
                state.layout_pending = None;
                state.apply_pointer(&layout, focused);
                return Some(Action::Applied);
            }
            if place.is_none() || Some(pane.place) == place {
                session.fallback(&mut state, "unix_geometry");
                return None;
            }
        }
        // Never change a live layer's geometry during acquire/configure.
        // Hide it now and let the old worker drain independently. A new
        // rectangle gets a fresh layer and a full helper baseline.
        if state.drop_native().is_some() {
            session.refresh(&mut state).ok()?;
        }
        let place = place?;
        state.layout_pending = Some(key);
        drop(state);
        Some(Action::Open(Pending {
            route,
            session,
            revision,
            place,
        }))
    })
    .await;
    let pending = match action {
        Some(Action::Applied) => return true,
        Some(Action::Open(p)) => p,
        None => return false,
    };
    let Pending {
        route,
        session,
        place,
        ..
    } = &pending;
    let (auth, check) = (Arc::downgrade(session), route.clone());
    let Ok(Some(screen)) = timeout(
        LIMIT,
        open(&win, route.key, *place, route.source, false, move || {
            auth.upgrade()
                .is_some_and(|s| check.pending(&s.lock(), revision))
        }),
    )
    .await
    else {
        return false;
    };
    let token = screen.token;
    let (s, r, placement) = (session.clone(), route.clone(), *place);
    let start = ui(&win, move |target| {
        if target.key != r.key || !target.valid(token, placement) {
            return None;
        }
        let mut state = s.lock();
        if !r.pending(&state, revision) || *s.stop.borrow() {
            return None;
        }
        state.layout_pending = None;
        let frames = s
            .bind_unix_locked(&mut state, &r.socket, r.generation, r.key)
            .ok()?;
        state.unix_pane = Some(Lease {
            token,
            place: placement,
            revision,
        });
        let id = state.native.as_ref().map(|b| b.id);
        let changes = Link::bind(&mut state);
        drop(state);
        Some((id?, frames, changes?))
    })
    .await;
    let Some((id, frames, changes)) = start else {
        return false;
    };
    let worker = Worker {
        win,
        session: Arc::downgrade(session),
        route: route.clone(),
        id,
        place: *place,
    };
    tauri::async_runtime::spawn(worker.run(screen, frames, changes));
    true
}

pub(crate) fn obscured(token: u64) {
    // Never acquire a session mutex reentrantly from an AppKit notification.
    tauri::async_runtime::spawn(async move {
        let sessions: Vec<_> = SESSIONS.lock().unwrap().values().cloned().collect();
        for session in sessions {
            let mut state = session.lock();
            if state.unix_pane.as_ref().is_some_and(|p| p.token == token) {
                session.fallback(&mut state, "window_hidden");
            }
        }
    });
}

pub fn window_event(label: &str, event: &WindowEvent) {
    let destroy = matches!(event, WindowEvent::Destroyed);
    let Some(key) = platform::window(label, destroy) else {
        return;
    };
    let blur = matches!(event, WindowEvent::Focused(false));
    let resize = matches!(
        event,
        WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
    ) || (matches!(event, WindowEvent::Moved(_)) && platform::scale_changed(key));
    let hidden = matches!(event, WindowEvent::CloseRequested { .. }) || !platform::visible(key);
    if !destroy && !hidden && !blur && !resize {
        return;
    }
    let sessions: Vec<_> = SESSIONS.lock().unwrap().values().cloned().collect();
    for s in sessions {
        if destroy || hidden {
            s.window_lost(key, destroy);
            continue;
        }
        let mut state = s.lock();
        if blur {
            state.blur_pointer(key);
            if state.native.as_ref().is_some_and(|n| n.window == key) {
                let _ = s.command("releaseAll", serde_json::json!({}));
            }
        }
        if resize {
            if state.layout_pending == Some(key) {
                state.layout_pending = None
            }
            if state.native.as_ref().is_some_and(|n| n.window == key) {
                // Tauri delivers a fresh layout after a DPI/size change.
                // Fence the old hit area before JS handles that event.
                state.drop_native();
                let _ = s.refresh(&mut state);
            }
        }
    }
}
