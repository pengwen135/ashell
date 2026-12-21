//! Model checks only. No graphics stack, desktop, helper or clock sleeps.
use super::*;
use native::{
    unix::{enabled, Pinned, Placement, Recovery, Route},
    WindowKey,
};

#[test]
fn unix_opt_in_and_rounded_appkit_coordinates() {
    assert!(!enabled(None, None));
    assert!(!enabled(Some("yes"), Some("1")));
    assert!(!enabled(Some("1"), Some("0")));
    assert!(enabled(Some("1"), None));
    let bounds = [5., 7., 800., 600.];
    let css = [2., 4., 100., 80.];
    let flipped = Placement::physical(css, bounds, 2., 1.25, true).unwrap();
    assert_eq!(flipped.points(), [7.5, 12., 125., 100.]);
    assert_eq!((flipped.rect.width, flipped.rect.height), (250, 200));
    let normal = Placement::physical(css, bounds, 2., 1.25, false).unwrap();
    assert_eq!(normal.points(), [7.5, 502., 125., 100.]);
    let adjacent = Placement::physical([102., 4., 100., 80.], bounds, 2., 1.25, true).unwrap();
    assert!(!flipped.overlaps(adjacent));
    assert!(flipped.overlaps(flipped));
    for scale in [f64::NAN, 0., -1., f64::INFINITY] {
        assert!(Placement::physical(css, bounds, scale, 1., false).is_none());
    }
    assert!(Placement::physical([700., 0., 101., 50.], bounds, 2., 1., true).is_none());
    assert!(Placement::physical(css, bounds, 2., f64::NAN, false).is_none());
}

#[test]
fn unix_delayed_open_is_tied_to_actual_socket_window_and_revision() {
    let key = WindowKey {
        owner: 12,
        serial: 4,
    };
    let route = Route {
        key,
        socket: "socket".into(),
        label: "main".into(),
        view: "inline".into(),
        generation: 1,
        source: (800, 600),
    };
    let (tx, _rx) = mpsc::channel(2);
    let mut state = State {
        view: Some(View {
            id: "inline".into(),
            key: "socket".into(),
            tx,
            cursor: Default::default(),
        }),
        size: Some(route.source),
        started: true,
        ..Default::default()
    };
    assert!(state.reserve(key, "main", "inline", 1, 1));
    assert!(route.pending(&state, 1));
    let detach = state.capture_detach("main", "inline", 1).unwrap();
    assert!(state.reserve(key, "main", "inline", 1, 2));
    assert!(!route.pending(&state, 1));
    assert!(!state.can_detach(key, "main", "inline", &detach));
    let other = WindowKey { serial: 5, ..key };
    assert!(!state.reserve(other, "main", "inline", 1, 3));
    let (frames, _frames) = mpsc::channel(1);
    state.native = Some(native::Binding {
        window: key,
        id: 1,
        frames,
    });
    state.layout_pending = None;
    assert!(route.bound(&state, 1));
    assert!(!Route {
        key: other,
        ..route.clone()
    }
    .bound(&state, 1));
    assert!(!route.bound(&state, 2));
    state.view.as_mut().unwrap().key = "replacement".into();
    assert!(!route.bound(&state, 1));
    state.view.as_mut().unwrap().key = "socket".into();
    state.authority.generation = 2;
    assert!(!route.bound(&state, 1));
    state.authority.generation = 1;
    state.guest = true;
    assert!(!route.bound(&state, 1));
    let view = "d2fdfc01-788a-4633-88e5-91c460acf567".to_string();
    let guest = Route {
        view: view.clone(),
        label: format!("ashell-rdp-{view}"),
        ..route.clone()
    };
    state.view.as_mut().unwrap().id = view.clone();
    assert!(!guest.bound(&state, 1));
    state.native_guest = Some(view);
    assert!(guest.bound(&state, 1));
    let mut ticket = Ticket::new(None, 1);
    ticket.handover = true;
    state.ticket = Some(ticket);
    assert!(!guest.bound(&state, 1));
    state.ticket = None;
    state.revoked = true;
    assert!(!guest.bound(&state, 1));
}

#[test]
fn unix_closed_receiver_and_failed_open_drop_gpu_before_ui_pin() {
    struct Trace(&'static str, Arc<Mutex<Vec<&'static str>>>);
    impl Drop for Trace {
        fn drop(&mut self) {
            self.1.lock().unwrap().push(self.0);
        }
    }
    for success in [false, true] {
        let order = Arc::new(Mutex::new(Vec::new()));
        let bound = Pinned {
            gpu: Trace("surface", order.clone()),
            pin: Trace("view", order.clone()),
        };
        let opened = bound.map(|surface| {
            drop(surface);
            success.then(|| Trace("screen", order.clone()))
        });
        let (tx, rx) = tokio::sync::oneshot::channel();
        drop(rx);
        drop(tx.send(opened));
        let expected = if success {
            vec!["surface", "screen", "view"]
        } else {
            vec!["surface", "view"]
        };
        assert_eq!(*order.lock().unwrap(), expected);
    }
}

#[test]
fn unix_one_rebuild_per_cooldown_then_canvas() {
    let now = Instant::now();
    let mut recovery = Recovery::default();
    assert!(recovery.attempt(now));
    assert!(!recovery.attempt(now + Duration::from_secs(1)));
    assert!(!recovery.attempt(now + Duration::from_secs(29)));
    assert!(recovery.attempt(now + Duration::from_secs(30)));
}
