//! GTK owns the X connection used for child management. Vulkan gets a
//! separate connection to the same local server, so parking a child never
//! has to acquire a display lock held by a stalled WSI call.
use super::super::geometry::Rect;
use gtk::{gdk, prelude::*};
use std::{
    ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CStr},
    ptr::{self, NonNull},
};

type Display = *mut c_void;
type Xid = c_ulong;
#[repr(C)]
struct ShapeRect {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}
const INPUT: c_int = 2;
const VISIBILITY: c_int = 15;
const VISIBILITY_MASK: c_long = 1 << 16;

// Xlib.h, LP64 Linux only. No client-side XIDs or visual pointers.
#[repr(C)]
struct Attributes {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border: c_int,
    depth: c_int,
    visual: *mut c_void,
    root: Xid,
    class: c_int,
    bit_gravity: c_int,
    win_gravity: c_int,
    backing_store: c_int,
    backing_planes: c_ulong,
    backing_pixel: c_ulong,
    save_under: c_int,
    colormap: Xid,
    map_installed: c_int,
    map_state: c_int,
    all_events: c_long,
    your_events: c_long,
    do_not_propagate: c_long,
    override_redirect: c_int,
    screen: *mut c_void,
}

#[repr(C)]
struct Visibility {
    kind: c_int,
    serial: c_ulong,
    synthetic: c_int,
    display: Display,
    window: Xid,
    state: c_int,
}

#[link(name = "X11")]
unsafe extern "C" {
    fn XInitThreads() -> c_int;
    fn XOpenDisplay(name: *const c_char) -> Display;
    fn XCloseDisplay(d: Display) -> c_int;
    fn XDisplayString(d: Display) -> *const c_char;
    fn XConnectionNumber(d: Display) -> c_int;
    fn XScreenCount(d: Display) -> c_int;
    fn XScreenOfDisplay(d: Display, screen: c_int) -> *mut c_void;
    fn XRootWindow(d: Display, screen: c_int) -> Xid;
    fn XGetWindowAttributes(d: Display, window: Xid, a: *mut Attributes) -> c_int;
    fn XVisualIDFromVisual(visual: *mut c_void) -> Xid;
    fn XCreateSimpleWindow(
        d: Display,
        parent: Xid,
        x: c_int,
        y: c_int,
        w: c_uint,
        h: c_uint,
        border: c_uint,
        edge: c_ulong,
        background: c_ulong,
    ) -> Xid;
    fn XDestroyWindow(d: Display, window: Xid) -> c_int;
    fn XSelectInput(d: Display, window: Xid, mask: c_long) -> c_int;
    fn XMapWindow(d: Display, window: Xid) -> c_int;
    fn XUnmapWindow(d: Display, window: Xid) -> c_int;
    fn XReparentWindow(d: Display, window: Xid, parent: Xid, x: c_int, y: c_int) -> c_int;
    fn XQueryTree(
        d: Display,
        window: Xid,
        root: *mut Xid,
        parent: *mut Xid,
        children: *mut *mut Xid,
        n: *mut c_uint,
    ) -> c_int;
    fn XCheckTypedWindowEvent(d: Display, window: Xid, kind: c_int, event: *mut c_long) -> c_int;
    fn XFree(data: *mut c_void) -> c_int;
}

// The X11 backend of GTK 3 already uses Xext. SHAPE 1.0 has no input
// shape and selecting zero X events alone would still intercept clicks.
#[link(name = "Xext")]
unsafe extern "C" {
    fn XShapeQueryExtension(d: Display, event: *mut c_int, error: *mut c_int) -> c_int;
    fn XShapeQueryVersion(d: Display, major: *mut c_int, minor: *mut c_int) -> c_int;
    fn XShapeCombineRectangles(
        d: Display,
        window: Xid,
        kind: c_int,
        x: c_int,
        y: c_int,
        rects: *mut c_void,
        count: c_int,
        op: c_int,
        ordering: c_int,
    );
    fn XShapeGetRectangles(
        d: Display,
        window: Xid,
        kind: c_int,
        count: *mut c_int,
        ordering: *mut c_int,
    ) -> *mut c_void;
}

