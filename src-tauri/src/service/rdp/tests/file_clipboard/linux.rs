//! All fixtures are local values. No GTK init, X server, system selection
//! or real file manager is required.
use super::*;
use wire::Atoms;
use x11rb::protocol::xproto::{SelectionNotifyEvent, SELECTION_NOTIFY_EVENT};

fn atoms() -> Atoms {
    Atoms {
        clipboard: 1,
        targets: 2,
        stamp: 3,
        uri: 4,
        gnome: 5,
        kde: 6,
        cut: 7,
        marker: 8,
        clock: 9,
        result: 10,
    }
}
fn version() -> Version {
    Version {
        owner: 5,
        window: 6,
        time: 42,
        phase: Phase::Snapshot,
    }
}

#[test]
fn only_live_local_x11_with_extension_and_exact_screen() {
    for s in [":0", ":10.0", ":1.1", ":65535.3"] {
        let n = s.split_once('.').map_or(0, |(_, n)| n.parse().unwrap());
        assert!(display::local(s, n));
        assert!(!display::local(s, n + 1));
    }
    for s in [
        "",
        ":",
        ":.0",
        ":1.",
        ":0.0.0",
        "wayland-0",
        "host:0",
        "localhost:10.0",
        "tcp/localhost:1",
        "unix/:0",
        ":-1",
        ":0\n",
        ":65536",
    ] {
        assert!(!display::local(s, 0));
    }
    for (open, matched, version) in [
        (false, true, 5),
        (true, false, 5),
        (true, true, 0),
        (true, true, 6),
    ] {
        assert_eq!(
            display::gate(open, matched, version, true),
            Directions::default()
        );
    }
    assert_eq!(
        display::gate(true, true, 1, false),
        Directions {
            to: true,
            from: false
        }
    );
    assert_eq!(
        display::gate(true, true, 5, true),
        Directions {
            to: true,
            from: true
        }
    );
}

#[test]
fn require_exact_claim_event_and_fresh_owner_before_ready() {
    let mut v = version();
    assert!(v.matches(5).is_ok());
    assert!(v.matches(6).is_err());
    assert_eq!(v.claim(&|| Ok(())), Ok(42));
    assert!(v.matches(6).is_err());
    assert!(!v.request(6, 43));
    v.observed(6, 42).unwrap();
    assert!(v.matches(6).is_ok());
    assert!(v.matches(7).is_err());
    assert!(v.request(6, 42) && v.request(6, 0));
    assert!(!v.request(5, 43) && !v.request(6, 41));
    assert!(v.claim(&|| Ok(())).is_err());
    assert!(v.observed(6, 42).is_err());
    assert!(v.observed(0, 0).is_err());
}

#[test]
fn same_xid_replacement_late_clear_and_canceled_claim_fail_closed() {
    for (owner, stamp) in [(5, 42), (5, 43), (0, 42), (6, 42)] {
        assert_eq!(version().observed(owner, stamp), Err(CHANGED));
    }
    let mut v = version();
    assert_eq!(v.claim(&|| Err(CHANGED)), Err(CHANGED));
    assert_eq!(v.phase, Phase::Snapshot);
    assert_eq!(bounded(Instant::now()), Err("expired"));
    for (owner, time) in [(6, 41), (5, 42), (0, 0), (7, 42)] {
        let mut v = version();
        v.claim(&|| Ok(())).unwrap();
        assert_eq!(v.observed(owner, time), Err(CHANGED));
        assert!(v.matches(6).is_err());
    }
    let mut v = version();
    v.time = 0;
    assert!(v.claim(&|| Ok(())).is_err());
    assert!(!newer(0, u32::MAX));
    assert!(newer(1, u32::MAX));
    assert!(!newer(u32::MAX, 1));
    assert!(!newer(2, 2));
}

#[test]
fn property_must_be_written_exactly_once_before_notify() {
    use x11rb::protocol::xproto::{Property, PropertyNotifyEvent, PROPERTY_NOTIFY_EVENT};
    let e = PropertyNotifyEvent {
        response_type: PROPERTY_NOTIFY_EVENT,
        sequence: 15,
        window: 4,
        atom: 7,
        time: 42,
        state: Property::NEW_VALUE,
    };
    assert_eq!(wire::Conversion::default().consume(), Err(CHANGED));
    for bad in [
        PropertyNotifyEvent { window: 5, ..e },
        PropertyNotifyEvent { atom: 8, ..e },
        PropertyNotifyEvent { time: 41, ..e },
        PropertyNotifyEvent {
            state: Property::DELETE,
            ..e
        },
        PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT | 0x80,
            ..e
        },
    ] {
        assert_eq!(
            wire::Conversion::default().written(&bad, 4, 7, 42),
            Err(CHANGED)
        );
    }
    let mut conversion = wire::Conversion::default();
    conversion.written(&e, 4, 7, 42).unwrap();
    assert!(conversion.consume().is_ok());
    let mut duplicate = wire::Conversion::default();
    duplicate.written(&e, 4, 7, 42).unwrap();
    assert_eq!(duplicate.written(&e, 4, 7, 42), Err(CHANGED));
}

