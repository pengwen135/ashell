//! GTK owns every native window and signal. Only the bound surface and an
//! atomic stop flag cross to the renderer. Never put a GTK object in State.
use super::{geometry::Rect, unix::Placement, WindowKey};
use gtk::{gdk, glib, prelude::*};
use rdp_renderer::{BoundSurface, SurfaceFactory};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::c_void,
    mem::ManuallyDrop,
    ptr,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
};
use tauri::{webview::PlatformWebview, WebviewWindow};

pub(crate) mod x11;
pub(crate) const BACKEND: &str = "Vulkan";
static THREADS: OnceLock<bool> = OnceLock::new();

pub(crate) fn prepare_x11() {
    // main.rs calls run() directly. Do this before logging, plugins,
    // Builder, GTK or Tao. Never try a late initialization from a command.
    THREADS.get_or_init(|| {
        super::unix::enabled(
            std::env::var("ASHELL_RDP_UNIX_SHARED").ok().as_deref(),
            std::env::var("ASHELL_RDP_NATIVE").ok().as_deref(),
        ) && !gtk::is_initialized()
            && unsafe { libc::syscall(libc::SYS_gettid) == libc::getpid() as libc::c_long }
            && x11::init_threads()
    });
}

pub(super) fn pool<T>(op: impl FnOnce() -> T) -> T {
    op()
}

struct Identity {
    key: WindowKey,
    top: gtk::Widget,
    web: gtk::Widget,
    window: gdk::Window,
}

thread_local! {
    static NEXT: Cell<u64> = const {Cell::new(1)};
    static WINDOWS: RefCell<HashMap<String,Identity>> = RefCell::new(HashMap::new());
    // Do not run XDestroyWindow from TLS teardown while a detached worker
    // can still be inside the Vulkan loader. Only Pin::drop authorizes this.
    static PANES: RefCell<HashMap<u64,ManuallyDrop<Rc<Pane>>>> = RefCell::new(HashMap::new());
}

fn pane(token: u64) -> Option<Rc<Pane>> {
    PANES.with(|cell| cell.try_borrow().ok()?.get(&token).map(|p| Rc::clone(p)))
}

fn panes(key: WindowKey) -> Vec<Rc<Pane>> {
    PANES.with(|cell| {
        cell.borrow()
            .values()
            .filter(|p| p.key == key)
            .map(|p| Rc::clone(p))
            .collect()
    })
}

pub(super) fn window(label: &str, destroy: bool) -> Option<WindowKey> {
    if !gtk::is_initialized_main_thread() {
        return None;
    }
    let key = WINDOWS.with(|cell| {
        let mut windows = cell.try_borrow_mut().ok()?;
        let key = windows.get(label)?.key;
        if destroy {
            windows.remove(label);
        }
        Some(key)
    })?;
    if destroy {
        for p in panes(key) {
            p.retire();
        }
    }
    Some(key)
}

fn usable(top: &gtk::Widget, web: &gtk::Widget, window: &gdk::Window) -> bool {
    if window.is_destroyed()
        || !window.is_viewable()
        || window
            .state()
            .intersects(gdk::WindowState::ICONIFIED | gdk::WindowState::WITHDRAWN)
        || !top.is_mapped()
        || !web.is_mapped()
        || !web.is_sensitive()
        || !top.property::<bool>("is-active")
        || unsafe { !gtk::ffi::gtk_grab_get_current().is_null() }
    {
        return false;
    }
    web.toplevel().as_ref() == Some(top)
        && top.window().as_ref() == Some(window)
        && web.window().is_some_and(|w| unsafe {
            gdk::ffi::gdk_window_get_toplevel(w.as_ptr()) == window.as_ptr()
                && gdk::ffi::gdk_window_is_viewable(w.as_ptr()) != 0
        })
}

pub(super) fn visible(key: WindowKey) -> bool {
    WINDOWS.with(|cell| {
        cell.borrow()
            .values()
            .any(|id| id.key == key && usable(&id.top, &id.web, &id.window))
    })
}

pub(super) fn scale_changed(key: WindowKey) -> bool {
    panes(key)
        .iter()
        .any(|p| !p.life.probe && p.place.scale != p.web.scale_factor() as f64)
}

pub(super) fn hide(token: u64) {
    if let Some(p) = pane(token) {
        p.hide();
    }
}

pub(super) fn release(token: u64) {
    if !gtk::is_initialized_main_thread() {
        return;
    }
    let removed = PANES.with(|cell| cell.borrow_mut().remove(&token));
    if let Some(p) = removed {
        drop(ManuallyDrop::into_inner(p));
    }
}