pub(super) fn init_threads() -> bool {
    // SAFETY: called only from the first operation in the desktop entry.
    unsafe { XInitThreads() != 0 }
}

pub(crate) fn local_display(name: &[u8]) -> bool {
    let Some(number) = name.strip_prefix(b":") else {
        return false;
    };
    let mut parts = number.split(|&b| b == b'.');
    let digits = |s: &[u8]| !s.is_empty() && s.iter().all(u8::is_ascii_digit);
    parts.next().is_some_and(digits) && parts.next().is_none_or(digits) && parts.next().is_none()
}

pub(crate) fn transparent(version: (i32, i32), rectangles: i32, events: c_long) -> bool {
    version >= (1, 1) && rectangles == 0 && events == VISIBILITY_MASK
}

pub(crate) fn paired(root: Xid, parent: Xid, child: Xid, actual: (Xid, Xid)) -> bool {
    root != 0
        && parent != 0
        && child != 0
        && parent != root
        && child != parent
        && child != root
        && u32::try_from(child).is_ok()
        && actual == (root, parent)
}

// Both connections must actually terminate at the same local X server.
// Equal root numbers alone are not unique across different servers.
fn server(d: Display) -> Option<libc::pid_t> {
    unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
        let ok = libc::getsockopt(
            XConnectionNumber(d),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            ptr::addr_of_mut!(cred).cast(),
            &mut len,
        );
        (ok == 0 && len as usize == std::mem::size_of_val(&cred) && cred.pid > 0)
            .then_some(cred.pid)
    }
}

#[derive(Clone)]
pub(super) struct Parent {
    display: gdk::Display,
    raw: Display,
    screen: i32,
    root: Xid,
    id: Xid,
    size: (i32, i32),
}

impl Parent {
    pub(super) fn read(window: &gdk::Window, size: (i32, i32)) -> Option<Self> {
        let display = window.display();
        let x11 = display.downcast_ref::<gdkx11::X11Display>()?;
        if display.is_closed() || !window.is_viewable() || window.is_destroyed() {
            return None;
        }
        // SAFETY: only a realized GTK toplevel on the live X11 display.
        unsafe {
            let gdk_screen = gdk::ffi::gdk_window_get_screen(window.as_ptr());
            if gdk_screen.is_null()
                || gdk::ffi::gdk_window_has_native(window.as_ptr()) == 0
                || gdk::ffi::gdk_screen_get_display(gdk_screen) != display.as_ptr()
            {
                return None;
            }
            let raw = gdkx11::ffi::gdk_x11_display_get_xdisplay(x11.as_ptr()).cast::<c_void>();
            let id = gdkx11::ffi::gdk_x11_window_get_xid(window.as_ptr().cast());
            let screen = gdk::ffi::gdk_screen_get_number(gdk_screen);
            if raw.is_null() || id == 0 || screen < 0 || screen >= XScreenCount(raw) {
                return None;
            }
            let root = XRootWindow(raw, screen);
            let parent = Self {
                display,
                raw,
                screen,
                root,
                id,
                size,
            };
            parent.checked(|| {
                let a = parent.attributes(id)?;
                (root != 0 && root != id && a.map_state == 2 && size == (a.width, a.height))
                    .then_some(())
            })?;
            Some(parent)
        }
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        self.display == other.display
            && self.raw == other.raw
            && self.screen == other.screen
            && self.root == other.root
            && self.id == other.id
            && self.size == other.size
    }

