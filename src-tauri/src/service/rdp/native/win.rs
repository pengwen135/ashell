//! DirectComposition visuals above the existing WebView2 child windows.
//! Visuals are not HWNDs. They cannot take focus, capture or hit-test mouse
//! messages, including across WebView2 process/thread boundaries.
use super::super::{flow::Header, shared::Job};
use super::cursor::{self, Draw, Link};
use super::{Binding, Frame, Layout, Rect, Session, WindowKey};
use rdp_renderer::{Completion, Gpu, Screen, Tile};
use std::{
    cell::RefCell,
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock, Weak,
    },
    time::Duration,
};
use tauri::{Manager, WebviewWindow, WindowEvent};
use tokio::sync::{mpsc, oneshot, watch, Mutex};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller as Controller;
use windows::{
    core::Interface,
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::DirectComposition::{
            DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionTarget,
            IDCompositionVisual,
        },
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{GetAncestor, GetClientRect, IsIconic, IsWindowVisible, GA_ROOT},
        },
    },
};

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);
// Workers, screens, shared textures and outstanding submissions own the device.
// A capability probe alone must not keep it alive for the process lifetime.
static GPU: Mutex<Weak<Gpu>> = Mutex::const_new(Weak::new());

pub fn register(win: &WebviewWindow) {
    let _ = APP.set(win.app_handle().clone());
}

fn enabled() -> bool {
    cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
        && std::env::var("ASHELL_RDP_NATIVE").as_deref() != Ok("0")
}

async fn acquire<T>(
    cache: &Mutex<Weak<T>>,
    healthy: impl FnOnce(&T) -> bool,
    open: impl std::future::Future<Output = Option<Arc<T>>>,
) -> Option<Arc<T>> {
    // Serialize creation too, including concurrent recoveries of a lost device.
    let mut slot = cache.lock().await;
    if let Some(device) = slot.upgrade().filter(|g| healthy(g)) {
        return Some(device);
    }
    let device = open.await?;
    *slot = Arc::downgrade(&device);
    Some(device)
}

async fn gpu() -> Option<Arc<Gpu>> {
    acquire(&GPU, |g| g.check().is_ok(), async {
        tokio::task::spawn_blocking(|| futures::executor::block_on(Gpu::open()))
            .await
            .ok()?
            .ok()
    })
    .await
}

async fn on_ui<T: Send + 'static>(
    win: &WebviewWindow,
    task: impl FnOnce(&Controller) -> Option<T> + Send + 'static,
) -> Option<T> {
    let (tx, rx) = oneshot::channel();
    win.with_webview(move |webview| {
        if !tx.is_closed() {
            let result = catch_unwind(AssertUnwindSafe(|| task(&webview.controller())));
            let _ = tx.send(result.ok().flatten());
        }
    })
    .ok()?;
    rx.await.ok().flatten()
}

struct Viewport {
    hwnd: HWND,
    scale: f64,
    bounds: [i32; 4],
}

impl Viewport {
    fn read(controller: &Controller, owner: usize) -> Option<Self> {
        let mut hwnd = HWND::default();
        let mut bounds = RECT::default();
        let mut client = RECT::default();
        let mut zoom = 0.0;
        // Both controller and bounds are read on the owning STA. Wry can use
        // a nested parent, so don't assume the root's origin is the WebView's.
        unsafe {
            controller.ParentWindow(&mut hwnd).ok()?;
            controller.Bounds(&mut bounds).ok()?;
            controller.ZoomFactor(&mut zoom).ok()?;
            if hwnd.0.is_null() || GetAncestor(hwnd, GA_ROOT).0 as usize != owner {
                return None;
            }
            GetClientRect(hwnd, &mut client).ok()?;
            if bounds.left < 0
                || bounds.top < 0
                || bounds.right > client.right
                || bounds.bottom > client.bottom
            {
                return None;
            }
            let scale = f64::from(GetDpiForWindow(hwnd)) / 96.0 * zoom;
            Some(Self {
                hwnd,
                scale,
                bounds: [bounds.left, bounds.top, bounds.right, bounds.bottom],
            })
        }
    }

    fn visible(&self) -> bool {
        unsafe {
            IsWindowVisible(self.hwnd).as_bool()
                && !IsIconic(GetAncestor(self.hwnd, GA_ROOT)).as_bool()
        }
    }
}

struct Pane {
    // Surface must be released before its visual and the parent target.
    screen: Screen,
    visual: IDCompositionVisual,
    rect: Rect,
    shown: bool,
    clip: Option<u32>,
}

impl Pane {
    fn clip(&mut self, width: Option<u32>) -> windows::core::Result<()> {
        use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
        // SAFETY: called on the owning STA with a live pane-local rectangle.
        unsafe {
            if let Some(width) = width {
                self.visual.SetClip2(&D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: width as f32,
                    bottom: self.rect.height as f32,
                })?;
            } else {
                self.visual.SetClip(None)?;
            }
        }
        self.clip = width;
        Ok(())
    }
}

