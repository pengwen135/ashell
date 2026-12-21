//! AppKit adapter. All retained objects stay in main-thread storage. A
//! sibling of WKWebView hosts one dedicated layer, never the webview's layer.
use super::{unix::Placement, WindowKey};
use objc2::{
    define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool},
    sel, ClassType, DefinedClass, MainThreadOnly,
};
use objc2_app_kit::{NSView, NSWindow};
use objc2_foundation::{
    MainThreadMarker, NSNotificationCenter, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    NSURL,
};
use objc2_quartz_core::CAMetalLayer;
use rdp_renderer::{BoundSurface, SurfaceFactory};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    mem::ManuallyDrop,
    ptr::NonNull,
};
use tauri::webview::PlatformWebview;

pub(crate) const BACKEND: &str = "Metal";

pub(super) fn pool<T>(work: impl FnOnce() -> T) -> T {
    objc2::rc::autoreleasepool(|_| work())
}

struct ChildState {
    invalid: Cell<bool>,
    token: u64,
}

define_class!(
    #[unsafe(super(NSView))]
    #[ivars = ChildState]
    struct AShellRdpMetalView;

    impl AShellRdpMetalView {
        // The webview remains the only input surface. No tracking areas,
        // first responder changes or synthesized mouse events.
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView { std::ptr::null_mut() }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_focus(&self) -> Bool { Bool::NO }

        #[unsafe(method(ashellRdpVisibility:))]
        fn visibility(&self, _note: &AnyObject) {
            if self.window().as_deref().is_none_or(|w| !usable(w)) {
                self.invalidate();
            }
        }

        #[unsafe(method(ashellRdpHide:))]
        fn obscured(&self, _note: &AnyObject) { self.invalidate(); }
    }
);

impl AShellRdpMetalView {
    fn create(mtm: MainThreadMarker, frame: NSRect, token: u64) -> Option<Retained<Self>> {
        let view = Self::alloc(mtm).set_ivars(ChildState {
            invalid: Cell::new(false),
            token,
        });
        // SAFETY: allocated NSView subclass on its owning thread.
        unsafe { msg_send![super(view),initWithFrame:frame] }
    }

    fn invalidate(&self) {
        if !self.ivars().invalid.replace(true) {
            self.setHidden(true);
            super::unix::obscured(self.ivars().token);
        }
    }
}

struct Identity {
    key: WindowKey,
    window: Retained<NSWindow>,
    web: Retained<NSView>,
}

struct Pane {
    key: WindowKey,
    view: Retained<AShellRdpMetalView>,
    layer: Retained<CAMetalLayer>,
    place: Placement,
    probe: bool,
    // Keep the entire parent chain alive through window destruction.
    _parent: Retained<NSView>,
    window: Retained<NSWindow>,
}
impl Drop for Pane {
    fn drop(&mut self) {
        self.view.setHidden(true);
        // SAFETY: registered only on this thread, with this exact observer.
        unsafe {
            let _: () =
                msg_send![&*NSNotificationCenter::defaultCenter(),removeObserver:&*self.view];
            self.view.removeFromSuperview();
        }
    }
}

thread_local! {
    static WINDOWS: RefCell<HashMap<String, Identity>> = RefCell::default();
    static NEXT: Cell<u64> = const { Cell::new(1) };
    // Only release() may drop a pane. If the event loop has already exited,
    // TLS destruction must not free a layer still owned by a blocked driver.
    static PANES: RefCell<HashMap<u64, ManuallyDrop<Pane>>> = RefCell::default();
}

fn usable(window: &NSWindow) -> bool {
    // NSWindowOcclusionStateVisible. Tauri has no macOS occlusion event.
    let flags: usize = unsafe { msg_send![window, occlusionState] };
    window.isVisible() && !window.isMiniaturized() && flags & (1 << 1) != 0
}

pub(super) fn window(label: &str, destroy: bool) -> Option<WindowKey> {
    MainThreadMarker::new()?;
    WINDOWS.with(|cell| {
        if destroy {
            return cell.try_borrow_mut().ok()?.remove(label).map(|i| i.key);
        }
        Some(cell.try_borrow().ok()?.get(label)?.key)
    })
}
pub(super) fn visible(key: WindowKey) -> bool {
    WINDOWS.with(|cell| {
        cell.try_borrow()
            .is_ok_and(|windows| windows.values().any(|i| i.key == key && usable(&i.window)))
    })
}

