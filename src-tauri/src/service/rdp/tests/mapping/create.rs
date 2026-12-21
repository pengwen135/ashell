use super::*;

fn scoped(mut value: Value) -> Value {
    value["writeScope"] = SCOPE.into();
    value
}

#[test]
fn write_capability_requires_complete_desktop_contract() {
    let base = json!({"directoryMappingVersion":1,"directoryMappingReadOnly":true,"handover":true,"fileTransfer":true});
    for field in [
        "directoryMappingVersion",
        "directoryMappingReadOnly",
        "handover",
        "fileTransfer",
    ] {
        let mut caps = base.clone();
        caps[field] = "true".into();
        advertise_create(&mut caps);
        assert!(caps.get("directoryMappingWrite").is_none());
        assert!(caps.get("directoryMappingWriteScope").is_none());
    }
    let mut ok = base;
    advertise_create(&mut ok);
    if can_create() {
        assert_eq!(ok["directoryMappingWrite"], true);
        assert_eq!(ok["directoryMappingWriteScope"], "createFiles");
    }
    assert!(!available(false));
}

#[test]
fn version_scope_evidence_expiry_and_ownership_are_independent() {
    let (mut link, _rx) = fixture();
    link.lease.as_mut().unwrap().creates = true;
    let p = link.connect(json!({"payload":{}})).unwrap();
    let payload = &p["payload"];
    assert_eq!(
        payload["directoryMapping"],
        json!({"version":2,"epoch":7,"remoteName":"AShellDir","mode":"readWrite","writeScope":"createFiles"})
    );
    assert!(link.ready(&grant()).is_err());
    for invalid in [Value::Null, json!(true), json!("write")] {
        let mut other = payload.clone();
        other["directoryMapping"]["writeScope"] = invalid;
        assert!(link.ready(&other).is_err());
    }
    link.ready(payload).unwrap();
    let mut owner = json!({});
    link.ownership(&mut owner);
    assert_eq!(owner, json!({"directoryMappingMode":"readWrite"}));
    let l = link.lease.as_mut().unwrap();
    assert!(!l.permitted());
    assert!(l.unpack(&mut json!({}), false).is_err());
    assert!(l.unpack(&mut scoped(json!({"expiresMs":1})), true).is_err());
    assert!(l
        .unpack(&mut scoped(json!({"expiresMs":u64::MAX})), true)
        .is_err());
    assert!(l.unpack(&mut scoped(json!({})), false).is_ok());
    l.update(evidence(Status::Denied, true)).unwrap();
    assert!(!l.permitted());
    assert!(!l.update(evidence(Status::Allowed, false)).unwrap());
    assert_eq!(
        link.revoke().unwrap()["payload"],
        scoped(json!({"epoch":7}))
    );
    let (mut read, _rx) = fixture();
    assert!(read
        .lease
        .as_mut()
        .unwrap()
        .unpack(&mut scoped(json!({})), false)
        .is_err());
}

#[test]
fn v1_cannot_parse_v2_mutations_or_mixed_schemas() {
    for (i, op) in [
        json!({"op":"create","components":["a"],"allocation":0}),
        json!({"op":"write","offset":0,"data":"YQ=="}),
        json!({"op":"allocate","size":4096}),
        json!({"op":"expect","size":1}),
        json!({"op":"finish","size":1}),
        json!({"op":"abort"}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut p = op;
        p["epoch"] = 7.into();
        p["requestId"] = ((i + 1) as u32).into();
        p["handle"] = (BASE + 1).into();
        assert!(Request::parse(p.clone()).is_err());
        assert!(Request::parse_for(p.clone(), true).is_ok());
        p["path"] = "other".into();
        assert!(Request::parse_for(p, true).is_err());
    }
}

#[tokio::test]
async fn late_write_retires_only_the_mapping() {
    let (mut mapping, rx) = fixture();
    let l = mapping.lease.as_mut().unwrap();
    l.creates = true;
    l.ready = true;
    l.state = Status::Allowed;
    let (s, _control) = session(State {
        started: true,
        mapping,
        ..Default::default()
    });
    s.receive_mapping(
        "directoryMappingRequest",
        scoped(
            json!({"op":"finish","epoch":7,"requestId":2,"handle":BASE+1,"size":0,"expiresMs":1}),
        ),
    )
    .unwrap();
    let state = s.lock();
    assert!(!state.closed && !*s.stop.borrow());
    assert!(state.mapping.lease.as_ref().unwrap().input.is_none());
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn scoped_worker_round_trip_and_revocation_before_close() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let path = base.join("grant");
    std::fs::create_dir(&path).unwrap();
    let mut root = tree::Root::select(&path).unwrap();
    root.creates = true;
    let (s, mut rx) = session(State {
        started: true,
        ..Default::default()
    });
    #[cfg(target_os = "macos")]
    {
        s.lock().mapping.registry = Some(base.join("isolated.db"));
    }
    let lease = worker(
        Arc::downgrade(&s),
        Arc::new(root),
        Instant::now() + TICKET_TTL,
    )
    .unwrap();
    let epoch = lease.epoch;
    let mut released = lease.released.clone();
    {
        let mut state = s.lock();
        state.mapping.lease = Some(lease);
        let connect = state.mapping.connect(json!({"payload":{}})).unwrap();
        state.mapping.ready(&connect["payload"]).unwrap();
    }
    let evidence = json!({"epoch":epoch,"state":"allowed","retired":false});
    assert!(s
        .receive_mapping("directoryMappingState", evidence.clone())
        .is_err());
    s.receive_mapping("directoryMappingState", scoped(evidence))
        .unwrap();
    let mut writer = file_clipboard::Writer::new(&s, &mut rx);
    for (id, handle, mut op) in [
        (
            1,
            1,
            json!({"op":"create","components":["first"],"allocation":1}),
        ),
        (2, 1, json!({"op":"write","offset":0,"data":"YQ=="})),
        (3, 1, json!({"op":"finish","size":1})),
        (
            4,
            4,
            json!({"op":"create","components":["second"],"allocation":0}),
        ),
    ] {
        op["epoch"] = epoch.into();
        op["requestId"] = id.into();
        op["handle"] = (BASE + handle).into();
        op["expiresMs"] = ((std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64)
            + 9500)
            .into();
        s.receive_mapping("directoryMappingRequest", scoped(op))
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(4), writer.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result["payload"]["status"], "ok");
        assert_eq!(result["payload"]["writeScope"], "createFiles");
        assert_eq!(result["payload"]["requestId"], id);
        s.write_mapping(&mut Vec::new(), result).await.unwrap();
    }
    s.finish();
    tokio::time::timeout(Duration::from_secs(4), released.wait_for(|b| *b))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(path.join("first")).unwrap(), b"a");
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 1);
    assert!(s.lock().mapping.take().is_none());
}