#[test]
fn reject_stale_conversion_and_incomplete_properties() {
    let a = atoms();
    let reply = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT | 0x80,
        sequence: 5,
        time: 42,
        requestor: 13,
        selection: a.clipboard,
        target: a.uri,
        property: a.result,
    };
    assert!(a.valid_reply(&reply, 13, a.uri, 42));
    for e in [
        SelectionNotifyEvent { time: 41, ..reply },
        SelectionNotifyEvent {
            requestor: 14,
            ..reply
        },
        SelectionNotifyEvent {
            property: 0,
            ..reply
        },
        SelectionNotifyEvent {
            property: a.clock,
            ..reply
        },
        SelectionNotifyEvent {
            selection: 0,
            ..reply
        },
        SelectionNotifyEvent {
            target: a.gnome,
            ..reply
        },
    ] {
        assert!(!a.valid_reply(&e, 13, a.uri, 42));
    }
    assert!(wire::complete(8, a.uri, a.uri, 0, 1, 1).is_ok());
    assert!(wire::complete(8, a.uri, a.uri, 4, 1, 1).is_err());
    assert!(wire::complete(0, a.uri, a.uri, 0, 1, 1).is_err());
    assert!(wire::complete(8, a.uri, a.uri, 0, 0, 1).is_err());
    assert!(wire::complete(8, a.uri, a.uri, 0, 2, 1).is_err());
    assert!(wire::complete(32, 99, a.uri, 0, 4, 4).is_err()); // INCR / wrong type
}

#[test]
fn do_not_reoffer_our_files_or_accept_malformed_target_arrays() {
    let a = atoms();
    assert!(a.lists(&[a.uri, a.gnome, a.cut]).is_ok());
    assert!(a.lists(&a.targets()).is_err());
    assert!(a.lists(&[0, a.uri]).is_err());
    assert!(a.lists(&[a.uri, a.uri]).is_err());
    assert!(a.lists(&[]).is_err());
    assert!(a.lists(&(1..=129).collect::<Vec<_>>()).is_err());
    assert!(formats::parse(
        b"file:///run/user/123/.ashell-rdp-clipboard-abc/name",
        false
    )
    .is_err());
    assert!(formats::parse(
        b"file:///run/user/123/%2Eashell-rdp-clipboard-abc/name",
        false
    )
    .is_err());
}

#[test]
fn two_files_gnome_kde_copy_and_uri_round_trip() {
    let files = vec![PathBuf::from("/tmp/a #%.txt"), PathBuf::from("/tmp/空")];
    let copies = formats::Copies::new(&files).unwrap();
    assert_eq!(
        copies.uris.as_slice(),
        b"file:///tmp/a%20%23%25.txt\r\nfile:///tmp/%E7%A9%BA\r\n"
    );
    assert_eq!(
        copies.gnome.as_slice(),
        b"copy\nfile:///tmp/a%20%23%25.txt\nfile:///tmp/%E7%A9%BA"
    );
    let gnome = formats::parse(&copies.gnome, true).unwrap();
    let uris = formats::parse(&copies.uris, false).unwrap();
    assert_eq!(
        formats::combine(vec![gnome, uris], Some(b"0")),
        Ok(Some(files.clone()))
    );
    assert_eq!(
        formats::combine(vec![files.clone()], None),
        Ok(Some(files.clone()))
    );
    assert_eq!(formats::combine(vec![], None), Ok(None));
    let mut reverse = files.clone();
    reverse.reverse();
    assert!(formats::combine(vec![files, reverse], Some(b"0")).is_err());
}