pub(crate) fn device_rect(place: Placement) -> Option<Rect> {
    let [x, y, _, _] = place.bounds;
    let edge = |offset: f64, px: i32| {
        let v = offset * place.scale + f64::from(px);
        (v.fract() == 0. && (0.0..=i16::MAX as f64).contains(&v)).then_some(v as i32)
    };
    if !place.flipped || x < 0. || y < 0. {
        return None;
    }
    Some(Rect {
        x: edge(x, place.rect.x)?,
        y: edge(y, place.rect.y)?,
        ..place.rect
    })
}

pub(crate) fn contains([x, y, w, h]: [i32; 4], [a, b, c, d]: [i32; 4]) -> bool {
    x >= a
        && y >= b
        && w > 0
        && h > 0
        && c > 0
        && d > 0
        && i64::from(x) + i64::from(w) <= i64::from(a) + i64::from(c)
        && i64::from(y) + i64::from(h) <= i64::from(b) + i64::from(d)
}

fn allocation(widget: &gtk::Widget, top: &gtk::Widget) -> Option<[i32; 4]> {
    let (x, y) = widget.translate_coordinates(top, 0, 0)?;
    let a = widget.allocation();
    Some([x, y, a.width(), a.height()])
}

// Accept Wry's actual GtkBox/GtkFixed hierarchy. A viewport, overlay,
// scroller or overlapping GTK sibling needs clipping we cannot infer.
fn path(web: &gtk::Widget, top: &gtk::Widget) -> Option<Vec<gtk::Widget>> {
    let bounds = allocation(web, top)?;
    let mut widgets = vec![web.clone()];
    for _ in 0..8 {
        let current = widgets.last()?;
        let parent = current.parent()?;
        if !parent.is_mapped() || !contains(bounds, allocation(&parent, top)?) {
            return None;
        }
        if &parent == top {
            widgets.push(parent);
            return Some(widgets);
        }
        if !parent.is::<gtk::Box>() && !parent.is::<gtk::Fixed>() {
            return None;
        }
        for sibling in parent.downcast_ref::<gtk::Container>()?.children() {
            if &sibling == current || !sibling.is_mapped() {
                continue;
            }
            let [a, b, c, d] = allocation(&sibling, top)?.map(i64::from);
            let [x, y, w, h] = bounds.map(i64::from);
            if x < a + c && a < x + w && y < b + d && b < y + h {
                return None;
            }
        }
        widgets.push(parent);
    }
    None
}

pub(super) struct Target {
    pub key: WindowKey,
    top: gtk::Widget,
    web: gtk::Widget,
    window: gdk::Window,
}

pub(crate) fn on_x11<T>(
    threads: bool,
    gtk_main: bool,
    lookup: impl FnOnce() -> Option<(T, bool)>,
) -> Option<T> {
    if !threads || !gtk_main {
        return None;
    }
    let (target, x11) = lookup()?;
    x11.then_some(target)
}

impl Target {
    pub fn read(view: &PlatformWebview, label: &str, win: &WebviewWindow) -> Option<Self> {
        let threads = THREADS.get() == Some(&true);
        let gtk_main = gtk::is_initialized_main_thread();
        let (top, window) = on_x11(threads, gtk_main, || {
            if win.label() != label || win.as_ref().window().label() != label {
                return None;
            }
            let top = win.gtk_window().ok()?.upcast::<gtk::Widget>();
            let window = top.window()?;
            let x11 = window.display().is::<gdkx11::X11Display>();
            Some(((top, window), x11))
        })?;
        let web = view.inner().upcast::<gtk::Widget>();
        if web.toplevel().as_ref() != Some(&top)
            || web.display() != top.display()
            || window.display() != web.display()
            || window.is_destroyed()
        {
            return None;
        }
        let url = tauri::Url::parse(&web.property::<Option<String>>("uri")?).ok()?;
        if !super::trusted_source(label, &url) {
            return None;
        }
        let owner = top.as_ptr() as usize;
        let key = WINDOWS.with(|cell| {
            let mut windows = cell.try_borrow_mut().ok()?;
            if let Some(id) = windows.get(label) {
                return (id.top == top && id.web == web && id.window == window).then_some(id.key);
            }
            let serial = NEXT.with(|next| {
                let v = next.get();
                next.set(v.checked_add(1)?);
                Some(v)
            })?;
            let key = WindowKey { owner, serial };
            windows.insert(
                label.to_owned(),
                Identity {
                    key,
                    top: top.clone(),
                    web: web.clone(),
                    window: window.clone(),
                },
            );
            Some(key)
        })?;
        Some(Self {
            key,
            web,
            top,
            window,
        })
    }

