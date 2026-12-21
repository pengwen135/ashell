use super::*;

async fn update(s: &Session, payload: Value) -> io::Result<()> {
    s.receive(ipc::Packet::Event(ipc::Event {
        kind: "capabilities".into(),
        payload,
    }))
    .await
}

#[tokio::test]
async fn partial_and_legacy_updates_preserve_other_grants_and_reject_bad_snapshots() {
    let login = Login::new().await;
    let (home, mut rx) = login.home();
    let s = &login.session;
    s.lock().size = None;
    assert!(update(s, json!({"fileTransfer":true})).await.is_err());
    s.lock().size = Some((200, 200));
    login.full(1, 1).await;
    assert!(matches!(rx.try_recv(), Ok(Output::Frame(_))));
    s.delivered(&home, 1);
    login
        .send(&home, "home", 1, "ack", json!({"seq":1}))
        .unwrap();
    let resize = || {
        login.send(
            &home,
            "home",
            1,
            "resize",
            json!({"width":320,"height":240}),
        )
    };
    assert!(resize().is_err());
    update(s, json!({"fileTransfer":true})).await.unwrap();
    let legacy = json_event(&mut rx, "capabilities");
    assert_eq!(legacy["payload"]["fileTransferState"], "unknown");
    assert_eq!(legacy["payload"]["fileTransfer"], Value::Null);
    update(s, json!({"fileTransferState":"allowed"}))
        .await
        .unwrap();
    let first = json_event(&mut rx, "capabilities");
    assert_eq!(
        first["payload"],
        json!({
            "fileTransfer":true,"fileTransferState":"allowed",
            "textClipboard":null,"textClipboardState":"unknown",
            "dynamicResolution":false,"dynamicResolutionState":"unknown"
        })
    );
    update(
        s,
        json!({"textClipboard":null,"textClipboardState":"negotiating",
        "dynamicResolution":false,"dynamicResolutionState":"negotiating"}),
    )
    .await
    .unwrap();
    let second = json_event(&mut rx, "capabilities");
    assert_eq!(second["payload"]["fileTransfer"], true);
    assert_eq!(second["payload"]["textClipboardState"], "negotiating");
    assert!(resize().is_err());
    for bad in [
        json!([]),
        json!({"fileTransfer":"false"}),
        json!({"dynamicResolution":null}),
        json!({"textClipboardState":null}),
        json!({"textClipboardState":"ready"}),
        json!({"fileTransfer":false,"textClipboard":1}),
        json!({"fileTransfer":true,"fileTransferState":"denied"}),
        json!({"textClipboard":null,"textClipboardState":"allowed"}),
        json!({"dynamicResolution":true,"dynamicResolutionState":"unknown"}),
        json!({"drive":true}),
    ] {
        assert!(update(s, bad).await.is_err());
    }
    update(s, json!({})).await.unwrap();
    assert!(rx.try_recv().is_err());
    update(s, json!({"dynamicResolution":true})).await.unwrap();
    let latest = json_event(&mut rx, "capabilities");
    assert_eq!(latest["payload"]["fileTransfer"], true);
    assert_eq!(latest["payload"]["textClipboardState"], "negotiating");
    assert!(resize().is_ok());
    update(
        s,
        json!({"dynamicResolutionState":"unknown","fileTransfer":null}),
    )
    .await
    .unwrap();
    assert!(resize().is_err());
    let latest = json_event(&mut rx, "capabilities");
    assert_eq!(latest["payload"]["fileTransferState"], "unknown");
    assert_eq!(latest["payload"]["fileTransfer"], Value::Null);
}