struct Scene {
    panes: HashMap<u64, Pane>,
    root: IDCompositionVisual,
    _target: IDCompositionTarget,
    device: IDCompositionDesktopDevice,
    hwnd: HWND,
}

// Accessed only on the WebView2 STA. Retain the controller's identity until
// Destroyed, when looking up the HWND through Tauri may already fail.
struct Instance {
    key: WindowKey,
    controller: Controller,
}

thread_local! {
    static WINDOWS: RefCell<HashMap<String, Instance>> = RefCell::default();
    static SCENES: RefCell<HashMap<WindowKey, Scene>> = RefCell::default();
}

fn local_page(controller: &Controller, label: &str) -> Option<()> {
    let mut url = windows::core::PWSTR::null();
    // SAFETY: WebView2 allocates the string on success and take_pwstr frees it.
    unsafe { controller.CoreWebView2().ok()?.Source(&mut url).ok()? };
    let url = tauri::Url::parse(&webview2_com::take_pwstr(url)).ok()?;
    super::trusted_source(label, &url).then_some(())
}

fn identify(controller: &Controller, label: &str, owner: usize) -> Option<WindowKey> {
    static SERIAL: AtomicU64 = AtomicU64::new(1);
    local_page(controller, label)?;
    let mut parent = HWND::default();
    unsafe {
        controller.ParentWindow(&mut parent).ok()?;
        if owner == 0 || GetAncestor(parent, GA_ROOT).0 as usize != owner {
            return None;
        }
    }
    WINDOWS.with(|cell| {
        let mut windows = cell.try_borrow_mut().ok()?;
        let instance = windows.entry(label.to_owned()).or_insert_with(|| Instance {
            key: WindowKey {
                owner,
                serial: SERIAL.fetch_add(1, Ordering::Relaxed),
            },
            controller: controller.clone(),
        });
        (instance.key.owner == owner && instance.controller == *controller).then_some(instance.key)
    })
}

fn current_window(controller: &Controller, window: WindowKey) -> Option<()> {
    let label = WINDOWS.with(|cell| {
        cell.try_borrow()
            .ok()?
            .iter()
            .find_map(|(label, instance)| {
                (instance.key == window && instance.controller == *controller)
                    .then(|| label.clone())
            })
    })?;
    local_page(controller, &label)
}

impl Scene {
    fn new(hwnd: HWND) -> Option<Self> {
        unsafe {
            let device: IDCompositionDesktopDevice = DCompositionCreateDevice2(None).ok()?;
            let target = device.CreateTargetForHwnd(hwnd, true).ok()?;
            let root: IDCompositionVisual = device.CreateVisual().ok()?.cast().ok()?;
            target.SetRoot(&root).ok()?;
            device.Commit().ok()?;
            Some(Self {
                hwnd,
                root,
                device,
                _target: target,
                panes: HashMap::new(),
            })
        }
    }

    fn with<T>(
        window: WindowKey,
        hwnd: HWND,
        f: impl FnOnce(&mut Scene) -> Option<T>,
    ) -> Option<T> {
        SCENES.with(|cell| {
            let mut scenes = cell.try_borrow_mut().ok()?;
            let scene = match scenes.entry(window) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => entry.insert(Self::new(hwnd)?),
            };
            if scene.hwnd != hwnd {
                return None;
            }
            let result = f(scene);
            // Probes and failed layouts never install a pane.
            if scene.panes.is_empty() {
                scenes.remove(&window);
            }
            result
        })
    }

    fn build(&self, gpu: &Arc<Gpu>, rect: Rect, source: (u32, u32)) -> Option<Pane> {
        unsafe {
            let visual: IDCompositionVisual = self.device.CreateVisual().ok()?.cast().ok()?;
            visual.SetOffsetX2(rect.x as f32).ok()?;
            visual.SetOffsetY2(rect.y as f32).ok()?;
            let screen = gpu
                .screen(visual.as_raw(), (rect.width, rect.height), source)
                .ok()?;
            // No content is attached to the tree until its first complete frame.
            self.device.Commit().ok()?;
            Some(Pane {
                screen,
                visual,
                rect,
                shown: false,
                clip: None,
            })
        }
    }

    fn present(
        &mut self,
        id: u64,
        header: Header,
        tiles: &[Tile],
        job: Option<&Job>,
    ) -> Option<Completion> {
        let pane = self.panes.get_mut(&id)?;
        let completion = if let Some(job) = job {
            pane.screen.present_shared(
                &job.slot,
                header.epoch,
                header.seq,
                header.base,
                header.full,
                &job.rects,
            )
        } else {
            pane.screen
                .present(header.epoch, header.seq, header.base, header.full, tiles)
        }
        .ok()?;
        unsafe {
            if !pane.shown {
                self.root.AddVisual(&pane.visual, true, None).ok()?;
                pane.shown = true;
            }
            // Also publishes swap chain replacements following surface loss.
            self.device.Commit().ok()?;
        }
        Some(completion)
    }

    fn cursor(&mut self, id: u64, draw: Draw) -> Option<Option<Completion>> {
        let pane = self.panes.get_mut(&id)?;
        let completion = match draw {
            Draw::Clear => pane.screen.clear_cursor().ok()?,
            Draw::Present { epoch, cursor } => {
                Some(pane.screen.cursor(epoch, cursor::sprite(cursor)).ok()?)
            }
        };
        if completion.is_some() {
            unsafe {
                self.device.Commit().ok()?;
            }
        }
        Some(completion)
    }
}