    // Use GDK's scoped, display-specific trap. Never install an application
    // error handler. Pop synchronizes the requests before GTK can destroy
    // the parent or the worker can use a just-created window.
    fn checked<T>(&self, op: impl FnOnce() -> Option<T>) -> Option<T> {
        if self.display.is_closed() {
            return None;
        }
        unsafe {
            gdkx11::ffi::gdk_x11_display_error_trap_push(self.display.as_ptr().cast());
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(op));
            let error = gdkx11::ffi::gdk_x11_display_error_trap_pop(self.display.as_ptr().cast());
            if error != 0 {
                return None;
            }
            result.ok().flatten()
        }
    }

    fn attributes(&self, id: Xid) -> Option<Attributes> {
        unsafe {
            // XWindowAttributes consists exclusively of C integers and
            // raw pointers. Only use returned fields on Success.
            let mut a: Attributes = std::mem::zeroed();
            (XGetWindowAttributes(self.raw, id, &mut a) != 0
                && a.class == 1
                && a.root == self.root
                && a.screen == XScreenOfDisplay(self.raw, self.screen)
                && !a.visual.is_null()
                && matches!(a.depth, 24 | 32))
            .then_some(a)
        }
    }

    fn input_contains(&self, rect: Rect) -> bool {
        // An empty child input shape must expose WebKit, never a hole
        // in the GTK toplevel leading through to another application.
        unsafe {
            let (mut count, mut ordering) = (-1, 0);
            let list = XShapeGetRectangles(self.raw, self.id, INPUT, &mut count, &mut ordering);
            if list.is_null() {
                return false;
            }
            let covered = (1..=4096).contains(&count)
                && std::slice::from_raw_parts(list.cast::<ShapeRect>(), count as usize)
                    .iter()
                    .any(|r| {
                        super::contains(
                            [rect.x, rect.y, rect.width as i32, rect.height as i32],
                            [r.x.into(), r.y.into(), r.width.into(), r.height.into()],
                        )
                    });
            XFree(list);
            covered
        }
    }

    pub(super) fn create(&self, rect: Rect) -> Option<Child> {
        let d = self.raw;
        let peer = server(d)?;
        let mut version = (0, 0);
        self.checked(|| unsafe {
            let (mut event, mut error) = (0, 0);
            (XShapeQueryExtension(d, &mut event, &mut error) != 0
                && XShapeQueryVersion(d, &mut version.0, &mut version.1) != 0
                && version >= (1, 1))
                .then_some(())
        })?;
        let mut child = Child {
            parent: self.clone(),
            rect,
            version,
            parking: 0,
            id: 0,
            wsi: ptr::null_mut(),
        };
        // Create both windows unmapped. The private parking parent is
        // never mapped, including during a slow open or a failed recovery.
        self.checked(|| unsafe {
            child.parking = XCreateSimpleWindow(d, self.root, 0, 0, 1, 1, 0, 0, 0);
            child.id =
                XCreateSimpleWindow(d, self.id, rect.x, rect.y, rect.width, rect.height, 0, 0, 0);
            if child.id == 0 || child.parking == 0 {
                return None;
            }
            XShapeCombineRectangles(d, child.id, INPUT, 0, 0, ptr::null_mut(), 0, 0, 0);
            XSelectInput(d, child.id, VISIBILITY_MASK);
            Some(())
        })?;
        child.inspect(false)?;
        // Exercise parking while there is still no surface. In particular
        // reject servers that disallow reparenting across these visuals.
        child.park()?;
        self.checked(|| unsafe {
            XReparentWindow(d, child.id, self.id, rect.x, rect.y);
            Some(())
        })?;
        child.inspect(false)?;
        unsafe {
            let name = XDisplayString(d);
            if name.is_null() || !local_display(CStr::from_ptr(name).to_bytes()) {
                return None;
            }
            child.wsi = XOpenDisplay(name);
            if child.wsi.is_null()
                || server(child.wsi) != Some(peer)
                || self.screen >= XScreenCount(child.wsi)
                || XRootWindow(child.wsi, self.screen) != self.root
            {
                return None;
            }
        }
        Some(child)
    }
}

pub(super) struct Child {
    parent: Parent,
    rect: Rect,
    version: (i32, i32),
    parking: Xid,
    id: Xid,
    wsi: Display,
}

impl Child {
    pub(super) fn bind(
        &self,
        factory: &rdp_renderer::SurfaceFactory,
    ) -> Option<rdp_renderer::BoundSurface> {
        let visual = self.inspect(false)?;
        let mut handle = rdp_renderer::XlibWindowHandle::new(self.id);
        handle.visual_id = visual;
        let display =
            rdp_renderer::XlibDisplayHandle::new(Some(NonNull::new(self.wsi)?), self.parent.screen);
        // SAFETY: WSI uses the same local server and screen, with a unique
        // child synchronized above. The UI pin outlives Surface and Screen.
        unsafe { factory.bind_xlib(display, handle) }.ok()
    }