#[tokio::test]
async fn denial_blocks_new_upload_and_clipboard_but_preserves_retrieval_and_revocation() {
    let login = Login::with_sharing(Sharing {
        drive: true,
        explicit: true,
        text_to_remote: true,
        text_from_remote: true,
        ..Default::default()
    })
    .await;
    let s = &login.session;
    let (home, mut rx) = login.home();
    let owner = login.grant();
    login.full(1, 1).await;
    assert!(matches!(rx.try_recv(), Ok(Output::Frame(_))));
    s.delivered(&home, 1);
    login
        .send(&home, "home", 1, "ack", json!({"seq":1}))
        .unwrap();
    let start = || {
        owner.with_upload(|d| {
            d.start(files::Start::Upload {
                name: "queued.txt".into(),
                size: 3,
                relative_path: None,
            })
        })
    };
    let id = start().unwrap()["transferId"].as_str().unwrap().to_string();
    let drive = owner.with_drive(Ok).unwrap();
    std::fs::write(
        std::path::Path::new(drive.path().unwrap()).join("下载/prior.txt"),
        b"reply",
    )
    .unwrap();
    drive.mark_ready("prior.txt");
    let clip = || {
        ipc::Packet::Event(ipc::Event {
            kind: "clipboard".into(),
            payload: json!({"text":"incoming"}),
        })
    };
    s.receive(clip()).await.unwrap();
    let stale = json_event(&mut rx, "clipboard");
    update(
        s,
        json!({"textClipboard":false,"fileTransfer":false,"fileTransferState":"denied"}),
    )
    .await
    .unwrap();
    assert_eq!(
        json_event(&mut rx, "capabilities")["payload"]["textClipboardState"],
        "denied"
    );
    assert!(!s.event_current(&home, &stale));
    s.receive(clip()).await.unwrap();
    assert!(rx.try_recv().is_err());
    assert!(login
        .send(&home, "home", 1, "clipboard", json!({"text":"outgoing"}))
        .is_err());
    assert!(login
        .send(&home, "home", 1, "text", json!({"text":"typing"}))
        .is_ok());
    assert!(start().is_err());
    assert!(owner
        .with_upload(|d| d.begin_upload(id.clone(), Body::from("abc")))
        .is_err());
    owner.with_drive(|d| d.cancel(&id)).unwrap();
    let list = owner.with_drive(|d| d.list()).unwrap();
    let task = owner
        .with_drive(|d| {
            d.start(files::Start::Download {
                file_id: list[0]["fileId"].as_str().unwrap().into(),
                confirm_snapshot: false,
            })
        })
        .unwrap();
    let (_, body) = owner
        .with_drive(|d| d.begin_download(task["transferId"].as_str().unwrap().into()))
        .unwrap()
        .await
        .unwrap();
    assert_eq!(&to_bytes(body, 1024).await.unwrap()[..], b"reply");
    s.exited.send_replace(true);
    assert_eq!(
        owner.sharing(Sharing::default()).await.unwrap()["disconnected"],
        true
    );
}

#[tokio::test]
async fn preview_ownership_return_and_resume_use_current_grants_and_latest_snapshot() {
    let login = Login::with_sharing(
        serde_json::from_value(json!({"drive":true,"textClipboard":true})).unwrap(),
    )
    .await;
    let (home, mut owner) = login.home();
    let s = &login.session;
    update(
        s,
        json!({"textClipboard":true,"fileTransfer":true,"fileTransferState":"allowed"}),
    )
    .await
    .unwrap();
    let stale = json_event(&mut owner, "capabilities");
    assert_eq!(stale["payload"]["textClipboard"], true);
    let (guest, mut target) = login.guest();
    json_event(&mut target, "ready");
    let initial = json_event(&mut target, "capabilities");
    assert_eq!(initial["payload"]["textClipboard"], Value::Null);
    assert_eq!(initial["payload"]["fileTransfer"], true);
    assert!(s.event_current(&guest, &initial));
    login.full(2, 1).await;
    assert!(matches!(target.try_recv(), Ok(Output::Frame(_))));
    s.delivered(&guest, 1);
    update(s, json!({"fileTransfer":false})).await.unwrap();
    login
        .send(&guest, "guest", 1, "ack", json!({"seq":1}))
        .unwrap();
    let old = json_event(&mut target, "capabilities");
    assert!(!s.event_current(&guest, &old));
    assert!(!s.event_current(&home, &stale));
    json_event(&mut target, "ownership");
    let current = json_event(&mut target, "capabilities");
    assert_eq!(current["generation"], 2);
    assert_eq!(current["payload"]["textClipboardState"], "unknown");
    assert_eq!(current["payload"]["fileTransferState"], "denied");
    assert!(s.event_current(&guest, &current));
    assert!(matches!(owner.try_recv(), Ok(Output::Frame(_))));
    json_event(&mut owner, "capabilities");
    json_event(&mut owner, "ownership");
    login.send(&home, "home", 2, "reclaim", json!({})).unwrap();
    json_event(&mut owner, "ready");
    assert_eq!(
        json_event(&mut owner, "capabilities")["payload"]["textClipboard"],
        true
    );
    login.full(3, 2).await;
    assert!(matches!(owner.try_recv(), Ok(Output::Frame(_))));
    s.delivered(&home, 2);
    login
        .send(&home, "home", 2, "ack", json!({"seq":2}))
        .unwrap();
    let grant = json_event(&mut owner, "ownership");
    json_event(&mut owner, "capabilities");
    let control = authorized(&s.sid, grant["payload"]["controlToken"].as_str().unwrap()).unwrap();
    s.detach(&home);
    update(s, json!({"dynamicResolution":true})).await.unwrap();
    let ticket = control.ticket("resume".into(), 3, false).unwrap();
    let (_, key, mut resumed) =
        attach(ticket["ticket"].as_str().unwrap(), "resume".into()).unwrap();
    json_event(&mut resumed, "ready");
    let caps = json_event(&mut resumed, "capabilities");
    assert_eq!(caps["generation"], 3);
    assert!(s.event_current(&key, &caps));
    assert_eq!(caps["payload"]["fileTransfer"], false);
    assert_eq!(caps["payload"]["textClipboard"], true);
    assert_eq!(caps["payload"]["dynamicResolution"], true);
    assert!(control.with_upload(|_| Ok(())).is_err());
}

