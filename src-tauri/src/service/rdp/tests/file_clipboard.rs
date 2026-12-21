//! Pure private protocol fixtures. No UI, RDP server or system clipboard.
use super::*;

#[test]
fn private_wire_never_accepts_duplicate_keys() {
    for raw in [
        r#"{"type":"ready","payload":{"fileClipboardVersion":0,"fileClipboardVersion":1}}"#,
        r#"{"type":"fileClipboardState","payload":{"offerTransportReady":false,"offerTransportReady":true}}"#,
        r#"{"type":"fileClipboardPrepared","payload":{"items":[{"name":"x","name":"y","size":0}]}}"#,
    ] {
        assert!(check_packet(raw.as_bytes()).is_err());
    }
    assert!(check_packet(br#"{"type":"ready","payload":{"width":200,"height":200}}"#).is_ok());
}

#[test]
fn strict_grants_and_legacy_wire() {
    let mut legacy = json!({});
    Sharing::default().configure(&mut legacy);
    assert_eq!(legacy, json!({"textClipboard":false,"fileClipboard":false}));
    for (to, from) in [(false, true), (true, false), (true, true)] {
        let grant = serde_json::from_value::<Sharing>(json!({
            "fileClipboard":true,"fileClipboardToRemote":to,"fileClipboardFromRemote":from
        }))
        .unwrap();
        assert!(!grant.drive && !grant.text());
        let mut p = json!({});
        grant.configure(&mut p);
        assert_eq!(
            p,
            json!({"fileClipboard":true,"fileClipboardVersion":1,"fileClipboardToRemote":to,
            "fileClipboardFromRemote":from,"textClipboard":false})
        );
        let mut ownership = json!({});
        grant.for_view(true).file_grant(&mut ownership);
        assert_eq!(
            ownership,
            json!({"fileClipboard":true,"fileClipboardToRemote":to,"fileClipboardFromRemote":from})
        );
    }
    for p in [
        json!({"fileClipboard":true}),
        json!({"fileClipboard":true,"fileClipboardToRemote":true}),
        json!({"fileClipboard":true,"fileClipboardToRemote":false,"fileClipboardFromRemote":false}),
        json!({"fileClipboard":false,"fileClipboardToRemote":true,"fileClipboardFromRemote":true}),
        json!({"fileClipboard":true,"fileClipboardToRemote":null,"fileClipboardFromRemote":true}),
        json!({"fileClipboard":true,"fileClipboardToRemote":1,"fileClipboardFromRemote":true}),
        json!({"fileClipboardVersion":1}),
        json!({"offerTransportReady":true}),
        json!({"fileClipboardNativeCopyConfirmation":true}),
    ] {
        assert!(serde_json::from_value::<Sharing>(p).is_err());
    }
    assert!(!available(false));
    #[cfg(not(all(
        any(windows, target_os = "macos", target_os = "linux"),
        feature = "desktop"
    )))]
    assert!(!available(true));
}

#[test]
fn each_grant_requires_its_own_platform_direction() {
    assert_eq!(directions(false), Directions::default());
    for (to, from) in [(true, true), (false, true), (true, false), (false, false)] {
        let platform = Directions { to, from };
        for (file_to_remote, file_from_remote) in
            [(true, true), (false, true), (true, false), (false, false)]
        {
            let grant = Sharing {
                file_to_remote,
                file_from_remote,
                ..Default::default()
            };
            assert_eq!(
                platform.covers(grant),
                (!file_to_remote || to) && (!file_from_remote || from)
            );
        }
    }
    #[cfg(all(target_os = "linux", not(feature = "desktop")))]
    assert_eq!(directions(true), Directions::default());
    #[cfg(all(target_os = "linux", feature = "desktop"))]
    if !desktop::installed() {
        assert_eq!(directions(true), Directions::default());
    }
    #[cfg(all(target_os = "macos", feature = "desktop"))]
    if !desktop::installed() {
        assert_eq!(directions(true), Directions::default());
    }
}