    fn under(&self, parent: Xid) -> bool {
        let (mut root, mut actual, mut list, mut n) = (0, 0, ptr::null_mut(), 0);
        unsafe {
            let ok = XQueryTree(
                self.parent.raw,
                self.id,
                &mut root,
                &mut actual,
                &mut list,
                &mut n,
            );
            if !list.is_null() {
                XFree(list.cast());
            }
            ok != 0 && n == 0 && paired(self.parent.root, parent, self.id, (root, actual))
        }
    }

    fn inspect(&self, shown: bool) -> Option<Xid> {
        let p = &self.parent;
        p.checked(|| unsafe {
            let a = p.attributes(self.id)?;
            if !self.under(p.id)
                || !p.input_contains(self.rect)
                || a.border != 0
                || (a.x, a.y) != (self.rect.x, self.rect.y)
                || (a.width as u32, a.height as u32) != (self.rect.width, self.rect.height)
                || a.map_state != if shown { 2 } else { 0 }
            {
                return None;
            }
            let (mut count, mut ordering) = (-1, 0);
            let list = XShapeGetRectangles(p.raw, self.id, INPUT, &mut count, &mut ordering);
            if !list.is_null() {
                XFree(list);
            }
            transparent(self.version, count, a.your_events).then(|| XVisualIDFromVisual(a.visual))
        })
    }

    pub(super) fn matches(&self, parent: &Parent, rect: Rect, shown: bool) -> bool {
        self.parent.same(parent) && self.rect == rect && self.inspect(shown).is_some()
    }

    pub(super) fn show(&self) -> bool {
        let p = &self.parent;
        let mapped = p
            .checked(|| unsafe {
                XMapWindow(p.raw, self.id);
                Some(())
            })
            .is_some()
            && self.inspect(true).is_some();
        if !mapped {
            self.hide();
            return false;
        }
        // VisibilityNotify is generated on transition to viewable. Require
        // positive evidence before the first present, then observe changes.
        let mut event = [0 as c_long; 24];
        let mut clear = false;
        unsafe {
            for _ in 0..32 {
                if XCheckTypedWindowEvent(p.raw, self.id, VISIBILITY, event.as_mut_ptr()) == 0 {
                    if !clear {
                        self.hide();
                    }
                    return clear;
                }
                let v = &*event.as_ptr().cast::<Visibility>();
                clear = v.synthetic == 0 && v.state == 0;
            }
        }
        self.hide();
        false
    }

    pub(super) unsafe fn obscured(&self, event: *const c_void) -> bool {
        // The GDK filter only passes actual XEvents on this display.
        unsafe {
            if event.is_null() || *event.cast::<c_int>() != VISIBILITY {
                return false;
            }
            let v = &*event.cast::<Visibility>();
            v.display == self.parent.raw && v.window == self.id && v.state != 0
        }
    }

    pub(super) fn hide(&self) {
        let _ = self.parent.checked(|| unsafe {
            XUnmapWindow(self.parent.raw, self.id);
            Some(())
        });
    }

    pub(super) fn park(&self) -> Option<()> {
        let p = &self.parent;
        p.checked(|| unsafe {
            XUnmapWindow(p.raw, self.id);
            XReparentWindow(p.raw, self.id, self.parking, 0, 0);
            self.under(self.parking).then_some(())
        })
    }

    pub(super) fn quarantine(&self) {
        if self.park().is_some() {
            return;
        }
        // If the private parent was lost, never leave a live Vulkan
        // drawable below a GTK XID which is about to be destroyed.
        let p = &self.parent;
        let _ = p.checked(|| unsafe {
            XUnmapWindow(p.raw, self.id);
            XReparentWindow(p.raw, self.id, p.root, 0, 0);
            Some(())
        });
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // Only on GTK's thread, after the worker relinquished its pin.
        let _ = self.parent.checked(|| unsafe {
            if self.id != 0 {
                XDestroyWindow(self.parent.raw, self.id);
            }
            if self.parking != 0 {
                XDestroyWindow(self.parent.raw, self.parking);
            }
            Some(())
        });
        if !self.wsi.is_null() {
            unsafe {
                XCloseDisplay(self.wsi);
            }
        }
    }
}