#[tokio::test]
async fn oversized_entry_warns_without_ending_the_supervisor_and_recovers() {
    let mut login = Login::new().await;
    let (_key, mut events) = login.home();
    let s = login.session.clone();
    let path =
        std::path::Path::new(s.drive.as_ref().unwrap().path().unwrap()).join("下载/untrusted-name");
    let max = files::limits()["fileBytes"].as_u64().unwrap();
    std::fs::File::create(&path)
        .unwrap()
        .set_len(max + 1)
        .unwrap();
    let expiry = s.expire_detached();
    tokio::pin!(expiry);
    let watch = async {
        let Output::Json(warning) = events.recv().await.unwrap() else {
            panic!()
        };
        assert_eq!(warning["type"], "fileWarning");
        assert_eq!(warning["payload"], json!({"code":"RDP_DRIVE_LIMIT"}));
        assert_eq!(login.commands.recv().await.unwrap()["type"], "driveLimit");
        assert!(!s.lock().closed && !*s.stop.borrow());
        std::fs::remove_file(path).unwrap();
        assert_eq!(login.commands.recv().await.unwrap()["type"], "driveResume");
        assert!(!s.drive.as_ref().unwrap().revoked());
    };
    tokio::select! {
        _=&mut expiry=>panic!("file audit ended session"),
        r=timeout(Duration::from_secs(8),watch)=>r.unwrap()
    }
}

#[tokio::test]
async fn refresh_replays_grants_and_cannot_reauthorize_a_retired_drive() {
    let login = Login::new().await;
    let (key, mut events) = login.home();
    let s = &login.session;
    update(
        s,
        json!({"fileTransferState":"allowed","textClipboardState":"negotiating"}),
    )
    .await
    .unwrap();
    let first = json_event(&mut events, "capabilities");
    login.send(&key, "home", 1, "refresh", json!({})).unwrap();
    let replay = json_event(&mut events, "capabilities");
    assert_eq!(replay["payload"], first["payload"]);
    s.lock().retire_drive();
    update(
        s,
        json!({"fileTransferState":"allowed","textClipboardState":"allowed"}),
    )
    .await
    .unwrap();
    let caps = json_event(&mut events, "capabilities");
    assert_eq!(caps["payload"]["fileTransferState"], "denied");
    assert_eq!(caps["payload"]["textClipboardState"], "allowed");
}

#[tokio::test]
async fn drive_warning_never_forwards_diagnostic_fields() {
    let login = Login::new().await;
    let (_key, mut events) = login.home();
    for code in ["unknown", "RDP_DRIVE_LIMIT"] {
        login
            .session
            .receive(ipc::Packet::Event(ipc::Event {
                kind: "fileWarning".into(),
                payload: json!({"code":code,"message":"private-path"}),
            }))
            .await
            .unwrap();
    }
    assert_eq!(
        json_event(&mut events, "fileWarning")["payload"],
        json!({"code":"RDP_DRIVE_LIMIT"})
    );
    assert!(events.try_recv().is_err());
}
