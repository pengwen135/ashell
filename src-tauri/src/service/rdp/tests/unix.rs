//! Private transport only. No platform windows, remote desktop or credentials.
use super::*;
use std::{os::unix::net::UnixDatagram, process::Stdio};
use tokio::{
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};

fn fixture() -> (
    Arc<Session>,
    crate::service::rdp::commands::Receiver,
    mpsc::Receiver<Output>,
) {
    let (commands, helper) = crate::service::rdp::commands::channel(16);
    let (tx, ws) = mpsc::channel(16);
    let session = Arc::new(Session {
        sid: secret(),
        host: "example.test".into(),
        port: 3389,
        db: DbPool::connect_lazy("sqlite::memory:").unwrap(),
        sharing: Sharing::default(),
        drive: None,
        state: Mutex::new(State {
            view: Some(View {
                id: "inline".into(),
                key: "owner".into(),
                tx,
                cursor: Default::default(),
            }),
            started: true,
            ..Default::default()
        }),
        commands,
        start: Notify::new(),
        handover_change: Notify::new(),
        stop: watch::channel(false).0,
        exited: watch::channel(false).0,
        _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
    });
    (session, helper, ws)
}

fn event(kind: &str, payload: Value) -> ipc::Packet {
    ipc::Packet::Event(ipc::Event {
        kind: kind.into(),
        payload,
    })
}

fn output(ws: &mut mpsc::Receiver<Output>, kind: &str) -> Value {
    let Output::Json(msg) = ws.try_recv().unwrap() else {
        panic!("unexpected pixels")
    };
    assert_eq!(msg["type"], kind);
    msg["payload"].clone()
}

fn channel(s: &Session) -> UnixDatagram {
    let (parent, peer) = UnixDatagram::pair().unwrap();
    parent.set_nonblocking(true).unwrap();
    peer.set_nonblocking(true).unwrap();
    s.lock().shared.set_channel(parent);
    peer
}

async fn ready(s: &Session, ws: &mut mpsc::Receiver<Output>, version: Value) {
    s.receive(event(
        "ready",
        json!({"width":257,"height":201,"unixSharedFrames":version,"sharedFrames":1}),
    ))
    .await
    .unwrap();
    assert_eq!(output(ws, "ready"), json!({"width":257,"height":201}));
    assert!(!s.lock().shared.active());
}

#[tokio::test]
async fn unix_no_window_or_unsolicited_shared_frames() {
    assert!(!native::available().await);
    let caps = capabilities(true).await;
    assert!(caps.get("nativeWindow").is_none());
    assert!(caps["renderers"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v != "native-wgpu"));
    for version in [Value::Null, json!(true), json!(2), json!("1"), json!(1)] {
        let (s, mut commands, mut ws) = fixture();
        let _peer = (version != 1).then(|| channel(&s));
        ready(&s, &mut ws, version).await;
        assert!(!s.lock().shared.supported());
        assert!(s.bind_unix_frames("owner", 1).is_err());
        assert!(commands.try_recv().is_err());
    }
    let (s, mut commands, mut ws) = fixture();
    let peer = channel(&s);
    s.receive(event("ready", json!({"width":257,"height":201})))
        .await
        .unwrap();
    assert!(!s.lock().shared.supported());
    assert!(s.bind_unix_frames("owner", 1).is_err());
    assert!(commands.try_recv().is_err());
    assert_eq!(output(&mut ws, "ready"), json!({"width":257,"height":201}));
    drop(peer);
}