fn discard(window: WindowKey, id: u64) -> bool {
    SCENES.with(|cell| {
        let Ok(mut scenes) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(scene) = scenes.get_mut(&window) else {
            return true;
        };
        let Some(pane) = scene.panes.remove(&id) else {
            return true;
        };
        if pane.shown {
            unsafe {
                if scene.root.RemoveVisual(&pane.visual).is_err() || scene.device.Commit().is_err()
                {
                    // A broken composition tree must not leave a stale overlay.
                    drop(pane);
                    scenes.remove(&window);
                    return false;
                }
            }
        }
        drop(pane);
        if scene.panes.is_empty() {
            scenes.remove(&window);
        }
        true
    })
}

// Socket loss and helper exit can occur while the worker is waiting on
// the GPU. Release the visual immediately, without waiting for that fence.
pub(super) fn retire(window: WindowKey, id: u64) {
    if let Some(app) = APP.get() {
        let _ = app.run_on_main_thread(move || {
            discard(window, id);
        });
    }
}

async fn remove(win: &WebviewWindow, window: WindowKey, id: u64) -> bool {
    on_ui(win, move |_| Some(discard(window, id)))
        .await
        .unwrap_or(false)
}

pub async fn available() -> bool {
    if !enabled() {
        return false;
    }
    let probe = async {
        let app = APP.get()?;
        let win = app.get_webview_window("main").or_else(|| {
            app.webview_windows()
                .into_values()
                .find(|w| super::guest_id(w.label()).is_some() && super::trusted(w))
        })?;
        if !super::trusted(&win) {
            return None;
        }
        let owner = win.hwnd().ok()?.0 as usize;
        let gpu = gpu().await?;
        let label = win.label().to_owned();
        on_ui(&win, move |controller| {
            let window = identify(controller, &label, owner)?;
            let view = Viewport::read(controller, window.owner)?;
            Scene::with(window, view.hwnd, |scene| {
                let rect = Rect {
                    x: 0,
                    y: 0,
                    width: 64,
                    height: 64,
                };
                let _probe = scene.build(&gpu, rect, (64, 64))?;
                gpu.check().ok()
            })
        })
        .await
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(5), probe).await,
        Ok(Some(()))
    )
}

pub fn window_event(label: &str, event: &WindowEvent) {
    let destroy = matches!(event, WindowEvent::Destroyed);
    if matches!(event, WindowEvent::Focused(false)) {
        let key = WINDOWS.with(|cell| Some(cell.try_borrow().ok()?.get(label)?.key));
        if let Some(key) = key {
            let sessions: Vec<_> = super::super::SESSIONS
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect();
            for session in sessions {
                let mut state = session.lock();
                state.blur_pointer(key);
                if state
                    .native
                    .as_ref()
                    .is_some_and(|binding| binding.window == key)
                {
                    session.finish_paste(&mut state, false);
                }
            }
        }
    }
    if !destroy && !matches!(event, WindowEvent::Resized(_) | WindowEvent::Focused(false)) {
        return;
    }
    let Some(window) = WINDOWS.with(|cell| {
        let mut windows = cell.try_borrow_mut().ok()?;
        if destroy {
            return windows.remove(label).map(|instance| instance.key);
        }
        let key = windows.get(label)?.key;
        let zero =
            matches!(event, WindowEvent::Resized(size) if size.width == 0 || size.height == 0);
        let minimized = unsafe { IsIconic(HWND(key.owner as *mut _)).as_bool() };
        (zero || minimized).then_some(key)
    }) else {
        return;
    };
    let sessions: Vec<_> = super::super::SESSIONS
        .lock()
        .unwrap()
        .values()
        .cloned()
        .collect();
    for session in sessions {
        session.window_lost(window, destroy);
    }
    remove_scene(window);
}

fn remove_scene(window: WindowKey) {
    SCENES.with(|cell| {
        if let Ok(mut scenes) = cell.try_borrow_mut() {
            scenes.remove(&window);
        }
    });
}

pub(super) async fn detach(
    win: &WebviewWindow,
    control: &super::super::Control,
    view: &str,
) -> bool {
    let label = win.label().to_owned();
    let generation = control.generation;
    let session = control.session.clone();
    let Some(request) = session.lock().capture_detach(&label, view, generation) else {
        return false;
    };
    let Ok(owner) = win.hwnd().map(|h| h.0 as usize) else {
        return false;
    };
    let view = view.to_owned();
    on_ui(win, move |controller| {
        let window = identify(controller, &label, owner)?;
        let id = {
            let mut state = session.lock();
            if !state.can_detach(window, &label, &view, &request) {
                return None;
            }
            session.detach_surface(&mut state).ok()?
        };
        if let Some(id) = id {
            return Some(discard(window, id));
        }
        Some(true)
    })
    .await
    .unwrap_or(false)
}