    pub fn focused(&self) -> bool {
        self.top.property::<bool>("is-active") && self.web.property::<bool>("has-focus")
    }

    fn metrics(&self) -> Option<([f64; 4], f64, f64)> {
        if !usable(&self.top, &self.web, &self.window) {
            return None;
        }
        let scale = self.web.scale_factor();
        if scale <= 0 || scale != self.top.scale_factor() || scale != self.window.scale_factor() {
            return None;
        }
        let zoom = self.web.property::<f64>("zoom-level");
        if !zoom.is_finite() || zoom <= 0. {
            return None;
        }
        let bounds = allocation(&self.web, &self.top)?;
        path(&self.web, &self.top)?;
        Some((bounds.map(f64::from), scale.into(), zoom))
    }

    pub fn placement(&self, css: [f64; 4]) -> Option<Placement> {
        let (bounds, scale, zoom) = self.metrics()?;
        let place = Placement::physical(css, bounds, scale, zoom, true)?;
        device_rect(place)?;
        Some(place)
    }

    fn parent(&self, place: Placement) -> Option<x11::Parent> {
        if self.metrics()? != (place.bounds, place.scale, place.zoom) {
            return None;
        }
        let size = self.top.allocation();
        let scale = self.top.scale_factor();
        x11::Parent::read(
            &self.window,
            (
                size.width().checked_mul(scale)?,
                size.height().checked_mul(scale)?,
            ),
        )
    }

    pub fn bind(
        &self,
        token: u64,
        place: Placement,
        factory: &SurfaceFactory,
        probe: bool,
        live: Arc<AtomicBool>,
    ) -> Option<BoundSurface> {
        let child = self.parent(place)?.create(device_rect(place)?)?;
        let pane = Rc::new(Pane {
            token,
            key: self.key,
            place,
            web: self.web.clone(),
            child,
            life: Lifecycle::new(live, probe),
            signals: RefCell::new(Vec::new()),
            watching: Cell::new(false),
        });
        pane.watch(path(&self.web, &self.top)?);
        PANES.with(|cell| {
            let mut panes = cell.try_borrow_mut().ok()?;
            if panes.contains_key(&token) || !pane.life.active() {
                return None;
            }
            let surface = pane.child.bind(factory)?;
            panes.insert(token, ManuallyDrop::new(pane));
            Some(surface)
        })
    }

    pub fn valid(&self, token: u64, place: Placement) -> bool {
        let Some(p) = pane(token) else { return false };
        if p.key != self.key || p.place != place || !p.life.active() {
            return false;
        }
        let ok = self
            .parent(place)
            .zip(device_rect(place))
            .is_some_and(|(parent, rect)| p.child.matches(&parent, rect, p.life.shown.get()))
            && (p.life.probe
                || !panes(self.key).iter().any(|other| {
                    other.token != token && other.life.shown.get() && other.place.overlaps(place)
                }));
        if !ok {
            p.retire();
        }
        ok
    }

    pub fn shown(&self, token: u64) -> bool {
        pane(token).is_some_and(|p| {
            p.key == self.key && p.life.active() && p.life.shown.get() && !p.life.probe
        })
    }

    // An unmapped X window has no retained front buffer. Map only when
    // the first full frame is authorized, before presenting to its swapchain.
    pub fn prepare_full(&self, token: u64, place: Placement) -> bool {
        let Some(p) = pane(token) else { return false };
        if p.key != self.key || p.place != place {
            return false;
        }
        if !p.life.map(|| p.child.show()) {
            p.retire();
            return false;
        }
        true
    }

    pub fn show(&self, token: u64, place: Placement) -> bool {
        self.shown(token) && pane(token).is_some_and(|p| p.place == place)
    }
}