#[tokio::test]
async fn unix_host_fence_publishes_one_real_backend_receipt_and_no_cursor_pixels() {
    use native::{
        cursor::{Draw, Link},
        Layout, WindowKey,
    };
    let key = WindowKey {
        owner: 99,
        serial: 8,
    };
    let (s, mut commands, mut ws) = fixture();
    let peer = channel(&s);
    s.receive(event(
        "ready",
        json!({"width":200,"height":200,"unixSharedFrames":1,"cursor":1}),
    ))
    .await
    .unwrap();
    output(&mut ws, "ready");
    let (mut frames, mut changes, updates) = {
        let mut state = s.lock();
        assert!(state.reserve(key, "main", "inline", 1, 1));
        state.layout_pending = None;
        let frames = s.bind_unix_locked(&mut state, "owner", 1, key).unwrap();
        let changes = Link::bind(&mut state).unwrap();
        (
            frames,
            changes,
            state.view.as_ref().unwrap().cursor.subscribe(),
        )
    };
    assert_eq!(peer.recv(&mut [0; 20]).unwrap(), 20);
    s.receive(event("sharedBound", json!({"id":1})))
        .await
        .unwrap();
    for name in ["releaseAll", "sharedBind"] {
        assert_eq!(commands.try_recv().unwrap()["type"], name)
    }
    let mut output = super::super::cursor::CanvasOutput::new(ws, updates);
    s.receive(event(
        "cursor",
        json!({"epoch":2,"shape":{"kind":"hidden"},"position":null}),
    ))
    .await
    .unwrap();
    assert!(!s.lock().offers_native_cursor());
    let backend = if cfg!(target_os = "macos") {
        "Metal"
    } else {
        "Vulkan"
    };
    for seq in 1..=2 {
        let full = seq == 1;
        // Feed the same owned full/delta queue as the validated slot reader.
        let mut frame = Frame::parse(
            batch(2, seq, seq - 1, if full { 200 } else { 20 }, full),
            200,
            200,
        )
        .unwrap();
        frame.bytes = Bytes::new();
        {
            let mut state = s.lock();
            assert!(state.flow.offer(&frame));
            state.native.as_ref().unwrap().submit(frame).unwrap();
        }
        let frame = frames.next().await.unwrap();
        assert!(!s.canvas_pending("owner", seq));
        let mut foreign = frame.clone();
        foreign.parts[0].data = Bytes::copy_from_slice(&frame.parts[0].data);
        assert!(!frames.complete_on(&foreign, Some(backend)));
        let mut wrong = frame.clone();
        wrong.full = !frame.full;
        assert!(!frames.complete_on(&wrong, Some(backend)));
        assert!(commands.try_recv().is_err() && output.queue.try_recv().is_err());
        assert!(frames.complete_on(&frame, Some(backend)));
        assert!(!frames.complete_on(&frame, Some(backend)));
        assert_eq!(
            commands.try_recv().unwrap(),
            json!({"type":"ack","payload":{"seq":seq}})
        );
        assert!(commands.try_recv().is_err());
        let Output::Json(receipt) = output.queue.try_recv().unwrap() else {
            panic!("pixels on socket")
        };
        assert!(s.event_current("owner", &receipt));
        assert_eq!(receipt["type"], "nativePresented");
        assert_eq!(
            receipt["payload"],
            json!({"backend":backend,"epoch":2,"seq":seq,"full":full,"cursorVersion":1})
        );
        if full {
            let layout: Layout = serde_json::from_value(json!({
                "sid":"session","controlToken":"control","viewId":"inline",
                "revision":2,"visible":true,"x":0,"y":0,"width":200,"height":200,
                "cursorVersion":1,"pointer":{"epoch":2,"x":10,"y":20}
            }))
            .unwrap();
            {
                let mut state = s.lock();
                assert!(state.reserve(key, "main", "inline", 1, 2));
                state.layout_pending = None;
                state.apply_pointer(&layout, true);
            }
            let serial = *changes.borrow_and_update();
            assert!(matches!(
                s.lock().cursor_draw(key, 1, serial),
                Some(Draw::Present { epoch: 2, .. })
            ));
            s.cursor_completed(key, 1, serial, 2);
            let Output::Json(notice) = timeout(Duration::from_secs(1), output.recv())
                .await
                .unwrap()
                .unwrap()
            else {
                panic!("pixels on socket")
            };
            assert_eq!(notice["type"], "nativeCursor");
            assert_eq!(
                notice["payload"],
                json!({"epoch":2,"revision":2,"hideLocal":true})
            );
            assert!(s.event_current("owner", &notice));
            s.lock().blur_pointer(key);
            s.cursor_completed(key, 1, serial, 2);
            assert!(!s.event_current("owner", &notice));
            assert!(s.lock().flow.caught_up(1) && commands.try_recv().is_err());
        } else {
            s.refresh(&mut s.lock()).unwrap();
            assert!(!s.event_current("owner", &receipt));
            assert!(!s.lock().offers_native_cursor());
        }
    }
}