pub(super) async fn layout(
    win: WebviewWindow,
    session: Arc<Session>,
    generation: u64,
    layout: Layout,
) -> bool {
    if !enabled() {
        return false;
    }
    let Ok(owner) = win.hwnd().map(|h| h.0 as usize) else {
        return false;
    };
    let label = win.label().to_owned();
    let socket = {
        let state = session.lock();
        if !state.owns_window(&label, &layout.view_id, generation) || state.moving() {
            return false;
        }
        state.view.as_ref().unwrap().key.clone()
    };
    let reserve_session = session.clone();
    let view_id = layout.view_id.clone();
    let revision = layout.revision;
    let Some((window, source, events)) = on_ui(&win, move |controller| {
        let window = identify(controller, &label, owner)?;
        let mut state = reserve_session.lock();
        if !state.shared.supported()
            || state.view.as_ref()?.key != socket
            || !state.reserve(window, &label, &view_id, generation, revision)
        {
            return None;
        }
        Some((window, state.size?, state.view.as_ref()?.tx.clone()))
    })
    .await
    else {
        return false;
    };
    let label = win.label().to_owned();
    let pending = |state: &super::State| {
        state.authority.generation == generation
            && state.layout_pending == Some(window)
            && state.revision == revision
            && state
                .view
                .as_ref()
                .is_some_and(|v| events.same_channel(&v.tx))
    };
    let Some(gpu) = gpu().await else {
        let mut state = session.lock();
        if pending(&state) {
            session.fallback(&mut state, "device_unavailable");
        }
        return false;
    };
    let events = events.clone();
    let worker_gpu = gpu.clone();
    let allocate = {
        let state = session.lock();
        pending(&state) && state.native.is_none() && state.shared.texture.enabled
    };
    let texture = if allocate {
        let gpu = gpu.clone();
        tokio::task::spawn_blocking(move || gpu.shared_texture(source))
            .await
            .ok()
            .and_then(Result::ok)
    } else {
        None
    };
    let ui_session = session.clone();
    let focus_window = win.clone();
    let result = on_ui(&win, move |controller| {
        current_window(controller, window)?;
        let focused = layout.pointer.is_some() && focus_window.is_focused().unwrap_or(false);
        let current = |state: &super::State| {
            state.authority.generation == generation
                && state.layout_pending == Some(window)
                && state.revision == revision
                && state.size == Some(source)
                && !state.moving()
                && state.owns_window(&label, &layout.view_id, generation)
                && state
                    .view
                    .as_ref()
                    .is_some_and(|v| events.same_channel(&v.tx))
        };
        let old = {
            let state = ui_session.lock();
            if !current(&state) {
                return None;
            }
            state.native.as_ref().map(|n| n.id)
        };
        let view = Viewport::read(controller, window.owner)?;
        let rect = super::geometry::physical(
            [layout.x, layout.y, layout.width, layout.height],
            view.scale,
            view.bounds,
        )
        .filter(|_| layout.visible && view.visible());
        let Some(rect) = rect else {
            let mut state = ui_session.lock();
            if current(&state) {
                if let Some(id) = ui_session.detach_surface(&mut state).ok()? {
                    drop(state);
                    discard(window, id);
                }
            }
            return Some(Placement::Hidden);
        };
        let clip = match layout.overlay_rect {
            Some(p) => match super::geometry::right_clip(
                rect,
                [p.x, p.y, p.width, p.height],
                view.scale,
                view.bounds,
            ) {
                Some(width) => Some(width),
                None => return Some(Placement::OverlayUnsupported),
            },
            None => None,
        };
        Scene::with(window, view.hwnd, |scene| {
            if let Some(pane) = old.and_then(|id| scene.panes.get_mut(&id)) {
                let changed = pane.rect != rect;
                if changed {
                    pane.screen.resize(rect.width, rect.height).ok()?;
                    unsafe {
                        pane.visual.SetOffsetX2(rect.x as f32).ok()?;
                        pane.visual.SetOffsetY2(rect.y as f32).ok()?;
                    }
                    pane.rect = rect;
                }
                if changed || pane.clip != clip {
                    if let Err(e) = pane.clip(clip) {
                        return clip_failure(clip, e.code().0 as u32);
                    }
                    unsafe { scene.device.Commit().ok()? };
                    log::trace!("RDP DComp overlay clipped={}", clip.is_some());
                }
                let mut state = ui_session.lock();
                if !current(&state) {
                    return None;
                }
                state.layout_pending = None;
                state.apply_pointer(&layout, focused);
                return Some(Placement::Updated);
            }
            let mut pane = scene.build(&gpu, rect, source)?;
            if let Err(e) = pane.clip(clip) {
                return clip_failure(clip, e.code().0 as u32);
            }
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let (frames, rx) = mpsc::channel(1);
            let mut state = ui_session.lock();
            if !current(&state) {
                return None;
            }
            state.layout_pending = None;
            state.native = Some(Binding { window, id, frames });
            state.shared.texture.retire();
            if allocate && texture.is_none() {
                state.shared.texture.failure = Some("device");
            }
            state.shared.texture.slot = texture;
            let changes = Link::bind(&mut state)?;
            if ui_session.refresh(&mut state).is_err() || !state.bound(id) {
                state.drop_native();
                return None;
            }
            if state.pacing.enabled {
                ui_session.publish_pacing(&mut state);
            }
            state.apply_pointer(&layout, focused);
            drop(state);
            scene.panes.insert(id, pane);
            Some(Placement::Start {
                id,
                old,
                rx,
                changes,
            })
        })
    })
    .await;
    match result {
        Some(Placement::Updated) => true,
        Some(Placement::Start {
            id,
            old,
            rx,
            changes,
        }) => {
            if let Some(old) = old {
                remove(&win, window, old).await;
            }
            if !session.lock().bound(id) {
                return false;
            }
            let worker = Worker {
                id,
                window,
                source,
                win,
                session: Arc::downgrade(&session),
                gpu: worker_gpu,
            };
            tauri::async_runtime::spawn(worker.run(rx, changes));
            true
        }
        Some(Placement::Hidden) => false,
        Some(Placement::OverlayUnsupported) => {
            let mut state = session.lock();
            if pending(&state) {
                session.fallback(&mut state, "overlay");
                state.shared.texture.failure = Some("overlay");
                session.publish_pacing(&mut state);
            }
            false
        }
        None => {
            let mut state = session.lock();
            if pending(&state) {
                session.fallback(&mut state, "composition");
                state.shared.texture.failure = Some("device");
                session.publish_pacing(&mut state);
            }
            false
        }
    }
}

