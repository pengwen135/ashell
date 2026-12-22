use super::*;

fn certificate() -> Value {
    json!({"host":"example.test","port":3389,"fingerprint":"AB".repeat(32),
        "subject":"CN=example.test","issuer":"CN=example.test","changed":false,
        "validFrom":"2020-01-01T00:00:00Z","validTo":"2100-01-01T00:00:00Z","pinEligible":true})
}

async fn event(s: &Session, kind: &str, payload: Value) -> std::io::Result<()> {
    s.receive(ipc::Packet::Event(ipc::Event {
        kind: kind.into(),
        payload,
    }))
    .await
}

async fn pin(s: &Session) -> Option<String> {
    sqlx::query_scalar("SELECT fingerprint FROM rdp_certificates WHERE host=? AND port=?")
        .bind(&s.host)
        .bind(i64::from(s.port))
        .fetch_optional(&s.db)
        .await
        .unwrap()
}

async fn seed(s: &Session, host: &str, port: i64) {
    sqlx::query("INSERT INTO rdp_certificates(host,port,fingerprint) VALUES(?,?,?)")
        .bind(host)
        .bind(port)
        .bind("ab".repeat(32))
        .execute(&s.db)
        .await
        .unwrap();
}

fn decision(login: &mut Login, key: &str, accept: bool, remember: bool) {
    login
        .send(
            key,
            "home",
            1,
            "certificateDecision",
            json!({"accept":accept,"remember":remember}),
        )
        .unwrap();
    assert_eq!(
        login.commands.try_recv().unwrap(),
        json!({"type":"certificateDecision",
        "payload":{"accept":accept,"remember":false}})
    );
}

#[tokio::test]
async fn remembered_pin_only_after_ready_and_rotated_pin_needs_consent() {
    let mut login = Login::new().await;
    let (key, mut ws) = login.home();
    let s = login.session.clone();
    s.lock().size = None;
    seed(&s, "different.test", 3389).await;
    seed(&s, "example.test", 3390).await;
    event(&s, "certificate", certificate()).await.unwrap();
    let prompt = json_event(&mut ws, "certificate");
    assert_eq!(prompt["payload"]["remembered"], false);
    assert_eq!(prompt["payload"]["validTo"], certificate()["validTo"]);
    assert!(login.commands.try_recv().is_err());
    assert!(event(&s, "ready", json!({"width":256,"height":240}))
        .await
        .is_err());
    assert!(login
        .send(
            "untrusted",
            "home",
            1,
            "certificateDecision",
            json!({"accept":true,"remember":true})
        )
        .is_err());
    assert!(login
        .send(
            &key,
            "home",
            2,
            "certificateDecision",
            json!({"accept":true,"remember":true})
        )
        .is_err());
    decision(&mut login, &key, true, true);
    assert_eq!(pin(&s).await, None);
    event(&s, "resize", json!({"width":256,"height":240}))
        .await
        .unwrap();
    json_event(&mut ws, "resize");
    assert_eq!(pin(&s).await, None);
    event(&s, "ready", json!({"width":256,"height":240}))
        .await
        .unwrap();
    json_event(&mut ws, "ready");
    assert_eq!(pin(&s).await, Some("AB".repeat(32)));

    event(&s, "certificate", certificate()).await.unwrap();
    assert_eq!(
        login.commands.try_recv().unwrap(),
        json!({"type":"certificateDecision",
        "payload":{"accept":true,"remember":false}})
    );
    assert!(ws.try_recv().is_err());
    assert!(login
        .send(
            &key,
            "home",
            1,
            "certificateDecision",
            json!({"accept":true,"remember":true})
        )
        .is_err());
    let mut rotated = certificate();
    rotated["fingerprint"] = "DE".repeat(32).into();
    for remember in [false, true] {
        event(&s, "certificate", rotated.clone()).await.unwrap();
        assert_eq!(
            json_event(&mut ws, "certificate")["payload"]["changed"],
            true
        );
        assert!(login.commands.try_recv().is_err());
        decision(&mut login, &key, true, remember);
        assert_eq!(pin(&s).await, Some("AB".repeat(32)));
        event(&s, "ready", json!({"width":256,"height":240}))
            .await
            .unwrap();
        json_event(&mut ws, "ready");
        assert_eq!(
            pin(&s).await,
            Some(if remember { "DE" } else { "AB" }.repeat(32))
        );
    }
}