#[tokio::test]
async fn unix_window_loss_retires_only_the_exact_pending_pane() {
    use native::WindowKey;
    let key = WindowKey {
        owner: 44,
        serial: 8,
    };
    let reused = WindowKey { serial: 9, ..key };
    let (s, mut commands, mut ws) = fixture();
    let peer = channel(&s);
    s.receive(event(
        "ready",
        json!({"width":257,"height":200,"unixSharedFrames":1}),
    ))
    .await
    .unwrap();
    output(&mut ws, "ready");
    let mut frames = {
        let mut state = s.lock();
        s.bind_unix_locked(&mut state, "owner", 1, key).unwrap()
    };
    assert_eq!(peer.recv(&mut [0; 20]).unwrap(), 20);
    s.receive(event("sharedBound", json!({"id":1})))
        .await
        .unwrap();
    let mut frame = Frame::parse(batch(2, 1, 0, 257, true), 257, 200).unwrap();
    frame.bytes = Bytes::new();
    {
        let mut state = s.lock();
        assert!(state.flow.offer(&frame));
        state.native.as_ref().unwrap().submit(frame).unwrap();
    }
    let pending = frames.next().await.unwrap();
    s.window_lost(reused, true);
    assert!(s.lock().bound(1) && ws.try_recv().is_err());
    s.window_lost(key, false);
    assert_eq!(output(&mut ws, "nativeFallback")["reason"], "window_hidden");
    assert!(!frames.complete_on(&pending, Some("Metal")));
    assert!(!s.lock().shared.active());
    assert_eq!(s.lock().flow.epoch(), Some(3));
    assert!(frames.next().await.is_none());
    drop(frames);
    for name in ["releaseAll", "sharedBind", "releaseAll", "refresh"] {
        assert_eq!(commands.try_recv().unwrap()["type"], name);
    }
    assert!(commands.try_recv().is_err() && ws.try_recv().is_err());
}