fn clip_failure(clip: Option<u32>, code: u32) -> Option<Placement> {
    // E_NOTIMPL, E_NOINTERFACE, E_INVALIDARG, DXGI_ERROR_UNSUPPORTED.
    // Removing a clip and device/commit failures are composition failures.
    (clip.is_some() && matches!(code, 0x80004001 | 0x80004002 | 0x80070057 | 0x887a0004))
        .then_some(Placement::OverlayUnsupported)
}

enum Placement {
    OverlayUnsupported,
    Hidden,
    Updated,
    Start {
        id: u64,
        old: Option<u64>,
        rx: mpsc::Receiver<Frame>,
        changes: watch::Receiver<u64>,
    },
}

struct Worker {
    id: u64,
    window: WindowKey,
    source: (u32, u32),
    session: Weak<Session>,
    gpu: Arc<Gpu>,
    win: WebviewWindow,
}

// Poll all three long-lived futures until one closes or reports failure.
// Dropping the remaining futures invalidates queued on_ui callbacks.
async fn schedule(
    frames: impl std::future::Future<Output = Option<&'static str>>,
    cursors: impl std::future::Future<Output = Option<&'static str>>,
    health: impl std::future::Future<Output = Option<&'static str>>,
) -> Option<&'static str> {
    tokio::select! {
        reason = frames => reason,
        reason = cursors => reason,
        reason = health => reason,
    }
}

impl Worker {
    async fn draw_cursor(&self, changes: &mut watch::Receiver<u64>) -> Option<()> {
        let mut latest = changes.clone();
        let (id, window, weak) = (self.id, self.window, self.session.clone());
        let (completion, epoch, serial, consumed) = on_ui(&self.win, move |controller| {
            current_window(controller, window)?;
            let session = weak.upgrade()?;
            let view = Viewport::read(controller, window.owner)?;
            if !view.visible() {
                return None;
            }
            // Sample on the STA. Updates during a busy UI turn coalesce
            // without continuously invalidating a queued position.
            let state = session.lock();
            let serial = *latest.borrow_and_update();
            let draw = state.cursor_draw(window, id, serial);
            drop(state);
            let Some(draw) = draw else {
                return Some((None, None, serial, latest));
            };
            let epoch = match &draw {
                Draw::Clear => None,
                Draw::Present { epoch, .. } => Some(*epoch),
            };
            let completion = Scene::with(window, view.hwnd, |scene| scene.cursor(id, draw))?;
            Some((completion, epoch, serial, latest))
        })
        .await?;
        *changes = consumed;
        if let Some(completion) = completion {
            tokio::task::spawn_blocking(move || completion.wait())
                .await
                .ok()?
                .ok()?;
            if let Some(epoch) = epoch {
                self.session
                    .upgrade()?
                    .cursor_completed(window, id, serial, epoch);
            }
        }
        Some(())
    }

    fn current(&self, seq: Option<u32>) -> bool {
        self.session.upgrade().is_some_and(|session| {
            let state = session.lock();
            state.bound(self.id) && seq.is_none_or(|s| state.flow.pending(s))
        })
    }