pub(crate) struct Lifecycle {
    live: Arc<AtomicBool>,
    shown: Cell<bool>,
    probe: bool,
}
impl Lifecycle {
    pub(crate) fn new(live: Arc<AtomicBool>, probe: bool) -> Self {
        Self {
            live,
            shown: Cell::new(false),
            probe,
        }
    }
    pub(crate) fn active(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }
    pub(crate) fn map(&self, show: impl FnOnce() -> bool) -> bool {
        if !self.active() || self.probe {
            return false;
        }
        if self.shown.get() {
            return true;
        }
        let mapped = show() && self.active();
        self.shown.set(mapped);
        mapped
    }
    pub(crate) fn hide(&self, unmap: impl FnOnce()) {
        if self.shown.replace(false) {
            unmap();
        }
    }
    pub(crate) fn retire(&self, park: impl FnOnce()) -> bool {
        if !self.live.swap(false, Ordering::AcqRel) {
            return false;
        }
        self.shown.set(false);
        park();
        true
    }
}

struct Pane {
    token: u64,
    key: WindowKey,
    place: Placement,
    web: gtk::Widget,
    child: x11::Child,
    life: Lifecycle,
    watching: Cell<bool>,
    signals: RefCell<Vec<(gtk::Widget, glib::SignalHandlerId)>>,
}

impl Pane {
    fn hide(&self) {
        self.life.hide(|| self.child.hide());
    }

    fn retire(&self) {
        // Run synchronously BEFORE GTK's unrealize class closure. Keeping a
        // GObject ref alone does not protect any X child from DestroyWindow.
        if self.life.retire(|| self.child.quarantine()) && !self.life.probe {
            super::unix::obscured(self.token);
        }
    }

    fn watch(self: &Rc<Self>, widgets: Vec<gtk::Widget>) {
        for widget in widgets {
            let mut signals = vec![
                "unmap",
                "unrealize",
                "destroy",
                "parent-set",
                "notify::scale-factor",
                "grab-notify",
            ];
            if widget == self.web {
                signals.extend(["notify::zoom-level", "notify::uri"]);
                let pane = Rc::downgrade(self);
                let id = widget.connect_local("notify::has-focus", false, move |_| {
                    if let Some(p) = pane.upgrade() {
                        if !p.web.property::<bool>("has-focus") {
                            p.retire();
                        }
                    }
                    None
                });
                self.signals.borrow_mut().push((widget.clone(), id));
            } else if widget.is::<gtk::Container>() {
                signals.push("add");
            }
            if widget.is::<gtk::ApplicationWindow>() {
                signals.push("notify::is-active");
            }
            for signal in signals {
                let pane = Rc::downgrade(self);
                let id = widget.connect_local(signal, false, move |_| {
                    if let Some(p) = pane.upgrade() {
                        p.retire();
                    }
                    None
                });
                self.signals.borrow_mut().push((widget.clone(), id));
            }
            let old = widget.allocation();
            let pane = Rc::downgrade(self);
            let id = widget.connect_size_allocate(move |_, new| {
                if (old.x(), old.y(), old.width(), old.height())
                    != (new.x(), new.y(), new.width(), new.height())
                {
                    if let Some(p) = pane.upgrade() {
                        p.retire();
                    }
                }
            });
            self.signals.borrow_mut().push((widget, id));
        }
        // Raw children have no GdkWindow wrapper. Observe only their own
        // VisibilityNotify, never consume or rewrite GTK input.
        unsafe {
            gdk::ffi::gdk_window_add_filter(
                ptr::null_mut(),
                Some(visibility),
                Rc::as_ptr(self) as *mut c_void,
            );
        }
        self.watching.set(true);
    }
}

unsafe extern "C" fn visibility(
    event: *mut gdk::ffi::GdkXEvent,
    _: *mut gdk::ffi::GdkEvent,
    data: *mut c_void,
) -> gdk::ffi::GdkFilterReturn {
    // SAFETY: the UI-thread-only filter is removed before Pane is freed.
    let p = unsafe { &*data.cast::<Pane>() };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if p.life.shown.get() && unsafe { p.child.obscured(event.cast()) } {
            p.retire();
        }
    }));
    gdk::ffi::GDK_FILTER_CONTINUE
}

impl Drop for Pane {
    fn drop(&mut self) {
        if self.watching.get() {
            unsafe {
                gdk::ffi::gdk_window_remove_filter(
                    ptr::null_mut(),
                    Some(visibility),
                    self as *mut Self as *mut c_void,
                );
            }
        }
        for (widget, id) in self.signals.get_mut().drain(..) {
            // GtkWidget::destroy can already have disconnected the handler
            // by the time the last GPU reference gets released.
            if unsafe {
                glib::gobject_ffi::g_signal_handler_is_connected(
                    widget.as_ptr().cast(),
                    id.as_raw(),
                )
            } != 0
            {
                widget.disconnect(id);
            }
        }
        self.hide();
    }
}