#[tokio::test]
async fn unix_isolated_channels_bounded_rights_and_handover() {
    let (a, mut commands, mut ws) = fixture();
    let (b, mut other, mut other_ws) = fixture();
    let first = channel(&a);
    let second = channel(&b);
    ready(&a, &mut ws, json!(1)).await;
    ready(&b, &mut other_ws, json!(1)).await;
    assert!(a.bind_unix_frames("other", 1).is_err());
    assert!(a.bind_unix_frames("owner", 2).is_err());
    assert!(a.lock().shared.start(1, (8192, 8192), 2).is_err());
    let mut tag = [0; 20];
    assert_eq!(
        first.recv(&mut tag).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let mut frames = a.bind_unix_frames("owner", 1).unwrap();
    assert!(a.bind_unix_frames("owner", 1).is_err());
    assert_eq!(first.recv(&mut tag).unwrap(), 20);
    assert_eq!(u64::from_le_bytes(tag[..8].try_into().unwrap()), 1);
    assert_eq!(
        second.recv(&mut tag).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(other.try_recv().is_err());
    assert_eq!(commands.try_recv().unwrap()["type"], "releaseAll");
    assert_eq!(commands.try_recv().unwrap()["type"], "sharedBind");
    let (tx, mut preview) = mpsc::channel(4);
    a.begin_preview(
        &mut a.lock(),
        View {
            id: "guest".into(),
            key: "guest".into(),
            tx,
            cursor: Default::default(),
        },
        Instant::now(),
    )
    .unwrap();
    assert_eq!(output(&mut preview, "ready")["preview"], true);
    assert_eq!(output(&mut ws, "nativeFallback")["reason"], "handover");
    assert!(frames.next().await.is_none());
    assert!(!a.lock().shared.active());
    assert!(a.lock().shared.start(2, (257, 201), 4).is_err());
    a.receive(event("sharedBound", json!({"id":1})))
        .await
        .unwrap();
    a.receive(event("sharedFrame", json!({"id":1,"seq":1})))
        .await
        .unwrap();
    assert!(a.bind_unix_frames("owner", 1).is_err());
    assert!(a.bind_unix_frames("guest", 1).is_err());
    assert!(preview.try_recv().is_err() && ws.try_recv().is_err());
    assert_eq!(commands.try_recv().unwrap()["type"], "releaseAll");
    assert_eq!(commands.try_recv().unwrap()["type"], "refresh");
    assert!(commands.try_recv().is_err());
    drop(second);
    assert!(b.bind_unix_frames("owner", 1).is_err());
    assert_eq!(
        output(&mut other_ws, "nativeFallback")["reason"],
        "shared_mapping"
    );
    assert!(!b.lock().shared.active());
    assert_eq!(other.try_recv().unwrap()["type"], "releaseAll");
    assert_eq!(other.try_recv().unwrap()["type"], "refresh");
}

#[tokio::test]
async fn unix_corrupt_or_unpaired_notices_retire_without_ack() {
    for (kind, patch) in [
        ("sharedBound", json!({"id":2})),
        ("sharedBound", json!({"fd":4})),
        ("sharedFailed", json!({})),
        ("sharedFrame", json!({"seq":9})),
        ("sharedFrame", json!({"id":2})),
        ("sharedFrame", json!({"epoch":1})),
        ("sharedFrame", json!({"epoch":3})),
        ("sharedFrame", json!({"bytes":u32::MAX})),
        ("sharedFrame", json!({"parts":[[0,0,257,201,4,1028]]})),
        ("sharedFrame", json!({"path":"denied"})),
    ] {
        let (s, mut commands, mut ws) = fixture();
        let _peer = channel(&s);
        ready(&s, &mut ws, json!(1)).await;
        let mut frames = s.bind_unix_frames("owner", 1).unwrap();
        let mut p = json!({"id":1});
        if kind == "sharedFrame" {
            s.receive(event("sharedBound", p.clone())).await.unwrap();
            p = json!({"id":1,"epoch":2,"seq":1,"slot":0,"bytes":257*201*4,
                "base":0,"full":true,"crc32":0,"parts":[[0,0,257,201,0,1028]],"copyMicros":1});
        }
        p.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        s.receive(event(kind, p)).await.unwrap();
        assert!(!s.lock().shared.active());
        assert!(frames.next().await.is_none());
        assert!(!s.unix_frame_complete("owner", 1, 1, 2, 1));
        output(&mut ws, "nativeFallback");
        for name in ["releaseAll", "sharedBind", "releaseAll", "refresh"] {
            assert_eq!(commands.try_recv().unwrap()["type"], name);
        }
        assert!(commands.try_recv().is_err());
    }
}

#[tokio::test]
async fn unix_unexpected_canvas_batch_forces_clean_rebase() {
    let (s, mut commands, mut ws) = fixture();
    let _peer = channel(&s);
    s.receive(event(
        "ready",
        json!({"width":200,"height":200,"unixSharedFrames":1}),
    ))
    .await
    .unwrap();
    output(&mut ws, "ready");
    let mut worker = s.bind_unix_frames("owner", 1).unwrap();
    s.receive(ipc::Packet::Binary(batch(1, 1, 0, 200, true)))
        .await
        .unwrap();
    assert!(s.lock().shared.active());
    s.receive(event("sharedBound", json!({"id":1})))
        .await
        .unwrap();
    s.receive(ipc::Packet::Binary(batch(2, 2, 0, 200, true)))
        .await
        .unwrap();
    assert!(worker.next().await.is_none());
    assert_eq!(
        output(&mut ws, "nativeFallback")["reason"],
        "shared_transport"
    );
    assert!(ws.try_recv().is_err());
    for name in ["releaseAll", "sharedBind", "releaseAll", "refresh"] {
        assert_eq!(commands.try_recv().unwrap()["type"], name);
    }
    s.receive(ipc::Packet::Binary(batch(3, 3, 0, 200, true)))
        .await
        .unwrap();
    assert!(s.canvas_pending("owner", 3));
}

#[tokio::test]
async fn unix_worker_drop_releases_idle_binding_and_fences_old_notices() {
    let (s, mut commands, mut ws) = fixture();
    let peer = channel(&s);
    ready(&s, &mut ws, json!(1)).await;
    let frames = s.bind_unix_frames("owner", 1).unwrap();
    assert_eq!(peer.recv(&mut [0; 20]).unwrap(), 20);
    s.receive(event("sharedBound", json!({"id":1})))
        .await
        .unwrap();
    drop(frames);
    assert!(!s.lock().shared.active());
    assert_eq!(output(&mut ws, "nativeFallback")["reason"], "unix_detach");
    assert!(s.lock().shared.start(1, (257, 201), 4).is_err());
    let _next = s.bind_unix_frames("owner", 1).unwrap();
    assert_eq!(peer.recv(&mut [0; 20]).unwrap(), 20);
    s.receive(event("sharedFrame", json!({"id":1,"seq":1})))
        .await
        .unwrap();
    s.receive(event("sharedBound", json!({"id":2})))
        .await
        .unwrap();
    assert!(s.lock().bound(2));
    assert!(!s.unix_frame_complete("owner", 1, 1, 2, 1));
    for name in [
        "releaseAll",
        "sharedBind",
        "releaseAll",
        "refresh",
        "releaseAll",
        "sharedBind",
    ] {
        assert_eq!(commands.try_recv().unwrap()["type"], name);
    }
    assert!(commands.try_recv().is_err() && ws.try_recv().is_err());
}

async fn flush(
    commands: &mut crate::service::rdp::commands::Receiver,
    input: &mut ChildStdin,
    kinds: &[&str],
) {
    for kind in kinds {
        let cmd = commands.try_recv().unwrap();
        assert_eq!(cmd["type"], *kind);
        if *kind == "sharedBind" {
            let p = cmd["payload"].as_object().unwrap();
            assert_eq!(p.len(), 4);
            assert!(["id", "width", "height", "epoch"]
                .iter()
                .all(|k| p.contains_key(*k)));
        }
        ipc::write(input, cmd).await.unwrap();
    }
    assert!(commands.try_recv().is_err());
}

async fn read_event(out: &mut ChildStdout, kind: &str) -> Value {
    let ipc::Packet::Event(e) = ipc::read(out).await.unwrap() else {
        panic!("unexpected pipe frame")
    };
    assert_eq!(e.kind, kind);
    assert!(serde_json::to_vec(&e.payload).unwrap().len() < 512);
    e.payload
}

#[tokio::test]
#[ignore = "requires absolute ASHELL_RDP_TEST_PEER path to the matching Go/cgo test binary"]
async fn rdp_unix_shared_cross_process() {
    timeout(Duration::from_secs(30), cross_process())
        .await
        .unwrap();
}

async fn cross_process() {
    let path = std::path::PathBuf::from(std::env::var_os("ASHELL_RDP_TEST_PEER").unwrap());
    assert!(path.is_absolute());
    let app = tempfile::tempdir().unwrap();
    let db = app.path().join("test.db");
    let scratch = cleanup::LeasedDir::scratch(&db).unwrap();
    let drive = cleanup::LeasedDir::drive(&db).unwrap();
    let roots = [scratch.path().to_owned(), drive.path().to_owned()];
    let guards = vec![scratch.child_guard().unwrap(), drive.child_guard().unwrap()];
    let mut cmd = Command::new(path);
    cmd.arg("-test.run=^TestUnixSharedPipePeer$")
        .env_clear()
        .env("ASHELL_RDP_TEST_PIPE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let socket = shared::prepare_child(&mut cmd).unwrap();
    let mut child = ipc::spawn_guarded(cmd, guards).unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut out = child.stdout.take().unwrap();
    let (s, mut commands, mut ws) = fixture();
    s.lock().shared.set_channel(socket);
    let p = read_event(&mut out, "ready").await;
    assert_eq!(p["unixSharedFrames"], 1);
    s.receive(event("ready", p)).await.unwrap();
    assert_eq!(output(&mut ws, "ready"), json!({"width":257,"height":201}));
    drop(scratch);
    drop(drive);
    cleanup::recover(&db);
    let mut worker = s.bind_unix_frames("owner", 1).unwrap();
    flush(&mut commands, &mut input, &["releaseAll", "sharedBind"]).await;
    assert!(s.lock().shared.start(2, (257, 201), 3).is_err());
    let p = read_event(&mut out, "sharedBound").await;
    s.receive(event("sharedBound", p)).await.unwrap();
    let p = read_event(&mut out, "sharedFrame").await;
    s.receive(event("sharedFrame", p)).await.unwrap();
    let first = worker.next().await.unwrap();
    assert!(first.full && first.bytes.is_empty());
    assert_eq!(
        (first.epoch, first.seq, first.base, first.parts.len()),
        (2, 1, 0, 1)
    );
    let data = &first.parts[0].data;
    assert_eq!(&data[1028..1032], &[0, 1, 75, 255]);
    assert_eq!(&data[data.len() - 4..], &[0, 200, 75, 255]);
    assert!(roots.iter().all(|p| p.exists()));
    flush(&mut commands, &mut input, &["sharedRelease"]).await;
    assert!(!s.lock().flow.interactive());
    assert!(!s.canvas_pending("owner", 1));
    for (key, generation, id, epoch, seq) in [
        ("other", 1, 1, 2, 1),
        ("owner", 2, 1, 2, 1),
        ("owner", 1, 2, 2, 1),
        ("owner", 1, 1, 3, 1),
        ("owner", 1, 1, 2, 2),
    ] {
        assert!(!s.unix_frame_complete(key, generation, id, epoch, seq));
    }
    assert!(commands.try_recv().is_err());
    let mut foreign = first.clone();
    foreign.parts[0].data = Bytes::copy_from_slice(data);
    assert!(!worker.complete(&foreign));
    assert!(worker.complete(&first));
    assert!(!worker.complete(&first));
    flush(&mut commands, &mut input, &["ack"]).await;
    let p = read_event(&mut out, "sharedFrame").await;
    assert_eq!(p["parts"], json!([[256, 128, 1, 73, 0, 4]]));
    s.receive(event("sharedFrame", p)).await.unwrap();
    let delta = worker.next().await.unwrap();
    assert!(!delta.full);
    assert_eq!((delta.epoch, delta.seq, delta.base), (2, 2, 1));
    assert_eq!(&delta.parts[0].data[288..], &[66, 200, 75, 255]);
    assert_eq!(&data[..4], &[0, 0, 75, 255]);
    flush(&mut commands, &mut input, &["sharedRelease"]).await;
    s.refresh(&mut s.lock()).unwrap();
    assert!(!worker.complete(&delta));
    flush(&mut commands, &mut input, &["releaseAll", "sharedRefresh"]).await;
    let old = read_event(&mut out, "sharedFrame").await;
    assert_eq!(old["seq"], 3);
    s.refresh(&mut s.lock()).unwrap();
    flush(&mut commands, &mut input, &["releaseAll", "sharedRefresh"]).await;
    s.receive(event("sharedFrame", old)).await.unwrap();
    flush(&mut commands, &mut input, &["sharedRelease"]).await;
    let mut corrupt = read_event(&mut out, "sharedFrame").await;
    assert_eq!(corrupt["epoch"], 4);
    corrupt["crc32"] = json!(corrupt["crc32"].as_u64().unwrap() ^ 1);
    s.receive(event("sharedFrame", corrupt)).await.unwrap();
    assert!(worker.next().await.is_none());
    assert_eq!(
        output(&mut ws, "nativeFallback")["reason"],
        "shared_invalid"
    );
    flush(&mut commands, &mut input, &["releaseAll", "refresh"]).await;
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    let Output::Frame(canvas) = ws.try_recv().unwrap() else {
        panic!("no fallback")
    };
    assert!(canvas.full && !canvas.bytes.is_empty());
    assert_eq!((canvas.epoch, canvas.seq), (5, 5));
    let mut next = s.bind_unix_frames("owner", 1).unwrap();
    flush(&mut commands, &mut input, &["releaseAll", "sharedBind"]).await;
    for kind in ["sharedBound", "sharedFrame"] {
        let p = read_event(&mut out, kind).await;
        assert_eq!(p["id"], 2);
        s.receive(event(kind, p)).await.unwrap();
    }
    let frame = next.next().await.unwrap();
    flush(&mut commands, &mut input, &["sharedRelease"]).await;
    ipc::write(
        &mut input,
        json!({"type":"resize","payload":{"width":300,"height":220}}),
    )
    .await
    .unwrap();
    s.receive(ipc::read(&mut out).await.unwrap()).await.unwrap();
    assert_eq!(output(&mut ws, "resize"), json!({"width":300,"height":220}));
    assert!(!next.complete(&frame));
    assert!(next.next().await.is_none());
    let mut last = s.bind_unix_frames("owner", 1).unwrap();
    flush(&mut commands, &mut input, &["releaseAll", "sharedBind"]).await;
    for kind in ["sharedBound", "sharedFrame"] {
        let p = read_event(&mut out, kind).await;
        assert_eq!(p["id"], 3);
        s.receive(event(kind, p)).await.unwrap();
    }
    let frame = last.next().await.unwrap();
    assert_eq!(frame.parts[0].data.len(), 300 * 220 * 4);
    drop(input);
    assert!(child.wait().await.unwrap().success());
    s.finish();
    assert!(!last.complete(&frame));
    assert!(!s.lock().shared.supported());
    assert!(last.next().await.is_none());
    cleanup::recover(&db);
    while roots.iter().any(|root| root.exists()) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