    async fn draw(&self, frame: Frame, header: Header) -> Option<()> {
        // Raw shared parts already own validated Bytes. Only PNG decoding
        // needs a blocking worker.
        let job = if frame.parts.is_empty() {
            let session = self.session.upgrade()?;
            let job = session
                .lock()
                .shared
                .texture
                .take(self.id, header.epoch, header.seq)?;
            let slot = job.slot.clone();
            tokio::task::spawn_blocking(move || slot.wait_ready(header.seq))
                .await
                .ok()?
                .ok()?;
            Some(job)
        } else {
            None
        };
        let draw_job = job.clone();
        let raw = frame.parts.iter().all(|part| part.codec == 0);
        let decode = move || {
            frame
                .parts
                .into_iter()
                .map(|p| Tile::decode(p.x, p.y, p.width, p.height, p.codec, p.data))
                .collect::<rdp_renderer::Result<Vec<_>>>()
        };
        let tiles = if raw {
            decode().ok()?
        } else {
            tokio::task::spawn_blocking(decode).await.ok()?.ok()?
        };
        let (id, window, weak) = (self.id, self.window, self.session.clone());
        let completion = on_ui(&self.win, move |controller| {
            current_window(controller, window)?;
            let session = weak.upgrade()?;
            {
                let mut state = session.lock();
                if !state.bound(id) || !state.flow.pending(header.seq) {
                    return None;
                }
                state.flow.start_draw(header.seq);
            }
            let view = Viewport::read(controller, window.owner)?;
            if !view.visible() {
                return None;
            }
            Scene::with(window, view.hwnd, |scene| {
                scene.present(id, header, &tiles, draw_job.as_ref())
            })
        })
        .await?;
        tokio::task::spawn_blocking(move || completion.wait())
            .await
            .ok()?
            .ok()?;
        if let Some(job) = job {
            self.session.upgrade()?.release_texture(&job)?;
        }
        Some(())
    }

    async fn rebuild(&mut self, rx: &mut mpsc::Receiver<Frame>) -> Option<()> {
        let session = self.session.upgrade()?;
        {
            let mut state = session.lock();
            if !state.bound(self.id) {
                return None;
            }
            // Advance the epoch before yielding: an already published
            // successor can now only release its lease, never rebase us.
            // Producers also hold state. Clear only old jobs, never a newly
            // published full frame that raced an asynchronous rebuild.
            super::discard_queued(rx);
            session.refresh(&mut state).ok()?;
            state.shared.texture.failure = Some("device");
            session.publish_pacing(&mut state);
        }
        let (id, source, window) = (self.id, self.source, self.window);
        let (rect, clip) = on_ui(&self.win, move |controller| {
            current_window(controller, window)?;
            let geometry = SCENES.with(|cell| {
                let scenes = cell.try_borrow().ok()?;
                let pane = scenes.get(&window)?.panes.get(&id)?;
                Some((pane.rect, pane.clip))
            })?;
            discard(window, id).then_some(geometry)
        })
        .await?;
        let replacement = gpu().await?;
        self.gpu = replacement.clone();
        let weak = self.session.clone();
        on_ui(&self.win, move |controller| {
            current_window(controller, window)?;
            let view = Viewport::read(controller, window.owner)?;
            if !view.visible() || !weak.upgrade()?.lock().bound(id) {
                return None;
            }
            Scene::with(window, view.hwnd, |scene| {
                let mut pane = scene.build(&replacement, rect, source)?;
                pane.clip(clip).ok()?;
                let session = weak.upgrade()?;
                let state = session.lock();
                if !state.bound(id) {
                    return None;
                }
                scene.panes.insert(id, pane);
                Some(())
            })
        })
        .await?;
        self.current(None).then_some(())
    }