#[tokio::test]
async fn invalid_legacy_changed_or_unattended_pin_always_requires_review() {
    let mut login = Login::new().await;
    let (key, mut ws) = login.home();
    let s = login.session.clone();
    seed(&s, "example.test", 3389).await;
    for reason in ["name", "issuer", "time", "invalid", "unknown"] {
        let mut p = certificate();
        p["pinReason"] = reason.into();
        event(&s, "certificate", p).await.unwrap();
        let prompt = json_event(&mut ws, "certificate");
        assert_eq!(prompt["payload"]["pinEligible"], false);
        assert_eq!(
            prompt["payload"]["pinReason"],
            if reason == "unknown" {
                "invalid"
            } else {
                reason
            }
        );
        decision(&mut login, &key, true, true);
        assert!(s.lock().remember.is_none());
    }
    for (name, value) in [
        ("validFrom", Value::Null),
        ("validTo", Value::Null),
        ("validFrom", json!("2099-12-01T00:00:00Z")),
        ("validTo", json!("2020-12-01T00:00:00Z")),
        ("validTo", json!("2030-02-31T12:00:00Z")),
        ("validTo", json!("2099-01-01T00:00:00+02:00")),
        ("changed", json!(true)),
        ("changed", json!("false")),
        ("issuer", json!("")),
        ("subject", Value::Null),
        ("pinEligible", json!(false)),
        ("pinEligible", Value::Null),
    ] {
        let mut p = certificate();
        p[name] = value;
        event(&s, "certificate", p).await.unwrap();
        json_event(&mut ws, "certificate");
        assert!(login.commands.try_recv().is_err());
        decision(&mut login, &key, false, true);
        assert!(s.lock().remember.is_none());
    }
    let old = json!({"host":"example.test","port":3389,"fingerprint":"AB".repeat(32)});
    event(&s, "certificate", old).await.unwrap();
    json_event(&mut ws, "certificate");
    assert!(login.commands.try_recv().is_err());
    decision(&mut login, &key, true, true);
    assert!(s.lock().remember.is_none());
    for (field, val) in [
        ("port", json!(3390)),
        ("host", json!("other.test")),
        ("fingerprint", json!("GG".repeat(32))),
        ("fingerprint", json!("AB".repeat(31))),
    ] {
        let mut p = certificate();
        p[field] = val;
        assert!(event(&s, "certificate", p).await.is_err());
        assert!(login.commands.try_recv().is_err() && ws.try_recv().is_err());
    }
    s.detach(&key);
    assert_eq!(login.commands.try_recv().unwrap()["type"], "releaseAll");
    event(&s, "certificate", certificate()).await.unwrap();
    assert!(login.commands.try_recv().is_err() && s.lock().certificate.is_some());
}

fn ip_certificate(host: &str) -> Value {
    let mut p = certificate();
    p["host"] = host.into();
    p["subject"] = "CN=WIN-PC".into();
    p["issuer"] = "CN=WIN-PC".into();
    p["pinEligible"] = false.into();
    p["ipPinEligible"] = true.into();
    p["pinReason"] = "name".into();
    p
}

#[tokio::test]
async fn ip_pin_needs_consent_ready_and_same_endpoint_and_fingerprint() {
    for host in ["192.0.2.10", "2001:db8::10"] {
        let mut login = Login::with_target(Sharing::default(), host, 3389).await;
        let (key, mut ws) = login.home();
        let s = login.session.clone();
        seed(&s, host, 3390).await;
        seed(&s, "192.0.2.11", 3389).await;
        let mut p = ip_certificate(host);
        for (accept, remember) in [(false, true), (true, false), (true, true)] {
            event(&s, "certificate", p.clone()).await.unwrap();
            let prompt = json_event(&mut ws, "certificate");
            let payload = &prompt["payload"];
            assert_eq!(payload["remembered"], false);
            assert_eq!(payload["ipPinEligible"], true);
            assert_eq!(payload["pinEligible"], false);
            assert_eq!(payload["pinReason"], "name");
            assert!(login.commands.try_recv().is_err());
            decision(&mut login, &key, accept, remember);
            assert_eq!(s.lock().remember.is_some(), accept && remember);
            assert_eq!(pin(&s).await, None);
        }
        event(&s, "ready", json!({"width":256,"height":240}))
            .await
            .unwrap();
        json_event(&mut ws, "ready");
        assert_eq!(pin(&s).await, Some("AB".repeat(32)));
        event(&s, "certificate", p.clone()).await.unwrap();
        assert_eq!(
            login.commands.try_recv().unwrap(),
            json!({
                "type":"certificateDecision","payload":{"accept":true,"remember":false}
            })
        );
        assert!(ws.try_recv().is_err());
        p["fingerprint"] = "CD".repeat(32).into();
        event(&s, "certificate", p).await.unwrap();
        assert_eq!(
            json_event(&mut ws, "certificate")["payload"]["changed"],
            true
        );
        assert!(login.commands.try_recv().is_err());
        decision(&mut login, &key, true, false);
        assert_eq!(pin(&s).await, Some("AB".repeat(32)));
    }
}