#[test]
fn cut_mixed_remote_and_ambiguous_names_reject_entire_offer() {
    for cut in [&b"1"[..], b"0\0", b"cut", b"", b"0\n"] {
        assert!(formats::combine(vec![vec![PathBuf::from("/tmp/a")]], Some(cut)).is_err());
    }
    assert!(formats::parse(b"cut\nfile:///tmp/a", true).is_err());
    assert!(formats::parse(b"copy\n", true).is_err());
    for line in [
        "",
        "file://host/a",
        "file://localhost/a",
        "file:////server/a",
        "https://example.test/a",
        "file:///tmp/../a",
        "file:///tmp/%2e/a",
        "file:///tmp/a%2Fb",
        "file:///tmp/a%5cb",
        "file:///tmp/f%00",
        "file:///tmp/x%ff",
        "file:///a%2",
        "file:///x?query",
        "file:///tmp/a#anchor",
        "file:///tmp/a b",
        "file:///tmp/a/",
        "file:///tmp/link.desktop",
        "file:///tmp/.directory",
        "file:///tmp/a\r",
        "file:///tmp/a\n\n",
        "file:///else/Z",
    ] {
        let list = format!("file:///tmp/z\n{line}\n");
        assert!(formats::parse(list.as_bytes(), false).is_err(), "{line:?}");
    }
    assert!(formats::parse(&vec![1; formats::MAX + 1], false).is_err());
    let mut entries = String::new();
    for i in 0..64 {
        entries += &format!("file:///tmp/f{i}\n");
    }
    assert_eq!(formats::parse(entries.as_bytes(), false).unwrap().len(), 64);
    entries += "file:///tmp/extra\n";
    assert!(formats::parse(entries.as_bytes(), false).is_err());
}

#[test]
fn owner_answers_only_supported_real_clipboard_requests() {
    use x11rb::protocol::xproto::{SelectionRequestEvent, SELECTION_REQUEST_EVENT};
    let a = atoms();
    let mut v = version();
    let e = SelectionRequestEvent {
        response_type: SELECTION_REQUEST_EVENT,
        sequence: 1,
        time: 43,
        owner: 6,
        requestor: 19,
        selection: a.clipboard,
        target: a.uri,
        property: 11,
    };
    assert_eq!(a.property(&v, &e), 0);
    v.claim(&|| Ok(())).unwrap();
    v.observed(6, 42).unwrap();
    for target in a.targets() {
        assert_eq!(a.property(&v, &SelectionRequestEvent { target, ..e }), 11);
    }
    assert_eq!(
        a.property(&v, &SelectionRequestEvent { property: 0, ..e }),
        a.uri
    );
    for bad in [
        SelectionRequestEvent { target: 99, ..e },
        SelectionRequestEvent { time: 41, ..e },
        SelectionRequestEvent { owner: 5, ..e },
        SelectionRequestEvent { selection: 77, ..e },
        SelectionRequestEvent {
            response_type: SELECTION_REQUEST_EVENT | 0x80,
            ..e
        },
    ] {
        assert_eq!(a.property(&v, &bad), 0);
    }
}

#[test]
fn private_empty_copy_survives_focus_loss_but_never_clears_a_replacement() {
    use super::super::worker::Item;
    use std::{cell::Cell, fs, os::unix::fs::PermissionsExt, rc::Rc};
    struct Mock {
        dir: PathBuf,
        v: Version,
        actual: Rc<Cell<u32>>,
        replies: Rc<Cell<u32>>,
    }
    impl Board for Mock {
        fn check(&self) -> Result<()> {
            self.v.matches(self.actual.get())
        }
        fn selection(&self) -> Result<Option<Vec<PathBuf>>> {
            panic!("no local list on inbound")
        }
        fn private_parent(&self) -> Result<PathBuf> {
            Ok(self.dir.clone())
        }
        fn publish_copy(
            &mut self,
            files: &[PathBuf],
            guard: &dyn Fn() -> Result<()>,
        ) -> Result<()> {
            assert_eq!(files.len(), 1);
            assert_eq!(fs::metadata(&files[0]).unwrap().len(), 0);
            let data = formats::Copies::new(files)?;
            assert!(data.gnome.starts_with(b"copy\nfile:///"));
            assert!(formats::parse(&data.uris, false).is_err()); // private anti-loop prefix
            let time = self.v.claim(guard)?;
            self.actual.set(6);
            self.v.observed(6, time)
        }
        fn serve(&self, verify: &dyn Fn() -> Result<()>) -> Result<()> {
            if self.v.phase == Phase::Owned {
                verify()?;
                self.check()?;
                self.replies.set(self.replies.get() + 1);
            }
            Ok(())
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let actual = Rc::new(Cell::new(5));
    let replies = Rc::new(Cell::new(0));
    // Keep the mock's counters outside the board to inspect after drop.
    let mut cb = Clipboard::new(Mock {
        dir: dir.clone(),
        v: version(),
        actual: actual.clone(),
        replies: replies.clone(),
    });
    cb.stage(&[Item {
        name: "zero".into(),
        size: 0,
        kind: super::super::worker::ItemKind::File,
    }])
    .unwrap();
    assert!(cb.publish(&|| Ok(())).is_err());
    cb.write(0, 0, &[]).unwrap();
    cb.publish(&|| Ok(())).unwrap();
    cb.check().unwrap();
    assert_eq!(replies.get(), 1);
    actual.set(77);
    assert_eq!(cb.check(), Err(CHANGED));
    drop(cb);
    assert_eq!(replies.get(), 1);
    assert_eq!(actual.get(), 77);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
}