    async fn frames(&self, rx: &mut mpsc::Receiver<Frame>) -> Option<&'static str> {
        while let Some(frame) = rx.recv().await {
            let header = frame.header();
            if !self.current(Some(header.seq)) {
                continue;
            }
            let drawn =
                tokio::time::timeout(Duration::from_secs(5), self.draw(frame, header)).await;
            if !self.current(Some(header.seq)) {
                continue;
            }
            if !matches!(drawn, Ok(Some(()))) {
                return Some("present");
            }
            let session = self.session.upgrade()?;
            session.presented(self.id, header.epoch, header.seq, header.full);
        }
        None
    }

    async fn cursors(&self, changes: &mut watch::Receiver<u64>) -> Option<&'static str> {
        while changes.changed().await.is_ok() {
            if !matches!(
                tokio::time::timeout(Duration::from_secs(5), self.draw_cursor(changes)).await,
                Ok(Some(()))
            ) {
                return Some("cursor_present");
            }
        }
        None
    }

    async fn health(&self) -> Option<&'static str> {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if self.gpu.check().is_err() {
                return Some("device_lost");
            }
        }
    }

    async fn run(mut self, mut rx: mpsc::Receiver<Frame>, mut changes: watch::Receiver<u64>) {
        let mut recovered: Option<std::time::Instant> = None;
        loop {
            // One outstanding job per lane. Only STA submissions serialize.
            // A pending fence never prevents the other lane from submitting.
            // Cancel both lanes together on retirement or before rebuilding.
            let reason = schedule(
                self.frames(&mut rx),
                self.cursors(&mut changes),
                self.health(),
            )
            .await;
            let Some(reason) = reason else { break };
            if !self.current(None) {
                break;
            }
            // A single successful frame does not end a device-loss loop.
            if recovered.is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
                && self.rebuild(&mut rx).await.is_some()
            {
                recovered = Some(std::time::Instant::now());
                continue;
            }
            if let Some(session) = self.session.upgrade() {
                let mut state = session.lock();
                if state.bound(self.id) {
                    session.fallback(&mut state, reason);
                }
            }
            break;
        }
        // A retired worker need not pin the device while waiting for the STA.
        drop(self.gpu);
        remove(&self.win, self.window, self.id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    #[tokio::test]
    async fn concurrent_owners_share_until_last_release_then_reopen() {
        let cache = Mutex::new(Weak::new());
        let get = || {
            acquire(&cache, |_| true, async {
                tokio::task::yield_now().await;
                Some(Arc::new(1))
            })
        };
        let (first, second) = tokio::join!(get(), get());
        let (first, second) = (first.unwrap(), second.unwrap());
        assert!(Arc::ptr_eq(&first, &second));
        let old = Arc::downgrade(&first);
        drop(first);
        let moved = get().await.unwrap();
        assert!(Arc::ptr_eq(&second, &moved));
        drop(second);
        drop(moved);
        assert!(old.upgrade().is_none());
        let reopened = get().await.unwrap();
        assert!(!old.ptr_eq(&Arc::downgrade(&reopened)));
        drop(reopened);
        assert!(cache.lock().await.upgrade().is_none());
    }

    #[tokio::test]
    async fn failed_recovery_retries_and_old_owners_cannot_evict_replacement() {
        let lost = Arc::new(0);
        let cache = Mutex::new(Arc::downgrade(&lost));
        let healthy = |value: &i32| *value != 0;
        assert!(acquire(&cache, healthy, async { None }).await.is_none());
        let replacement = acquire(&cache, healthy, async { Some(Arc::new(1)) })
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&lost, &replacement));
        drop(lost);
        let next = acquire(&cache, healthy, async { None }).await.unwrap();
        assert!(Arc::ptr_eq(&replacement, &next));
    }

    #[test]
    fn only_unsupported_panel_clips_are_recoverable() {
        for code in [0x80004001, 0x80004002, 0x80070057, 0x887a0004] {
            assert!(matches!(
                clip_failure(Some(320), code),
                Some(Placement::OverlayUnsupported)
            ));
            assert!(clip_failure(None, code).is_none());
        }
        for code in [0x887a0005, 0x887a0006, 0x887a0007, 0x80004005] {
            assert!(clip_failure(Some(320), code).is_none());
        }
    }

    #[tokio::test]
    async fn frame_and_cursor_can_progress_while_other_fence_is_pending() {
        let (submitted, wait_frame) = oneshot::channel();
        let (cursor, wait_cursor) = oneshot::channel();
        let (commit, wait_commit) = oneshot::channel();
        let frames = async {
            submitted.send(()).unwrap();
            wait_cursor.await.unwrap();
            commit.send(()).unwrap();
            std::future::pending().await
        };
        let cursors = async {
            wait_frame.await.unwrap();
            cursor.send(()).unwrap();
            wait_commit.await.unwrap();
            Some("cursor_present")
        };
        let reason = tokio::time::timeout(
            Duration::from_secs(1),
            schedule(frames, cursors, std::future::pending()),
        )
        .await
        .unwrap();
        assert_eq!(reason, Some("cursor_present"));
    }

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    fn apartment() -> Apartment {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        Apartment
    }

    #[test]
    #[ignore = "requires a Windows desktop with a hardware DX12 adapter and DirectComposition"]
    fn rdp_dx12_two_windows_three_panes_survive_independent_removal() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW,
        };

        struct TestWindow(HWND, WindowKey);
        impl Drop for TestWindow {
            fn drop(&mut self) {
                remove_scene(self.1);
                unsafe { DestroyWindow(self.0) }.unwrap();
            }
        }
        let _apt = apartment();
        let create = |serial| {
            // Real hidden top-level windows, without starting a Tauri host.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    windows::core::w!("STATIC"),
                    windows::core::w!("RDP DComp test"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    800,
                    480,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .unwrap();
            assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
            TestWindow(
                hwnd,
                WindowKey {
                    owner: hwnd.0 as usize,
                    serial,
                },
            )
        };
        let main = create(1);
        let guest = create(2);
        assert_ne!(main.0, guest.0);
        let gpu = futures::executor::block_on(Gpu::open()).unwrap();
        assert!(Scene::with(main.1, main.0, |_| Some(())).is_some());
        assert!(Scene::with(main.1, main.0, |_| None::<()>).is_none());
        SCENES.with(|cell| assert!(cell.borrow().is_empty()));
        let full = Tile::decode(0, 0, 320, 200, 0, Bytes::from(vec![255; 320 * 200 * 4])).unwrap();
        let patch = Tile::decode(1, 1, 1, 1, 0, Bytes::from_static(&[42, 8, 3, 255])).unwrap();
        let draw = |win: &TestWindow, id: u64, seq: u32| {
            Scene::with(win.1, win.0, |scene| {
                if seq == 1 {
                    let rect = Rect {
                        x: if id == 2 { 320 } else { 0 },
                        y: 0,
                        width: 320,
                        height: 200,
                    };
                    let pane = scene.build(&gpu, rect, (320, 200))?;
                    assert!(scene.panes.insert(id, pane).is_none());
                }
                let tile = if seq == 1 { &full } else { &patch };
                scene.present(
                    id,
                    Header {
                        epoch: 1,
                        seq,
                        base: seq - 1,
                        full: seq == 1,
                    },
                    std::slice::from_ref(tile),
                    None,
                )
            })
            .unwrap()
            .wait()
            .unwrap();
        };
        draw(&main, 1, 1);
        draw(&main, 2, 1);
        draw(&guest, 3, 1);
        use super::super::super::cursor::{Cursor, Shape};
        let overlay = |win: &TestWindow, id: u64, position| {
            let cursor = Cursor {
                position: Some(position),
                shape: Shape::Rgba {
                    width: 2,
                    height: 1,
                    hot_x: 1,
                    hot_y: 0,
                    pixels: Bytes::from_static(&[255, 0, 0, 128, 0, 255, 0, 255]),
                },
            };
            Scene::with(win.1, win.0, |scene| {
                scene.cursor(id, Draw::Present { epoch: 1, cursor })
            })
        };
        assert!(overlay(&main, 3, (1, 1)).is_none());
        assert!(overlay(&guest, 1, (1, 1)).is_none());
        for (window, id, pos) in [
            (&main, 1, (0, 0)),
            (&guest, 3, (319, 199)),
            (&main, 1, (20, 20)),
        ] {
            overlay(window, id, pos).unwrap().unwrap().wait().unwrap();
        }
        for (window, id, visible) in [(&main, 1, true), (&main, 2, false), (&guest, 3, true)] {
            let clear =
                Scene::with(window.1, window.0, |scene| scene.cursor(id, Draw::Clear)).unwrap();
            assert_eq!(clear.is_some(), visible);
            if let Some(done) = clear {
                done.wait().unwrap();
            }
        }
        assert!(Scene::with(main.1, guest.0, |_| Some(())).is_none());
        assert!(discard(main.1, 3));
        assert!(discard(guest.1, 2));
        assert!(discard(main.1, 1));
        assert!(discard(main.1, 1));
        SCENES.with(|cell| {
            let scenes = cell.borrow();
            assert_eq!(scenes.len(), 2);
            assert_eq!(scenes[&main.1].panes.len(), 1);
        });
        draw(&main, 2, 2);
        draw(&guest, 3, 2);
        let stale = main.1;
        drop(main);
        assert!(discard(stale, 2));
        remove_scene(WindowKey {
            owner: guest.1.owner,
            serial: stale.serial,
        });
        draw(&guest, 3, 3);
        assert!(discard(guest.1, 3));
        SCENES.with(|cell| assert!(cell.borrow().is_empty()));
        draw(&guest, 4, 1);
        assert!(discard(guest.1, 3));
        draw(&guest, 4, 2);
        drop(guest);
        SCENES.with(|cell| assert!(cell.borrow().is_empty()));
        gpu.check().unwrap();
        let weak = Arc::downgrade(&gpu);
        drop(gpu);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    #[ignore = "requires a Windows desktop with a hardware DX12 adapter and DirectComposition"]
    fn rdp_dx12_swap_chain_and_partial_upload() {
        let _apt = apartment();
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice2(None) }.unwrap();
        let visual: IDCompositionVisual = unsafe { device.CreateVisual() }.unwrap().cast().unwrap();
        let gpu = futures::executor::block_on(Gpu::open()).unwrap();
        let mut screen = unsafe { gpu.screen(visual.as_raw(), (320, 200), (320, 200)) }.unwrap();
        unsafe { device.Commit() }.unwrap();
        let full = Tile::decode(0, 0, 320, 200, 0, Bytes::from(vec![255; 320 * 200 * 4])).unwrap();
        let patch = Tile::decode(12, 4, 1, 1, 0, Bytes::from_static(&[64, 128, 255, 255])).unwrap();
        assert!(screen
            .present(1, 2, 1, false, std::slice::from_ref(&patch))
            .is_err());
        screen
            .present(1, 1, 0, true, &[full])
            .unwrap()
            .wait()
            .unwrap();
        screen.resize(480, 300).unwrap();
        assert!(screen.cursor(2, None).is_err());
        let sprite = rdp_renderer::Sprite {
            position: (10, 10),
            hotspot: (0, 0),
            size: (1, 1),
            pixels: Bytes::from_static(&[40, 50, 60, 128]),
        };
        screen.cursor(1, Some(sprite)).unwrap().wait().unwrap();
        screen.resize(640, 400).unwrap();
        screen.cursor(1, None).unwrap().wait().unwrap();
        unsafe { device.Commit() }.unwrap();
        screen
            .present(1, 2, 1, false, &[patch])
            .unwrap()
            .wait()
            .unwrap();
        gpu.check().unwrap();
    }
}