#[tokio::test]
async fn ip_pin_rejects_missing_inconsistent_or_expired_evidence() {
    for host in ["192.0.2.10", "pc.invalid"] {
        let mut login = Login::with_target(Sharing::default(), host, 3389).await;
        let (key, mut ws) = login.home();
        let s = login.session.clone();
        seed(&s, host, 3389).await;
        for (field, value) in [
            ("ipPinEligible", Value::Null),
            ("ipPinEligible", json!("true")),
            ("ipPinEligible", json!(false)),
            ("pinEligible", json!(true)),
            ("pinEligible", Value::Null),
            ("pinReason", json!("issuer")),
            ("pinReason", json!("invalid")),
            ("pinReason", Value::Null),
            ("changed", json!("false")),
            ("validFrom", json!("2099-01-01T00:00:00Z")),
            ("validTo", json!("2021-01-01T00:00:00Z")),
            ("validTo", json!("invalid")),
            ("subject", json!(" ")),
            ("issuer", json!("CN=bad\nname")),
        ] {
            let mut p = ip_certificate(host);
            if value.is_null() {
                p.as_object_mut().unwrap().remove(field);
            } else {
                p[field] = value;
            }
            event(&s, "certificate", p).await.unwrap();
            let prompt = json_event(&mut ws, "certificate");
            assert!(prompt["payload"].get("ipPinEligible").is_none());
            assert!(login.commands.try_recv().is_err());
            decision(&mut login, &key, true, true);
            assert!(s.lock().remember.is_none());
        }
        if host == "pc.invalid" {
            event(&s, "certificate", ip_certificate(host))
                .await
                .unwrap();
            let prompt = json_event(&mut ws, "certificate");
            assert!(prompt["payload"].get("ipPinEligible").is_none());
            assert!(login.commands.try_recv().is_err());
            decision(&mut login, &key, true, true);
            assert!(s.lock().remember.is_none());
        }
        let mut p = ip_certificate(host);
        p["changed"] = true.into();
        event(&s, "certificate", p).await.unwrap();
        let prompt = json_event(&mut ws, "certificate");
        assert_eq!(prompt["payload"]["changed"], true);
        decision(&mut login, &key, true, true);
        if host == "pc.invalid" {
            assert!(prompt["payload"].get("ipPinEligible").is_none());
            assert!(s.lock().remember.is_none());
        }
    }
}

#[tokio::test]
async fn ip_pin_expiring_during_handshake_is_not_saved() {
    let host = "192.0.2.10";
    let mut login = Login::with_target(Sharing::default(), host, 3389).await;
    let (key, mut ws) = login.home();
    let s = login.session.clone();
    event(&s, "certificate", ip_certificate(host))
        .await
        .unwrap();
    json_event(&mut ws, "certificate");
    decision(&mut login, &key, true, true);
    s.lock().remember.as_mut().unwrap()["validTo"] = "2021-01-01T00:00:00Z".into();
    event(&s, "ready", json!({"width":256,"height":240}))
        .await
        .unwrap();
    assert_eq!(pin(&s).await, None);
}

#[tokio::test]
async fn failed_login_and_cancellation_never_create_trust() {
    for cancel in [false, true] {
        let mut login = Login::new().await;
        let (key, mut ws) = login.home();
        let s = login.session.clone();
        event(&s, "certificate", certificate()).await.unwrap();
        json_event(&mut ws, "certificate");
        if !cancel {
            decision(&mut login, &key, true, true);
            event(&s, "error", json!({"code":"RDP_AUTHENTICATION_FAILED"}))
                .await
                .unwrap();
            assert!(s.lock().remember.is_none());
        }
        s.finish();
        assert!(event(&s, "ready", json!({"width":256,"height":240}))
            .await
            .is_err());
        assert_eq!(pin(&s).await, None);
        assert!(login.commands.try_recv().is_err());
    }
}
