//! No GTK initialization, X server, device, user windows or credentials.
use super::*;
use native::{
    linux::{
        contains, device_rect, on_x11,
        x11::{local_display, paired, transparent},
        Lifecycle,
    },
    unix::{Placement, Route},
    WindowKey,
};
use std::sync::atomic::{AtomicBool, Ordering};

#[tokio::test]
async fn linux_vulkan_needs_registered_gtk_and_early_thread_preparation() {
    assert_eq!(native::linux::BACKEND, "Vulkan");
    let _: fn() = native::prepare_x11;
    let _: fn(&tauri::WebviewWindow) = native::register;
    let _: fn(&str, &tauri::WindowEvent) = native::window_event;
    assert!(!native::available().await);
}

#[test]
fn linux_x11_rejects_remote_displays_misparenting_and_nonempty_input() {
    for ok in [":0", ":7.1", ":120"] {
        assert!(local_display(ok.as_bytes()));
    }
    for name in [
        "wayland-0",
        "localhost:0",
        ":",
        ":.0",
        ":0.",
        ":2.0.0",
        ":1/a",
    ] {
        assert!(!local_display(name.as_bytes()));
    }
    assert!(paired(1, 2, 3, (1, 2)));
    assert!(!paired(1, 2, 3, (1, 4)));
    assert!(!paired(1, 2, 3, (9, 2)));
    for invalid in [0, 1, 2, u64::from(u32::MAX) + 1] {
        assert!(!paired(1, 2, invalid, (1, 2)));
    }
    assert!(transparent((1, 1), 0, 1 << 16));
    assert!(!transparent((1, 0), 0, 1 << 16));
    assert!(!transparent((1, 1), -1, 1 << 16));
    assert!(!transparent((1, 1), 1, 1 << 16));
    assert!(!transparent((1, 1), 0, (1 << 16) | 4));
}

#[test]
fn linux_wayland_does_not_inherit_xwayland_or_early_xlib_success() {
    // DISPLAY can point at XWayland even when GTK actually chose Wayland.
    assert!(local_display(b":0"));
    assert!(on_x11(true, true, || Some(((), false))).is_none());
    assert!(on_x11::<()>(false, true, || panic!("late XInitThreads")).is_none());
    assert!(on_x11::<()>(true, false, || panic!("off-thread GTK")).is_none());
    assert_eq!(on_x11(true, true, || Some((42, true))), Some(42));
}

#[test]
fn linux_gtk_offset_is_not_page_zoomed_and_adjacent_panes_share_one_edge() {
    let gtk = [12., 31., 800., 600.];
    let at = |x| Placement::physical([x, 4., 101., 200.], gtk, 2., 1.25, true).unwrap();
    let a = at(3.);
    let b = at(104.);
    let first = device_rect(a).unwrap();
    let second = device_rect(b).unwrap();
    assert_eq!(
        (first.x, first.y, first.width, first.height),
        (32, 72, 252, 500)
    );
    assert_eq!(first.x + first.width as i32, second.x);
    assert!(!a.overlaps(b));
    assert!(a.overlaps(at(103.)));
    assert!(Placement::physical([600., 0., 41., 200.], gtk, 2., 1.25, true).is_none());
    for x in [-1., 0.25, 16384.] {
        assert!(device_rect(Placement {
            bounds: [x, 0., 800., 600.],
            ..a
        })
        .is_none());
    }
    assert!(contains([12, 31, 800, 600], [0, 0, 812, 631]));
    for clip in [
        [0, 0, 811, 631],
        [13, 0, 812, 631],
        [0, 0, 812, 630],
        [0, 0, 0, 0],
    ] {
        assert!(!contains([12, 31, 800, 600], clip));
    }
    assert!(!contains([i32::MAX, 0, 2, 1], [0, 0, i32::MAX, 1]));
}

#[test]
fn linux_unrealize_stops_submission_before_parking_even_during_open() {
    for shown in [false, true] {
        let live = Arc::new(AtomicBool::new(true));
        let p = Lifecycle::new(live.clone(), false);
        if shown {
            assert!(p.map(|| true));
        }
        assert!(p.retire(|| assert!(!live.load(Ordering::Acquire))));
        assert!(!p.retire(|| panic!("duplicate destroy")));
        assert!(!p.map(|| panic!("late open/fence")));
        p.hide(|| panic!("late hide"));
        assert!(!p.active());
    }
}

#[test]
fn linux_probe_cannot_show_and_refresh_does_not_resurrect_parked_pane() {
    let probe = Lifecycle::new(Arc::new(AtomicBool::new(true)), true);
    assert!(!probe.map(|| panic!("probe must stay hidden")));
    let pane = || Lifecycle::new(Arc::new(AtomicBool::new(true)), false);
    let (a, b) = (pane(), pane());
    assert!(a.map(|| true));
    assert!(a.map(|| panic!("delta must not remap")));
    assert!(b.map(|| true));
    let mut hidden = 0;
    a.hide(|| hidden += 1);
    a.hide(|| hidden += 1);
    assert_eq!(hidden, 1);
    assert!(!a.map(|| false));
    assert!(a.retire(|| {}));
    assert!(!a.map(|| true));
    assert!(b.map(|| panic!("another pane was hidden")));
    b.hide(|| {});
    assert!(b.map(|| true));
}

#[test]
fn linux_delayed_guest_open_and_detach_do_not_follow_a_reused_xid() {
    let view = "d2fdfc01-788a-4633-88e5-91c460acf567";
    let key = WindowKey {
        owner: 12,
        serial: 1,
    };
    let new = WindowKey { serial: 2, ..key };
    let (tx, _rx) = mpsc::channel(1);
    let route = Route {
        key,
        socket: "current".into(),
        label: format!("ashell-rdp-{view}"),
        view: view.into(),
        generation: 1,
        source: (400, 300),
    };
    let mut s = State {
        guest: true,
        started: true,
        size: Some(route.source),
        view: Some(View {
            id: view.into(),
            key: route.socket.clone(),
            tx,
            cursor: Default::default(),
        }),
        ..Default::default()
    };
    assert!(!s.reserve(key, &route.label, view, 1, 1));
    s.native_guest = Some(view.into());
    assert!(s.reserve(key, &route.label, view, 1, 1));
    let old = s.capture_detach(&route.label, view, 1).unwrap();
    assert!(route.pending(&s, 1));
    s.drop_native();
    assert!(s.reserve(new, &route.label, view, 1, 2));
    assert!(!route.pending(&s, 1));
    assert!(!route.pending(&s, 2));
    assert!(!s.can_detach(new, &route.label, view, &old));
    let current = Route { key: new, ..route };
    assert!(current.pending(&s, 2));
    s.view.as_mut().unwrap().key = "reconnected".into();
    assert!(!current.pending(&s, 2));
    s.view.as_mut().unwrap().key = "current".into();
    s.authority.generation += 1;
    assert!(!current.pending(&s, 2));
}