// A move within one display carries the sibling automatically. A move
// across displays can precede Tauri's ScaleFactorChanged event.
pub(super) fn scale_changed(key: WindowKey) -> bool {
    PANES.with(|cell| {
        cell.try_borrow().map_or(true, |panes| {
            panes.values().any(|pane| {
                pane.key == key
                    && !pane.probe
                    && !pane.view.isHidden()
                    && pane.window.backingScaleFactor() != pane.place.scale
            })
        })
    })
}
pub(super) fn hide(token: u64) {
    PANES.with(|cell| {
        if let Ok(panes) = cell.try_borrow() {
            if let Some(p) = panes.get(&token) {
                p.view.setHidden(true)
            }
        }
    })
}
pub(super) fn release(token: u64) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let pane = PANES.with(|cell| cell.borrow_mut().remove(&token));
    if let Some(pane) = pane {
        drop(ManuallyDrop::into_inner(pane))
    }
}

pub(super) struct Target {
    pub key: WindowKey,
    mtm: MainThreadMarker,
    web: Retained<NSView>,
    window: Retained<NSWindow>,
}
impl Target {
    pub fn read(view: &PlatformWebview, label: &str, win: &tauri::WebviewWindow) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let owner = win.ns_window().ok()? as usize;
        if owner == 0 || view.ns_window() as usize != owner {
            return None;
        }
        // SAFETY: Tauri's with_webview supplies a live WKWebView on the
        // AppKit thread. Never cast a number from a command or a session.
        let web = unsafe { Retained::retain(view.inner().cast::<NSView>()) }?;
        let window = web.window()?;
        if Retained::as_ptr(&window) as usize != owner {
            return None;
        }
        let url: Option<Retained<NSURL>> = unsafe { msg_send![&*web, URL] };
        let url = tauri::Url::parse(&url?.absoluteString()?.to_string()).ok()?;
        if !super::trusted_source(label, &url) {
            return None;
        }
        let key = WINDOWS.with(|cell| {
            let mut windows = cell.try_borrow_mut().ok()?;
            if let Some(old) = windows.get(label) {
                return (old.key.owner == owner
                    && Retained::as_ptr(&old.web) == Retained::as_ptr(&web))
                .then_some(old.key);
            }
            let serial = NEXT.with(|next| {
                let id = next.get();
                next.set(id.checked_add(1)?);
                Some(id)
            })?;
            let key = WindowKey { owner, serial };
            windows.insert(
                label.to_owned(),
                Identity {
                    key,
                    web: web.clone(),
                    window: window.clone(),
                },
            );
            Some(key)
        })?;
        Some(Self {
            key,
            mtm,
            web,
            window,
        })
    }

    pub fn focused(&self) -> bool {
        self.window.isKeyWindow()
    }

    fn metrics(&self) -> Option<([f64; 4], f64, f64, bool)> {
        if !usable(&self.window) || self.web.isHiddenOrHasHiddenAncestor() {
            return None;
        }
        let b = self.web.bounds();
        let scale = self.window.backingScaleFactor();
        // Unsupported zoom APIs or a separate magnification transform cannot
        // safely be approximated with the display scale.
        if !self.web.respondsToSelector(sel!(pageZoom))
            || !self.web.respondsToSelector(sel!(magnification))
        {
            return None;
        }
        let zoom: f64 = unsafe { msg_send![&*self.web, pageZoom] };
        let magnification: f64 = unsafe { msg_send![&*self.web, magnification] };
        if magnification != 1.0 {
            return None;
        }
        Some((
            [b.origin.x, b.origin.y, b.size.width, b.size.height],
            scale,
            zoom,
            self.web.isFlipped(),
        ))
    }

    pub fn placement(&self, css: [f64; 4]) -> Option<Placement> {
        let (bounds, scale, zoom, flipped) = self.metrics()?;
        let place = Placement::physical(css, bounds, scale, zoom, flipped)?;
        self.frame(place)?;
        Some(place)
    }

    fn frame(&self, place: Placement) -> Option<(Retained<NSView>, NSRect)> {
        if self.metrics()? != (place.bounds, place.scale, place.zoom, place.flipped) {
            return None;
        }
        let parent = self.web.superview()?;
        // Wry installs the WKWebView directly in its content view. Refuse
        // nested or reparented views with unknown sibling clipping rules.
        let content = self.window.contentView()?;
        if !std::ptr::eq(&*parent, &*content) {
            return None;
        }
        let [x, y, w, h] = place.points();
        let rect = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let clip = self.web.visibleRect();
        if !contained(
            [x, y, w, h],
            [
                clip.origin.x,
                clip.origin.y,
                clip.size.width,
                clip.size.height,
            ],
        ) {
            return None;
        }
        // AppKit changes coordinate systems (including the parent's flip),
        // never multiply the physical rectangle by the backing scale again.
        let frame: NSRect = unsafe { msg_send![&*self.web,convertRect:rect toView:&*parent] };
        let pixels: NSRect = unsafe { msg_send![&*parent,convertRectToBacking:frame] };
        if pixels.size.width != place.rect.width as f64
            || pixels.size.height != place.rect.height as f64
            || pixels.origin.x.fract() != 0.
            || pixels.origin.y.fract() != 0.
        {
            return None;
        }
        Some((parent, frame))
    }

    pub fn bind(
        &self,
        token: u64,
        place: Placement,
        factory: &SurfaceFactory,
        probe: bool,
    ) -> Option<BoundSurface> {
        let (parent, frame) = self.frame(place)?;
        let view = AShellRdpMetalView::create(self.mtm, frame, token)?;
        view.setHidden(true);
        // SAFETY: use layer-hosting mode (layer first, then wantsLayer).
        // Only this private child gets a layer, and only wgpu configures it.
        let layer: Retained<CAMetalLayer> = unsafe { msg_send![CAMetalLayer::class(), new] };
        let pane = Pane {
            key: self.key,
            view,
            layer,
            place,
            probe,
            _parent: parent.clone(),
            window: self.window.clone(),
        };
        unsafe {
            let _: () = msg_send![&*pane.layer,setContentsScale:place.scale];
            let _: () = msg_send![&*pane.layer,setMasksToBounds:true];
            let _: () = msg_send![&*pane.view,setLayer:&*pane.layer];
            let _: () = msg_send![&*pane.view,setWantsLayer:true];
            parent.addSubview(&pane.view);
            let center = NSNotificationCenter::defaultCenter();
            for (name, action) in [
                (
                    "NSWindowDidChangeOcclusionStateNotification",
                    sel!(ashellRdpVisibility:),
                ),
                ("NSWindowWillMiniaturizeNotification", sel!(ashellRdpHide:)),
                ("NSWindowWillCloseNotification", sel!(ashellRdpHide:)),
            ] {
                let name = NSString::from_str(name);
                let _: () = msg_send![&*center,addObserver:&*pane.view selector:action name:&*name object:&*self.window];
            }
        }
        if !pane.attached(self, &parent, frame) {
            return None;
        }
        let ptr = NonNull::from(&*pane.layer).cast();
        PANES.with(|cell| {
            let mut panes = cell.try_borrow_mut().ok()?;
            if panes.contains_key(&token) {
                return None;
            }
            // SAFETY: the map pins this unique layer until the worker drops
            // the bound surface, open future, or Screen. No UI reconfiguration.
            let surface = unsafe { factory.bind_metal(ptr) }.ok()?;
            panes.insert(token, ManuallyDrop::new(pane));
            Some(surface)
        })
    }

    pub fn valid(&self, token: u64, place: Placement) -> bool {
        let Some((parent, frame)) = self.frame(place) else {
            return false;
        };
        PANES.with(|cell| {
            let Ok(panes) = cell.try_borrow() else {
                return false;
            };
            let Some(pane) = panes.get(&token) else {
                return false;
            };
            pane.place == place
                && pane.attached(self, &parent, frame)
                && (pane.probe
                    || !panes.iter().any(|(&id, p)| {
                        id != token
                            && p.key == self.key
                            && !p.view.isHidden()
                            && place.overlaps(p.place)
                    }))
        })
    }
    pub fn shown(&self, token: u64) -> bool {
        PANES.with(|cell| {
            cell.try_borrow().is_ok_and(|panes| {
                panes.get(&token).is_some_and(|p| {
                    p.key == self.key
                        && !p.probe
                        && !p.view.ivars().invalid.get()
                        && !p.view.isHiddenOrHasHiddenAncestor()
                })
            })
        })
    }

    pub fn show(&self, token: u64, place: Placement) -> bool {
        if !self.valid(token, place) {
            return false;
        }
        PANES.with(|cell| {
            let Ok(panes) = cell.try_borrow() else {
                return false;
            };
            let Some(pane) = panes.get(&token) else {
                return false;
            };
            if pane.probe {
                return false;
            }
            pane.view.setHidden(false);
            !pane.view.isHiddenOrHasHiddenAncestor()
        })
    }
}

impl Pane {
    fn attached(&self, target: &Target, parent: &NSView, frame: NSRect) -> bool {
        let actual: *mut CAMetalLayer = unsafe { msg_send![&*self.view, layer] };
        self.key == target.key
            && !self.view.ivars().invalid.get()
            && actual.cast_const() == Retained::as_ptr(&self.layer)
            && self.view.frame() == frame
            && self
                .view
                .superview()
                .is_some_and(|p| std::ptr::eq(&*p, parent))
            && self
                .view
                .window()
                .is_some_and(|w| std::ptr::eq(&*w, &*target.window))
    }
}

pub(crate) fn contained([x, y, w, h]: [f64; 4], [a, b, c, d]: [f64; 4]) -> bool {
    [x, y, w, h, a, b, c, d].into_iter().all(f64::is_finite)
        && w > 0.
        && h > 0.
        && x >= a
        && y >= b
        && x + w <= a + c
        && y + h <= b + d
}
