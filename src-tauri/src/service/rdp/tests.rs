use super::*;
use crate::{
    models::{self, RdpProfile},
    service::host,
};
use axum::body::{to_bytes, Body};
use bytes::Bytes;
use serde_json::json;

// The existing protocol fixtures inspect the raw control/frame FIFO.
// The canvas tests and the Axum handler consume both output streams.
fn attach(ticket: &str, view: String) -> AppResult<(Arc<Session>, String, mpsc::Receiver<Output>)> {
    let (session, key, output) = super::attach(ticket, view)?;
    Ok((session, key, output.queue))
}

#[tokio::test]
async fn rdp_profile_lifecycle_and_protocol_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let db = models::init_pool(&dir.path().join("hosts.db"))
        .await
        .unwrap();
    let key = [1; 32];
    let input = |protocol: &str| {
        serde_json::from_value(json!({
            "gid":0,"protocol":protocol,"name":"work","addr":"example.test","username":"user",
            "password":"secret","private_key":"ignore","private_key_path":"unused",
            "tmux_enabled":true,"connect_command":"ignore","baud_rate":9600
        }))
        .unwrap()
    };
    assert!(host::create(&db, &key, input("unsupported")).await.is_err());
    let saved = host::create(&db, &key, input("rdp")).await.unwrap();
    let id = saved.id;
    assert_eq!(saved.port, "3389");
    assert_eq!(saved.rdp_profile, Some(RdpProfile::default()));
    assert!(saved.private_key.is_none() && saved.private_key_path.is_none());
    assert!(saved.connect_command.is_none() && saved.baud_rate.is_none() && !saved.tmux_enabled);
    assert_ne!(saved.password.as_deref(), Some("secret"));
    assert!(serde_json::to_value(&saved)
        .unwrap()
        .get("password")
        .is_none());
    assert!(host::get_with_credentials(&db, &key, id).await.is_err());
    assert!(host::update_password_only(&db, &key, id, "other")
        .await
        .is_err());
    let updated = host::update(
        &db,
        &key,
        id,
        serde_json::from_value(json!({
            "username":"LAB\\sam","rdp_profile":{"domain":"lab","width":1440,"scale":"original"}
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(updated.password, saved.password);
    assert_eq!(
        host::list_with_group(&db, None).await.unwrap()[0].rdp_profile,
        updated.rdp_profile
    );
    let unchanged = host::update(
        &db,
        &key,
        id,
        serde_json::from_value(json!({"gid":0})).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(unchanged.rdp_profile, updated.rdp_profile);
    let switched = host::update(
        &db,
        &key,
        id,
        serde_json::from_value(json!({"protocol":"ssh"})).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(switched.port, "22");
    assert!(switched.rdp_profile.is_none() && switched.password.is_none());
    let saved = host::create(&db, &key, input("rdp")).await.unwrap();
    host::delete_many(&db, &[saved.id]).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rdp_profiles")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    host::restore_many(&db, &[saved.id]).await.unwrap();
    let restored = host::get_by_id(&db, saved.id).await.unwrap();
    assert_eq!(restored.rdp_profile, Some(RdpProfile::default()));
    db.close().await;
}

#[test]
fn rdp_domains_and_targets() {
    let p = RdpProfile {
        domain: "lab".into(),
        ..Default::default()
    };
    let parse = |s: &str| host::rdp_target("example.test", "3389", s, &p);
    assert_eq!(parse("LAB\\user").unwrap().1, "user");
    assert!(parse("OTHER\\user").is_err());
    assert!(parse("user@other").is_err());
    assert_eq!(parse("user@lab").unwrap().2, "");
    assert!(host::rdp_target("example.test:22", "3389", "user", &p).is_err());
    assert!(host::rdp_target("example.test", "65536", "user", &p).is_err());
    assert!(host::validate_size(8192, 8192).is_err());
    assert!(host::validate_size(3840, 2160).is_ok());
}

fn batch(epoch: u32, seq: u32, base: u32, width: u32, full: bool) -> Bytes {
    let mut buf = vec![];
    for value in [
        1,
        epoch,
        seq,
        base,
        full as u32,
        1,
        0,
        0,
        width,
        200,
        0,
        width * 200 * 4,
    ] {
        buf.extend_from_slice(&value.to_le_bytes());
    }
    buf.resize(buf.len() + (width * 200 * 4) as usize, 0);
    Bytes::from(buf)
}

#[test]
fn rdp_frame_integrity_ack_and_rebuild() {
    let mut flow = Flow::default();
    let full = Frame::parse(batch(1, 1, 0, 200, true), 200, 200).unwrap();
    let diff = Frame::parse(batch(1, 2, 1, 20, false), 200, 200).unwrap();
    assert!(Frame::parse(batch(1, 1, 0, 199, true), 200, 200).is_err());
    assert!(Frame::parse(batch(1, 1, 0, 201, true), 200, 200).is_err());
    assert!(Frame::parse(full.bytes.slice(..full.bytes.len() - 1), 200, 200).is_err());
    assert!(!flow.offer(&diff));
    assert!(flow.needs_refresh());
    assert!(flow.offer(&full));
    assert!(!flow.interactive() && !flow.ack(2));
    assert!(!flow.ack(1));
    flow.delivered(1);
    assert!(flow.ack(1) && flow.interactive());
    assert!(flow.offer(&diff));
    assert!(!flow.ack(1));
    flow.delivered(2);
    assert!(flow.ack(2));
    assert!(!flow.offer(&full));
    let gap = Frame::parse(batch(1, 4, 3, 20, false), 200, 200).unwrap();
    assert!(!flow.offer(&gap) && flow.needs_refresh() && !flow.interactive());
    flow.reset(true);
    assert!(!flow.offer(&full));
    assert!(flow.offer(&Frame::parse(batch(2, 5, 0, 200, true), 200, 200).unwrap()));
    assert!(!flow.ack(2));
}

#[tokio::test]
async fn rdp_ipc_bounds_and_little_endian_framing() {
    let mut buf = Vec::new();
    ipc::write(&mut buf, json!({"type":"ack","payload":{"seq":1}}))
        .await
        .unwrap();
    assert_eq!(
        u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize,
        buf.len() - 4
    );
    assert_eq!(buf[4], 1);
    let ipc::Packet::Event(event) = ipc::read(&mut buf.as_slice()).await.unwrap() else {
        panic!()
    };
    assert_eq!(event.kind, "ack");
    assert_eq!(event.payload["seq"], 1);
    for malformed in [
        vec![0, 0, 0, 0],
        vec![2, 0, 0, 0, 3, 0],
        vec![255; 5],
        vec![4, 0, 0, 0, 2, 1],
    ] {
        assert!(ipc::read(&mut malformed.as_slice()).await.is_err());
    }
    let mut raw = &[3u8, 0, 0, 0, 2, 0, 1][..];
    assert!(matches!(
        ipc::read(&mut raw).await,
        Ok(ipc::Packet::Binary(_))
    ));
}

#[tokio::test]
async fn rdp_ticket_control_replay_and_input_gate() {
    let dir = tempfile::tempdir().unwrap();
    let db = models::init_pool(&dir.path().join("session.db"))
        .await
        .unwrap();
    let ticket = Ticket::new(Some("primary".into()), 1);
    let value = ticket.token.clone();
    let mut expired = Ticket::new(None, 1);
    expired.issued -= TICKET_TTL;
    assert!(!expired.valid(&expired.token, "primary"));
    let (commands, mut rx) = crate::service::rdp::commands::channel(16);
    let session = Arc::new(Session {
        sid: secret(),
        host: "example.test".into(),
        port: 3389,
        db: db.clone(),
        sharing: Sharing::default(),
        drive: None,
        state: Mutex::new(State {
            ticket: Some(ticket),
            detached: Some(Instant::now()),
            ..Default::default()
        }),
        commands,
        start: Notify::new(),
        handover_change: Notify::new(),
        stop: watch::channel(false).0,
        exited: watch::channel(false).0,
        _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
    });
    SESSIONS
        .lock()
        .unwrap()
        .insert(session.sid.clone(), session.clone());
    assert!(authorized(&session.sid, &value).is_err());
    let token = session.lock().authority.token.clone();
    let control = authorized(&session.sid, &token).unwrap();
    assert!(attach(&value, "wrong".into()).is_err());
    let (_, key, mut outputs) = attach(&value, "primary".into()).unwrap();
    assert!(attach(&value, "primary".into()).is_err());
    let send = |kind: &str, p: Value| {
        session.input(
            &key,
            serde_json::from_value(json!({
                "version":1,"sid":session.sid,"type":kind,"viewId":"primary",
                "requestId":1,"generation":1,"payload":p
            }))
            .unwrap(),
        )
    };
    assert!(send(
        "certificateDecision",
        json!({"accept":true,"remember":true})
    )
    .is_err());
    session
        .receive(ipc::Packet::Event(ipc::Event {
            kind: "certificate".into(),
            payload: json!({"host":"example.test","port":3389,"fingerprint":"AB".repeat(32)}),
        }))
        .await
        .unwrap();
    assert!(rx.try_recv().is_err());
    assert!(matches!(outputs.try_recv(), Ok(Output::Json(_))));
    send(
        "certificateDecision",
        json!({"accept":true,"remember":true}),
    )
    .unwrap();
    assert_eq!(rx.try_recv().unwrap()["type"], "certificateDecision");
    session
        .receive(ipc::Packet::Event(ipc::Event {
            kind: "ready".into(),
            payload: json!({"width":200,"height":200}),
        }))
        .await
        .unwrap();
    assert!(control.with_drive(|_| Ok(())).is_err());
    session
        .receive(ipc::Packet::Binary(batch(1, 1, 0, 200, true)))
        .await
        .unwrap();
    assert!(send("text", json!({"text":"blocked"})).is_err());
    session.delivered(&key, 1);
    send("ack", json!({"seq":1})).unwrap();
    send("text", json!({"text":"ok"})).unwrap();
    assert!(send("clipboard", json!({"text":"blocked"})).is_err());
    session.detach(&key);
    assert!(attach(&value, "primary".into()).is_err());
    assert!(send("text", json!({"text":"blocked"})).is_err());
    let next = control.ticket("second".into(), 1, false).unwrap();
    assert!(attach(next["ticket"].as_str().unwrap(), "second".into()).is_ok());
    session.finish();
    assert!(authorized(&session.sid, &token).is_err());
    db.close().await;
}

#[tokio::test]
async fn rdp_drive_isolated_streaming_and_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("test.db");
    let drive = Arc::new(files::Drive::new("one", &db).unwrap());
    let second = Arc::new(files::Drive::new("two", &db).unwrap());
    recover(&db);
    assert!(std::path::Path::new(drive.path().unwrap()).is_dir());
    let shared = std::path::PathBuf::from(drive.path().unwrap());
    let upload = |size| {
        drive
            .start(files::Start::Upload {
                name: "文.txt".into(),
                size,
                relative_path: Some("目录/文.txt".into()),
            })
            .unwrap()["transferId"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let id = upload(2);
    assert!(second.cancel(&id).is_err());
    assert!(drive
        .clone()
        .upload(id, Body::from("too long"))
        .await
        .is_err());
    let id = upload(1);
    drive.cancel(&id).unwrap();
    assert!(drive.clone().upload(id, Body::from("x")).await.is_err());
    assert!(!shared.join("上传/目录/文.txt").exists());
    for bytes in ["data", ""] {
        let id = upload(bytes.len() as u64);
        drive
            .clone()
            .upload(id.clone(), Body::from(bytes))
            .await
            .unwrap();
        assert_eq!(drive.cancel(&id).unwrap()["status"], "completed");
    }
    assert_eq!(
        std::fs::read(shared.join("上传/目录/文.txt"))
            .unwrap()
            .as_slice(),
        b"data"
    );
    assert_eq!(
        std::fs::read_dir(shared.join("上传/目录")).unwrap().count(),
        2
    );
    std::fs::write(shared.join("下载/回传.txt"), b"reply").unwrap();
    drive.mark_ready("回传.txt");
    let list = drive.list().unwrap();
    let id = list[0]["fileId"].as_str().unwrap().to_owned();
    assert!(second
        .start(files::Start::Download {
            file_id: id.clone(),
            confirm_snapshot: false
        })
        .is_err());
    let task = drive
        .start(files::Start::Download {
            file_id: id,
            confirm_snapshot: false,
        })
        .unwrap();
    let download_id = task["transferId"].as_str().unwrap();
    assert!(task.get("placedPath").is_none());
    let (_, body) = drive
        .clone()
        .begin_download(download_id.to_owned())
        .unwrap()
        .await
        .unwrap();
    assert_eq!(&to_bytes(body, 1024).await.unwrap()[..], b"reply");
    let sent = drive.cancel(download_id).unwrap();
    assert_eq!(sent["stage"], "sentToBrowser");
    assert!(sent.get("placedPath").is_none());
    assert!(drive.tasks().contains(&sent));
    drive.revoke();
    assert!(drive.list().is_err());
    drop(drive);
    assert!(!shared.exists());
}

#[test]
fn rdp_rejects_unsafe_paths() {
    for name in [
        "..", ".", "a/b", "C:\\temp", "NUL", "lpt1.doc", "x:stream", "a.", "a\0b",
    ] {
        assert!(!storage::component(name), "{name}");
    }
    for path in ["/x", "../x", "a//x", "a/../x", "a\\b/x", "c:/x"] {
        assert!(!storage::relative(path, "x"), "{path}");
    }
}

#[cfg(unix)]
#[test]
fn rdp_refuses_links_in_either_direction() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let storage = storage::Storage::new(&dir.path().join("test.db")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let source = outside.path().join("doc");
    std::fs::write(&source, b"private").unwrap();
    symlink(&source, storage.incoming().join("link")).unwrap();
    assert!(storage.open("link").is_err());
    symlink(outside.path(), storage.shared.join("上传/link")).unwrap();
    assert!(storage.publish(&source, "link/doc").is_err());
}

#[tokio::test]
async fn rdp_backup_preserves_profile_but_not_local_trust() {
    use crate::service::backup;
    let dir = tempfile::tempdir().unwrap();
    let source = models::init_pool(&dir.path().join("source.db"))
        .await
        .unwrap();
    let dest = models::init_pool(&dir.path().join("dest.db"))
        .await
        .unwrap();
    let input = serde_json::from_value(json!({
        "gid":0,"protocol":"rdp","name":"test","addr":"example.test","username":"user",
        "rdp_profile":{"width":1920,"height":1080,"domain":"lab","scale":"original","dynamic_resolution":true},
        "password":"saved"
    })).unwrap();
    let h = host::create(&source, &[1; 32], input).await.unwrap();
    sqlx::query("INSERT INTO rdp_certificates VALUES ('example.test',3389,'local-only')")
        .execute(&source)
        .await
        .unwrap();
    let data = backup::export_backup(&source, &[1; 32], vec![], None, "test".into())
        .await
        .unwrap();
    backup::import_backup(&dest, &[2; 32], &data, "test")
        .await
        .unwrap();
    let mut copy = host::get_by_id(&dest, h.id).await.unwrap();
    assert_eq!(copy.rdp_profile, h.rdp_profile);
    host::decrypt_credentials(&[2; 32], &mut copy).unwrap();
    assert_eq!(copy.password.as_deref(), Some("saved"));
    let pins: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rdp_certificates")
        .fetch_one(&dest)
        .await
        .unwrap();
    assert_eq!(pins, 0);
    source.close().await;
    dest.close().await;
}

#[tokio::test]
async fn rdp_route_auth_no_query_and_no_cache() {
    use crate::{config::AppConfig, routers::build_router};
    use axum::{
        extract::ConnectInfo,
        http::{Request, StatusCode},
    };
    use std::net::SocketAddr;
    use tower::ServiceExt;
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("routes.db");
    let db = models::init_pool(&db_path).await.unwrap();
    let app = build_router(AppState {
        config: Arc::new(AppConfig {
            api_addr: "127.0.0.1:61000".into(),
            token: "management".into(),
            db_path,
            crypto_key: [0; 32],
        }),
        db: db.clone(),
        desktop: true,
    });
    let request = |path: &str, origin: &str, token: &str| {
        Request::builder()
            .uri(path)
            .header("host", "127.0.0.1:61000")
            .header("origin", origin)
            .header("x-auth-token", token)
            .extension(ConnectInfo(
                "127.0.0.1:61001".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap()
    };
    let origin = "http://tauri.localhost";
    let caps = "/api/rdp/capabilities";
    for (path, source, token, expected) in [
        (caps, origin, "agent", StatusCode::UNAUTHORIZED),
        (
            caps,
            "https://other.test",
            "management",
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/rdp/stream?token=management",
            origin,
            "",
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/rdp/sessions/unknown/files",
            origin,
            "management",
            StatusCode::FORBIDDEN,
        ),
        (caps, origin, "management", StatusCode::OK),
    ] {
        let response = app
            .clone()
            .oneshot(request(path, source, token))
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers().get("cache-control").unwrap(), "no-store");
    }
    db.close().await;
}

#[test]
fn rdp_recovery_requires_matching_ownership_and_no_live_lock() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("test.db");
    let temp = tempfile::Builder::new()
        .prefix("ashell-rdp-")
        .rand_bytes(24)
        .tempdir()
        .unwrap();
    let root = temp.path().to_path_buf();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let lease = cleanup::Lease::register(&db, &root).unwrap();
    recover(&db);
    assert!(root.exists());
    drop(lease);
    let marker = root.join(".owner");
    let saved = std::fs::read(&marker).unwrap();
    std::fs::write(&marker, [0u8; 32]).unwrap();
    recover(&db);
    assert!(root.exists());
    std::fs::write(&marker, saved).unwrap();
    recover(&db);
    assert!(!root.exists());
}

#[tokio::test]
async fn rdp_native_exclusive_delivery_and_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let db = models::init_pool(&dir.path().join("render.db"))
        .await
        .unwrap();
    let (commands, mut helper) = crate::service::rdp::commands::channel(16);
    let (tx, mut ws) = mpsc::channel(16);
    let (frames, mut native_frames) = mpsc::channel(1);
    let session = Session {
        sid: secret(),
        host: "example.test".into(),
        port: 3389,
        db: db.clone(),
        sharing: Sharing::default(),
        drive: None,
        state: Mutex::new(State {
            view: Some(View {
                id: "inline".into(),
                key: "inline".into(),
                tx,
                cursor: Default::default(),
            }),
            size: Some((200, 200)),
            started: true,
            ..Default::default()
        }),
        commands,
        start: Notify::new(),
        handover_change: Notify::new(),
        stop: watch::channel(false).0,
        exited: watch::channel(false).0,
        _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
    };
    let send = |kind: &str, payload: Value| {
        session.input(
            "inline",
            serde_json::from_value(json!({
                "version":1,"sid":session.sid,"type":kind,"viewId":"inline",
                "requestId":1,"generation":1,"payload":payload
            }))
            .unwrap(),
        )
    };

    session
        .receive(ipc::Packet::Binary(batch(1, 1, 0, 200, true)))
        .await
        .unwrap();
    assert!(session.canvas_pending("inline", 1));
    {
        let mut state = session.lock();
        state.native = Some(native::Binding {
            window: native::WindowKey {
                owner: 1,
                serial: 1,
            },
            id: 42,
            frames,
        });
        session.refresh(&mut state).unwrap();
    }
    assert!(matches!(ws.try_recv(), Ok(Output::Frame(_))));
    assert!(!session.canvas_pending("inline", 1));
    assert_eq!(helper.try_recv().unwrap()["type"], "releaseAll");
    assert_eq!(helper.try_recv().unwrap()["type"], "refresh");
    session.delivered("inline", 1);
    send("ack", json!({"seq":1})).unwrap();
    session
        .receive(ipc::Packet::Binary(batch(1, 2, 0, 200, true)))
        .await
        .unwrap();
    assert!(native_frames.try_recv().is_err());
    session
        .receive(ipc::Packet::Binary(batch(2, 3, 0, 200, true)))
        .await
        .unwrap();
    let frame = native_frames.try_recv().unwrap();
    assert_eq!(frame.parts.len(), 1);
    let part = &frame.parts[0];
    assert_eq!(
        (part.x, part.y, part.width, part.height, part.codec),
        (0, 0, 200, 200, 0)
    );
    assert_eq!(part.data.as_ref(), &frame.bytes[48..]);
    session.delivered("inline", 3);
    send("ack", json!({"seq":3})).unwrap();
    session.presented(41, 2, 3, true);
    session.presented(42, 1, 3, true);
    assert!(send("text", json!({"text":"blocked"})).is_err());
    assert!(ws.try_recv().is_err() && helper.try_recv().is_err());
    session.presented(42, 2, 3, true);
    session.presented(42, 2, 3, true);
    send("ack", json!({"seq":3})).unwrap();
    assert_eq!(
        helper.try_recv().unwrap(),
        json!({"type":"ack","payload":{"seq":3}})
    );
    assert!(helper.try_recv().is_err());
    let Output::Json(event) = ws.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(event["type"], "nativePresented");
    assert!(session.event_current("inline", &event));
    assert_eq!(
        event["payload"],
        json!({"seq":3,"epoch":2,"full":true,"backend":"DX12"})
    );
    assert!(ws.try_recv().is_err());
    session
        .receive(ipc::Packet::Binary(batch(2, 4, 3, 20, false)))
        .await
        .unwrap();
    assert_eq!(native_frames.try_recv().unwrap().seq, 4);
    session.fallback(&mut session.lock(), "device_lost");
    assert!(native_frames.is_closed());
    assert!(!session.event_current("inline", &event));
    let Output::Json(event) = ws.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(event["type"], "nativeFallback");
    assert_eq!(event["payload"]["reason"], "device_lost");
    assert_eq!(helper.try_recv().unwrap()["type"], "releaseAll");
    assert_eq!(helper.try_recv().unwrap()["type"], "refresh");
    session.presented(42, 2, 4, false);
    assert!(send("text", json!({"text":"blocked"})).is_err());
    assert!(helper.try_recv().is_err());
    session
        .receive(ipc::Packet::Binary(batch(3, 5, 0, 200, true)))
        .await
        .unwrap();
    assert!(matches!(ws.try_recv(), Ok(Output::Frame(_))));
    session.delivered("inline", 5);
    send("ack", json!({"seq":5})).unwrap();
    assert_eq!(helper.try_recv().unwrap()["payload"]["seq"], 5);
    send("text", json!({"text":"ok"})).unwrap();
    session.finish();
    db.close().await;
}

#[tokio::test]
async fn rdp_headless_never_offers_native_renderer() {
    let caps = capabilities(false).await;
    assert_eq!(caps["handover"], true);
    assert!(caps.get("nativeWindow").is_none());
    assert!(caps.get("audioPlaybackV1").is_none());
    assert!(caps.get("fileClipboardVersion").is_none());
    assert!(caps.get("fileClipboardToRemote").is_none());
    assert!(caps.get("fileClipboardFromRemote").is_none());
    assert_eq!(caps["dynamicResolution"], caps["available"]);
    assert_eq!(caps["clipboardDirections"], true);
    assert_eq!(caps["directoryDownload"], files::directories_enabled());
    assert!(!caps["renderers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r == "native-wgpu"));
}

mod cursor;
#[cfg(all(
    feature = "desktop",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod linux;
#[cfg(all(
    feature = "desktop",
    target_os = "macos",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod macos;
mod native_unix;
mod placement;
#[cfg(all(
    feature = "desktop",
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod unix;
mod windows;

#[test]
fn expected_host_requires_every_original_string_and_rejects_null() {
    let mut request = json!({"hostId":1,"width":800,"height":600});
    assert!(serde_json::from_value::<Create>(request.clone())
        .unwrap()
        .expected_host
        .is_none());
    for invalid in [
        Value::Null,
        json!({"addr":"example.invalid","port":3389,"username":"u","domain":""}),
        json!({"addr":"example.invalid","port":"3389","username":"u"}),
    ] {
        request["expectedHost"] = invalid;
        assert!(serde_json::from_value::<Create>(request.clone()).is_err());
    }
    request["expectedHost"] =
        json!({"addr":"example.invalid","port":"03389","username":"User","domain":""});
    let h = serde_json::from_value::<Create>(request)
        .unwrap()
        .expected_host
        .unwrap();
    assert!(h.matches("example.invalid", "03389", "User", ""));
    for (a, p, u, d) in [
        ("EXAMPLE.invalid", "03389", "User", ""),
        ("example.invalid", "3389", "User", ""),
        ("example.invalid", "03389", "user", ""),
        ("example.invalid", "03389", "User", "domain"),
    ] {
        assert!(!h.matches(a, p, u, d))
    }
}

#[test]
fn paste_feature_marker_handles_legacy_and_chunk_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture");
    let mut data = vec![0; 65532];
    std::fs::write(&path, &data).unwrap();
    assert!(!ipc::supports_paste(&path));
    data.extend_from_slice(ipc::PASTE_V1.as_bytes());
    std::fs::write(&path, &data).unwrap();
    assert!(ipc::supports_paste(&path));
    assert!(!ipc::has_marker(&path, ipc::SYNC_V1));
    data.extend_from_slice(ipc::SYNC_V1.as_bytes());
    std::fs::write(&path, &data).unwrap();
    assert!(ipc::has_marker(&path, ipc::SYNC_V1));
}