#[test]
fn native_copy_hint_only_on_inbound_mac_http_capabilities() {
    let key = "fileClipboardNativeCopyConfirmation";
    for (to, from) in [(true, false), (true, true), (false, true)] {
        let mut http = json!({});
        Directions { to, from }.advertise(&mut http);
        assert_eq!(http["fileClipboardVersion"], 1);
        assert_eq!(http["fileClipboardToRemote"], to);
        assert_eq!(http["fileClipboardFromRemote"], from);
        if cfg!(all(feature = "desktop", target_os = "macos")) && from {
            assert_eq!(http.get(key).and_then(Value::as_bool), Some(true));
        } else {
            assert!(http.get(key).is_none());
        }
        let mut ws = json!({});
        Evidence::default().append(&mut ws);
        assert!(ws.get(key).is_none());
    }
}

fn snapshot() -> Value {
    json!({"epoch":1,"revision":10,"fileClipboardToRemote":"unknown",
        "fileClipboardFromRemote":"allowed","offerTransportReady":true})
}

#[test]
fn no_private_state_in_generic_caps_and_no_synthetic_policy_proof() {
    let grant = Sharing {
        file_to_remote: true,
        file_from_remote: true,
        ..Default::default()
    };
    let mut link = Link {
        epoch: 1,
        ..Default::default()
    };
    link.update(snapshot(), grant);
    let mut p = json!({});
    link.evidence.append(&mut p);
    assert_eq!(
        p,
        json!({"fileClipboardToRemote":"unknown","fileClipboardFromRemote":"allowed",
        "fileClipboardCanAttemptToRemote":true})
    );
    assert!(link.evidence.permits(Direction::FromRemote));
    for (key, bad) in [
        ("epoch", json!(0)),
        ("revision", json!(0)),
        ("fileClipboardToRemote", json!(true)),
        ("fileClipboardToRemote", json!({"unknown":null})),
        ("fileClipboardToRemote", json!("negotiating")),
        ("fileClipboardToRemote", json!("denied")),
        ("fileClipboardToRemote", json!("allowed")),
        ("offerTransportReady", json!(1)),
        ("offerTransportReady", json!("true")),
        ("offerTransportReady", json!(false)),
        ("unexpected", Value::Null),
    ] {
        let mut q = snapshot();
        q[key] = bad;
        assert!(!Evidence::parse(q, grant, 1, 0).is_some_and(|s| s.attempt));
    }
    for key in ["fileClipboardToRemote", "offerTransportReady"] {
        let mut q = snapshot();
        q.as_object_mut().unwrap().remove(key);
        link.update(q, grant);
        assert!(!link.evidence.permits(Direction::ToRemote));
        link.update(snapshot(), grant);
    }
    let denied = Evidence::parse(
        snapshot(),
        Sharing {
            drive: true,
            text_to_remote: true,
            ..Default::default()
        },
        1,
        0,
    )
    .unwrap();
    assert!(!denied.permits(Direction::ToRemote) && !denied.permits(Direction::FromRemote));
    let mut denied = snapshot();
    denied["fileClipboardToRemote"] = "denied".into();
    link.update(denied, grant);
    link.update(snapshot(), grant);
    assert!(!link.evidence.permits(Direction::ToRemote));
    for (key, value) in [("epoch", 2), ("revision", 9)] {
        let mut old = snapshot();
        old[key] = value.into();
        link.update(old, grant);
        assert!(!link.evidence.attempt);
    }
    let mut state = State {
        size: Some((640, 480)),
        ..Default::default()
    };
    assert!(state.update_caps(&snapshot()).is_err());
    assert_eq!(
        state
            .update_caps(&json!({"fileTransfer":true}))
            .unwrap()
            .unwrap()
            .payload(grant)
            .as_object()
            .unwrap()
            .len(),
        6
    );
}
