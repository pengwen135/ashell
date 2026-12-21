use super::super::{
    attach,
    cursor::{CanvasOutput, Cursor, Shape},
};
use super::*;

fn fixture() -> (Arc<Session>, mpsc::Receiver<Value>, mpsc::Receiver<Output>) {
    let (commands, rx) = mpsc::channel(16);
    let (tx, output) = mpsc::channel(16);
    let session = Arc::new(Session {
        sid: secret(),
        host: "cursor.invalid".into(),
        port: 3389,
        db: sqlx::SqlitePool::connect_lazy("sqlite::memory:").unwrap(),
        sharing: Sharing::default(),
        drive: None,
        state: Mutex::new(State {
            started: true,
            view: Some(View {
                key: "owner".into(),
                id: "primary".into(),
                tx,
                cursor: Default::default(),
            }),
            ..Default::default()
        }),
        commands,
        start: Notify::new(),
        handover_change: Notify::new(),
        stop: watch::channel(false).0,
        exited: watch::channel(false).0,
        _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
    });
    (session, rx, output)
}

async fn event(s: &Session, kind: &str, p: Value) {
    let mut wire = vec![];
    ipc::write(&mut wire, json!({"type":kind,"payload":p}))
        .await
        .unwrap();
    s.receive(ipc::read(&mut wire.as_slice()).await.unwrap())
        .await
        .unwrap();
}

async fn frame(s: &Session, key: &str, epoch: u32, seq: u32) {
    s.receive(ipc::Packet::Binary(batch(epoch, seq, 0, 200, true)))
        .await
        .unwrap();
    s.delivered(key, seq);
    s.acknowledge(&mut s.lock(), seq).unwrap();
}

fn image() -> Value {
    // Same vector as Go TestCursorWireThrottleAndReplay.
    json!({"epoch":1,"position":null,"shape":{"height":1,"hotX":1,"hotY":0,
        "kind":"rgba","pixels":"AQIDBAUGBwg=","width":2}})
}

#[tokio::test]
async fn private_negotiation_and_position_do_not_change_ack_or_fifo() {
    for version in [None, Some(2), Some(1)] {
        let (s, mut cmd, mut out) = fixture();
        event(&s, "cursor", image()).await;
        let mut ready = json!({"width":200,"height":200});
        if let Some(v) = version {
            ready["cursor"] = json!(v);
        }
        event(&s, "ready", ready).await;
        let Output::Json(msg) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(msg["payload"], json!({"width":200,"height":200}));
        event(&s, "cursor", image()).await;
        event(&s, "cursor", json!({"epoch":1,"position":{"x":19,"y":0}})).await;
        assert!(s.cursor_snapshot("owner", 1, 1).is_none());
        assert!(cmd.try_recv().is_err() && out.try_recv().is_err());
        frame(&s, "owner", 1, 1).await;
        let snapshot = s.cursor_snapshot("owner", 1, 1);
        assert_eq!(
            snapshot,
            (version == Some(1)).then_some(Cursor {
                position: Some((19, 0)),
                shape: Shape::Rgba {
                    width: 2,
                    height: 1,
                    hot_x: 1,
                    hot_y: 0,
                    pixels: Bytes::from_static(&[1, 2, 3, 4, 5, 6, 7, 8])
                }
            })
        );
        assert_eq!(
            cmd.try_recv().unwrap(),
            json!({"type":"ack","payload":{"seq":1}})
        );
        assert!(matches!(out.try_recv(), Ok(Output::Frame(_))));
        assert!(cmd.try_recv().is_err() && out.try_recv().is_err());
        assert!(s.cursor_snapshot("owner", 2, 1).is_none());
        assert!(s.cursor_snapshot("owner", 1, 2).is_none());
        assert!(s.cursor_snapshot("other", 1, 1).is_none());
        s.finish();
        assert!(s.cursor_snapshot("owner", 1, 1).is_none());
        assert!(s.lock().flow.cursor.is_none());
    }
}

#[tokio::test]
async fn malformed_cursor_falls_back_and_next_shape_recovers() {
    let (s, mut cmd, _out) = fixture();
    event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
    frame(&s, "owner", 1, 1).await;
    cmd.try_recv().unwrap();
    let mut bad = vec![
        Value::Null,
        json!({"epoch":1,"position":{"x":200,"y":0}}),
        json!({"epoch":1,"position":{"x":1,"y":-1}}),
        json!({"epoch":1,"position":null,"shape":{"kind":"hidden","pixels":""}}),
        json!({"epoch":1,"position":null,"shape":{"kind":"unknown"}}),
    ];
    for (field, v) in [
        ("width", json!(0)),
        ("height", json!(97)),
        ("hotX", json!(2)),
        ("hotY", json!(1)),
        ("pixels", json!("AAAAAAAAAAAA")),
        ("pixels", json!("!QIDBAUGBwg=")),
        ("pixels", json!("A".repeat(49156))),
    ] {
        let mut p = image();
        p["shape"][field] = v;
        bad.push(p);
    }
    for p in bad {
        event(&s, "cursor", image()).await;
        assert!(matches!(
            s.cursor_snapshot("owner", 1, 1).unwrap().shape,
            Shape::Rgba { .. }
        ));
        event(&s, "cursor", p).await;
        assert_eq!(s.cursor_snapshot("owner", 1, 1), Some(Cursor::default()));
        assert!(s.lock().flow.interactive() && cmd.try_recv().is_err());
    }
    event(
        &s,
        "cursor",
        json!({"epoch":1,"position":null,"shape":{"kind":"hidden"}}),
    )
    .await;
    event(
        &s,
        "cursor",
        json!({"epoch":2,"position":null,"shape":{"kind":"default"}}),
    )
    .await;
    assert_eq!(
        s.cursor_snapshot("owner", 1, 1).unwrap().shape,
        Shape::Hidden
    );
    event(&s, "resize", json!({"width":200,"height":200})).await;
    event(&s, "cursor", image()).await;
    assert!(s.cursor_snapshot("owner", 1, 1).is_none());
    frame(&s, "owner", 2, 2).await;
    assert_eq!(s.cursor_snapshot("owner", 1, 2), Some(Cursor::default()));
}

#[tokio::test]
async fn detached_socket_cannot_read_or_restore_an_old_overlay() {
    let (s, _cmd, _out) = fixture();
    event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
    frame(&s, "owner", 1, 1).await;
    event(&s, "cursor", image()).await;
    s.detach("owner");
    event(&s, "cursor", image()).await;
    assert_eq!(s.lock().flow.cursor, Some(Cursor::default()));
    let ticket = Ticket::new(Some("primary".into()), 1);
    let token = ticket.token.clone();
    s.lock().ticket = Some(ticket);
    SESSIONS.lock().unwrap().insert(s.sid.clone(), s.clone());
    let (_, key, mut resumed) = attach(&token, "primary".into()).unwrap();
    next_json(&mut resumed, "ready").await;
    event(&s, "cursor", image()).await;
    assert!(s.cursor_snapshot(&key, 1, 2).is_none());
    frame(&s, &key, 2, 2).await;
    assert!(matches!(resumed.recv().await, Some(Output::Frame(_))));
    assert_eq!(s.cursor_snapshot(&key, 1, 2), Some(Cursor::default()));
    let mut replay = image();
    replay["epoch"] = json!(2);
    event(&s, "cursor", replay.clone()).await;
    let notice = next_json(&mut resumed, "cursor").await;
    assert_eq!(notice["payload"], replay);
    assert!(s.event_current(&key, &notice));
    assert!(!s.event_current("owner", &notice));
    assert!(matches!(
        s.cursor_snapshot(&key, 1, 2).unwrap().shape,
        Shape::Rgba { .. }
    ));
    assert!(s.cursor_snapshot("owner", 1, 2).is_none());
    s.finish();
}

#[tokio::test]
async fn cursor_replay_is_scoped_to_the_acknowledged_owner() {
    let (s, _cmd, out) = fixture();
    let mut home = canvas(&s, out);
    event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
    frame(&s, "owner", 1, 1).await;
    event(&s, "cursor", image()).await;
    next_json(&mut home, "ready").await;
    assert!(matches!(home.recv().await, Some(Output::Frame(_))));
    let old = next_json(&mut home, "cursor").await;
    let (tx, queue) = mpsc::channel(8);
    let (cursor, updates) = watch::channel(None);
    let mut guest = CanvasOutput::new(queue, updates);
    s.begin_preview(
        &mut s.lock(),
        View {
            key: "other".into(),
            id: "guest".into(),
            tx,
            cursor,
        },
        Instant::now(),
    )
    .unwrap();
    assert!(s.cursor_snapshot("owner", 1, 1).is_none());
    assert_eq!(s.lock().flow.cursor, Some(Cursor::default()));
    event(
        &s,
        "cursor",
        json!({"epoch":2,"position":{"x":199,"y":199},"shape":{"kind":"hidden"}}),
    )
    .await;
    event(&s, "cursor", image()).await;
    s.receive(ipc::Packet::Binary(batch(2, 2, 0, 200, true)))
        .await
        .unwrap();
    assert!(!s.event_current("owner", &old));
    next_json(&mut guest, "ready").await;
    assert!(matches!(guest.recv().await, Some(Output::Frame(_))));
    silent(&mut guest).await;
    assert!(s.cursor_snapshot("other", 1, 2).is_none());
    s.delivered("other", 2);
    s.preview_ack(&mut s.lock(), 2).unwrap();
    next_json(&mut guest, "ownership").await;
    let first = next_json(&mut guest, "cursor").await;
    assert_eq!(first["generation"], 2);
    assert_eq!(
        first["payload"],
        json!({"epoch":2,"position":{"x":199,"y":199},"shape":{"kind":"hidden"}})
    );
    assert!(s.event_current("other", &first));
    assert!(!s.event_current("owner", &first));
    assert!(matches!(home.recv().await, Some(Output::Frame(_))));
    next_json(&mut home, "ownership").await;
    event(&s, "cursor", json!({"epoch":2,"position":null})).await;
    next_json(&mut guest, "cursor").await;
    silent(&mut home).await;
    assert!(s.cursor_snapshot("owner", 1, 2).is_none());
    assert!(s.cursor_snapshot("owner", 2, 2).is_none());
    assert!(s.cursor_snapshot("other", 1, 2).is_none());
    assert_eq!(
        s.cursor_snapshot("other", 2, 2),
        Some(Cursor {
            shape: Shape::Hidden,
            position: None
        })
    );
    s.detach("other");
    assert!(!s.event_current("other", &first));
    assert!(s.cursor_snapshot("other", 2, 2).is_none());
    // The dormant socket is reused as a read-only preview on return.
    next_json(&mut home, "ready").await;
    let mut latest = image();
    latest["epoch"] = json!(3);
    event(&s, "cursor", latest.clone()).await;
    s.receive(ipc::Packet::Binary(batch(3, 3, 0, 200, true)))
        .await
        .unwrap();
    assert!(matches!(home.recv().await, Some(Output::Frame(_))));
    silent(&mut home).await;
    s.delivered("owner", 3);
    s.preview_ack(&mut s.lock(), 3).unwrap();
    next_json(&mut home, "ownership").await;
    let restored = next_json(&mut home, "cursor").await;
    assert_eq!(restored["generation"], 3);
    assert_eq!(restored["payload"], latest);
    assert!(s.event_current("owner", &restored));
    assert!(!s.event_current("owner", &old));
    assert!(!s.event_current("other", &restored));
}

fn canvas(s: &Session, queue: mpsc::Receiver<Output>) -> CanvasOutput {
    let updates = s.lock().view.as_ref().unwrap().cursor.subscribe();
    CanvasOutput::new(queue, updates)
}

async fn next_json(output: &mut CanvasOutput, kind: &str) -> Value {
    let Some(Output::Json(event)) = tokio::time::timeout(Duration::from_secs(2), output.recv())
        .await
        .unwrap()
    else {
        panic!("expected {kind}")
    };
    assert_eq!(event["type"], kind);
    event
}

async fn silent(output: &mut CanvasOutput) {
    assert!(
        tokio::time::timeout(Duration::from_millis(25), output.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn axum_canvas_sends_the_latest_cursor_on_a_static_desktop() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    async fn send(stream: &mut TcpStream, p: Value) {
        let data = serde_json::to_vec(&p).unwrap();
        let mut frame = vec![0x81];
        if data.len() < 126 {
            frame.push(0x80 | data.len() as u8);
        } else {
            frame.push(0xfe);
            frame.extend_from_slice(&(data.len() as u16).to_be_bytes());
        }
        let mask = rand::random::<[u8; 4]>();
        frame.extend(mask);
        frame.extend(data.iter().enumerate().map(|(i, b)| *b ^ mask[i % 4]));
        stream.write_all(&frame).await.unwrap();
    }

    async fn read(stream: &mut TcpStream, opcode: u8) -> Vec<u8> {
        assert_eq!(stream.read_u8().await.unwrap(), 0x80 | opcode);
        let len = match stream.read_u8().await.unwrap() {
            126 => u64::from(stream.read_u16().await.unwrap()),
            127 => stream.read_u64().await.unwrap(),
            n => u64::from(n),
        };
        assert!(len <= 200_000);
        let mut bytes = vec![0; len as usize];
        stream.read_exact(&mut bytes).await.unwrap();
        bytes
    }

    let (s, mut cmd, _) = fixture();
    let ticket = Ticket::new(Some("primary".into()), 1);
    let token = ticket.token.clone();
    {
        let mut state = s.lock();
        state.view = None;
        state.started = false;
        state.ticket = Some(ticket);
    }
    SESSIONS.lock().unwrap().insert(s.sid.clone(), s.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app =
        axum::Router::new().route("/stream", axum::routing::get(crate::handlers::rdp::stream));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let mut ws = TcpStream::connect(addr).await.unwrap();
        let request = format!(
            "GET /stream HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        ws.write_all(request.as_bytes()).await.unwrap();
        let mut header = vec![];
        while !header.ends_with(b"\r\n\r\n") {
            assert!(header.len() < 8192);
            header.push(ws.read_u8().await.unwrap());
        }
        assert!(header.starts_with(b"HTTP/1.1 101"));
        send(
            &mut ws,
            json!({"type":"attach","viewId":"primary","ticket":token}),
        )
        .await;
        s.start.notified().await;
        event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
        event(&s, "cursor", image()).await;
        let ready: Value = serde_json::from_slice(&read(&mut ws, 1).await).unwrap();
        assert_eq!(ready["payload"], json!({"width":200,"height":200}));
        let bytes = batch(1, 1, 0, 200, true);
        s.receive(ipc::Packet::Binary(bytes.clone())).await.unwrap();
        assert_eq!(read(&mut ws, 2).await, bytes);
        send(
            &mut ws,
            json!({"version":1,"sid":s.sid,"viewId":"primary","generation":1,
            "requestId":1,"type":"ack","payload":{"seq":1}}),
        )
        .await;
        assert_eq!(
            cmd.recv().await.unwrap(),
            json!({"type":"ack","payload":{"seq":1}})
        );
        let first: Value = serde_json::from_slice(&read(&mut ws, 1).await).unwrap();
        assert_eq!(first["type"], "cursor");
        assert_eq!(first["payload"], image());
        event(&s, "cursor", json!({"epoch":1,"position":{"x":11,"y":12}})).await;
        let moved: Value = serde_json::from_slice(&read(&mut ws, 1).await).unwrap();
        assert_eq!(moved["type"], "cursor");
        assert_eq!(moved["payload"]["position"], json!({"x":11,"y":12}));
        assert_eq!(moved["payload"]["shape"], image()["shape"]);
        assert!(cmd.try_recv().is_err());
    })
    .await;
    s.finish();
    server.abort();
    result.unwrap();
}

#[tokio::test]
async fn first_ack_and_idle_updates_are_self_contained_and_deduplicated() {
    let (s, mut cmd, queue) = fixture();
    let mut out = canvas(&s, queue);
    event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
    next_json(&mut out, "ready").await;
    event(&s, "cursor", image()).await;
    s.receive(ipc::Packet::Binary(batch(1, 1, 0, 200, true)))
        .await
        .unwrap();
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    s.acknowledge(&mut s.lock(), 1).unwrap();
    silent(&mut out).await;
    s.delivered("owner", 1);
    s.acknowledge(&mut s.lock(), 1).unwrap();
    let first = next_json(&mut out, "cursor").await;
    assert!(s.event_current("owner", &first));
    assert_eq!(first["payload"], image());
    assert_eq!(first["sid"], s.sid);
    assert_eq!(first["viewId"], "primary");
    assert_eq!(first["generation"], 1);
    assert_eq!(first["version"], 1);
    assert!(first["requestId"].is_string());
    assert_eq!(
        cmd.try_recv().unwrap(),
        json!({"type":"ack","payload":{"seq":1}})
    );
    event(&s, "cursor", image()).await;
    silent(&mut out).await;
    // No new desktop frame. A pending socket read must wake on the position delta alone.
    let (moved, ()) = tokio::join!(next_json(&mut out, "cursor"), async {
        tokio::task::yield_now().await;
        event(&s, "cursor", json!({"epoch":1,"position":{"x":199,"y":0}})).await;
    });
    let mut expected = image();
    expected["position"] = json!({"x":199,"y":0});
    assert_eq!(moved["payload"], expected);
    assert!(!s.event_current("owner", &first));
    assert!(s.event_current("owner", &moved));
    for (field, val) in [
        ("sid", json!("wrong")),
        ("viewId", json!("other")),
        ("generation", json!(2)),
        ("requestId", json!("old")),
    ] {
        let mut wrong = moved.clone();
        wrong[field] = val;
        assert!(!s.event_current("owner", &wrong));
    }
    let mut stale = moved.clone();
    stale["payload"]["epoch"] = json!(2);
    assert!(!s.event_current("owner", &stale));
    event(&s, "cursor", json!({"epoch":1,"position":{"x":200,"y":0}})).await;
    assert_eq!(
        next_json(&mut out, "cursor").await["payload"],
        json!({"epoch":1,"shape":{"kind":"default"},"position":null})
    );
    assert!(cmd.try_recv().is_err());
}

#[tokio::test]
async fn refresh_discards_unread_shapes_and_replays_the_new_epoch_after_ack() {
    let (s, mut cmd, queue) = fixture();
    let mut out = canvas(&s, queue);
    event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
    event(&s, "cursor", image()).await;
    frame(&s, "owner", 1, 1).await;
    next_json(&mut out, "ready").await;
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    assert_eq!(cmd.try_recv().unwrap()["type"], "ack");
    s.refresh(&mut s.lock()).unwrap();
    assert_eq!(cmd.try_recv().unwrap()["type"], "releaseAll");
    assert_eq!(cmd.try_recv().unwrap()["type"], "refresh");
    silent(&mut out).await;
    let mut replay = image();
    replay["epoch"] = json!(2);
    event(&s, "cursor", replay.clone()).await;
    event(
        &s,
        "cursor",
        json!({"epoch":1,"shape":{"kind":"hidden"},"position":null}),
    )
    .await;
    silent(&mut out).await;
    frame(&s, "owner", 2, 2).await;
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    let notice = next_json(&mut out, "cursor").await;
    assert_eq!(notice["payload"], replay);
    assert!(s.event_current("owner", &notice));
    event(&s, "resize", json!({"width":400,"height":200})).await;
    assert!(!s.event_current("owner", &notice));
    next_json(&mut out, "resize").await;
    event(&s, "cursor", replay).await;
    silent(&mut out).await;
}

#[tokio::test]
async fn max_rgba_survives_deltas_but_not_an_unannounced_epoch_change() {
    let (s, _cmd, queue) = fixture();
    let mut out = canvas(&s, queue);
    event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
    next_json(&mut out, "ready").await;
    let max = json!({"epoch":1,"position":{"x":0,"y":0},"shape":{
        "kind":"rgba","width":96,"height":96,"hotX":95,"hotY":95,
        "pixels":"+/8A".repeat(12288)
    }});
    event(&s, "cursor", max.clone()).await;
    frame(&s, "owner", 1, 1).await;
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    let first = next_json(&mut out, "cursor").await;
    assert_eq!(first["payload"], max);
    s.receive(ipc::Packet::Binary(batch(1, 2, 1, 20, false)))
        .await
        .unwrap();
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    s.delivered("owner", 2);
    s.acknowledge(&mut s.lock(), 2).unwrap();
    event(&s, "cursor", max.clone()).await;
    silent(&mut out).await;
    event(&s, "cursor", json!({"epoch":1,"position":null})).await;
    s.receive(ipc::Packet::Binary(batch(2, 3, 0, 200, true)))
        .await
        .unwrap();
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    event(&s, "cursor", max).await;
    silent(&mut out).await;
    s.delivered("owner", 3);
    s.acknowledge(&mut s.lock(), 3).unwrap();
    assert!(!s.event_current("owner", &first));
    assert_eq!(
        next_json(&mut out, "cursor").await["payload"],
        json!({"epoch":2,"position":null,"shape":{"kind":"default"}})
    );
}

#[tokio::test]
async fn congested_canvas_keeps_every_control_and_only_the_latest_cursor() {
    let (s, _cmd, queue) = fixture();
    let mut out = canvas(&s, queue);
    event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
    frame(&s, "owner", 1, 1).await;
    next_json(&mut out, "ready").await;
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    event(&s, "cursor", image()).await;
    for seq in 0..16 {
        s.emit(&s.lock(), "error", json!({"seq":seq}));
    }
    for i in 0..1000 {
        event(
            &s,
            "cursor",
            json!({"epoch":1,"position":{"x":i%200,"y":i/200}}),
        )
        .await;
    }
    assert!(!*s.stop.borrow());
    for seq in 0..16 {
        assert_eq!(next_json(&mut out, "error").await["payload"]["seq"], seq);
    }
    let last = next_json(&mut out, "cursor").await;
    assert!(s.event_current("owner", &last));
    assert_eq!(last["payload"]["shape"], image()["shape"]);
    assert_eq!(last["payload"]["position"], json!({"x":199,"y":4}));
    silent(&mut out).await;
}

#[tokio::test]
async fn old_helpers_and_native_bindings_are_silent_on_canvas() {
    let (s, _cmd, queue) = fixture();
    let mut out = canvas(&s, queue);
    event(&s, "ready", json!({"width":200,"height":200})).await;
    frame(&s, "owner", 1, 1).await;
    event(&s, "cursor", image()).await;
    next_json(&mut out, "ready").await;
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    silent(&mut out).await;
    event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
    event(&s, "cursor", image()).await;
    frame(&s, "owner", 1, 2).await;
    next_json(&mut out, "ready").await;
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    let old = next_json(&mut out, "cursor").await;
    let (frames, _native) = mpsc::channel(1);
    s.lock().native = Some(native::Binding {
        window: native::WindowKey {
            owner: 42,
            serial: 1,
        },
        id: 42,
        frames,
    });
    assert!(!s.event_current("owner", &old));
    event(
        &s,
        "cursor",
        json!({"epoch":1,"shape":{"kind":"hidden"},"position":null}),
    )
    .await;
    silent(&mut out).await;
    s.fallback(&mut s.lock(), "device_lost");
    next_json(&mut out, "nativeFallback").await;
    event(&s, "cursor", image()).await;
    let replay = json!({"epoch":2,"shape":{"kind":"hidden"},"position":null});
    event(&s, "cursor", replay.clone()).await;
    silent(&mut out).await;
    frame(&s, "owner", 2, 3).await;
    assert!(matches!(out.recv().await, Some(Output::Frame(_))));
    let restored = next_json(&mut out, "cursor").await;
    assert_eq!(restored["payload"], replay);
    assert!(s.event_current("owner", &restored));
    assert!(!s.event_current("owner", &old));
}

mod native_overlay {
    use super::*;
    use native::{
        cursor::{Draw, Link},
        Binding, Layout, WindowKey,
    };

    const MAIN: WindowKey = WindowKey {
        owner: 12,
        serial: 1,
    };
    const OTHER: WindowKey = WindowKey {
        owner: 12,
        serial: 2,
    };

    fn layout(revision: u64, version: Option<u32>, pointer: Value) -> Layout {
        let mut data = json!({"sid":"session","viewId":"primary","controlToken":"control",
            "revision":revision,"visible":true,"x":0,"y":0,"width":200,"height":200});
        if let Some(version) = version {
            data["cursorVersion"] = json!(version);
            data["pointer"] = pointer;
        }
        serde_json::from_value(data).unwrap()
    }

    fn update(s: &Session, revision: u64, version: Option<u32>, pointer: Value, focused: bool) {
        let mut state = s.lock();
        assert!(state.reserve(MAIN, "main", "primary", 1, revision));
        state.layout_pending = None;
        state.apply_pointer(&layout(revision, version, pointer), focused);
    }

    fn bind(s: &Session) -> (watch::Receiver<u64>, mpsc::Receiver<Frame>) {
        let (frames, rx) = mpsc::channel(1);
        let mut state = s.lock();
        state.native = Some(Binding {
            window: MAIN,
            id: 17,
            frames,
        });
        state.reset_flow(true);
        (Link::bind(&mut state).unwrap(), rx)
    }

    fn position(x: u32) -> Value {
        json!({"epoch":2,"x":x,"y":99})
    }

    #[cfg(all(windows, feature = "desktop"))]
    #[tokio::test]
    #[ignore = "requires hardware DX12 and DirectComposition"]
    async fn rdp_dx12_native_cursor_session_fence() {
        use ::windows::{
            core::Interface,
            Win32::{
                Graphics::DirectComposition::{
                    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionVisual,
                },
                System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
            },
        };
        use rdp_renderer::{Gpu, Tile};
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { CoUninitialize() }
            }
        }
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let _apt = Apartment;
        // A private, unattached visual. Never sample or present to the user's desktop.
        let device: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice2(None) }.unwrap();
        let visual: IDCompositionVisual = unsafe { device.CreateVisual() }.unwrap().cast().unwrap();
        let gpu = Gpu::open().await.unwrap();
        let mut screen = unsafe { gpu.screen(visual.as_raw(), (400, 400), (200, 200)) }.unwrap();
        let (s, mut cmd, queue) = fixture();
        let mut out = canvas(&s, queue);
        event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
        next_json(&mut out, "ready").await;
        let (mut changes, mut frames) = bind(&s);
        update(&s, 1, None, Value::Null, true);
        let mut rgba = image();
        rgba["epoch"] = json!(2);
        event(&s, "cursor", rgba).await;
        for (seq, width) in [(1, 200), (2, 20)] {
            s.receive(ipc::Packet::Binary(batch(2, seq, seq - 1, width, seq == 1)))
                .await
                .unwrap();
            let frame = frames.try_recv().unwrap();
            let tiles: Vec<_> = frame
                .parts
                .into_iter()
                .map(|p| Tile::decode(p.x, p.y, p.width, p.height, p.codec, p.data).unwrap())
                .collect();
            let fence = screen
                .present(frame.epoch, frame.seq, frame.base, frame.full, &tiles)
                .unwrap();
            unsafe { device.Commit() }.unwrap();
            fence.wait().unwrap();
            s.presented(17, 2, seq, frame.full);
            let presented = next_json(&mut out, "nativePresented").await;
            assert!(s.event_current("owner", &presented));
            assert_eq!(
                presented["payload"],
                json!({
                    "epoch":2,"seq":seq,"full":seq == 1,"backend":"DX12","cursorVersion":1
                })
            );
            assert_eq!(
                cmd.try_recv().unwrap(),
                json!({"type":"ack","payload":{"seq":seq}})
            );
            if seq == 2 {
                break;
            }
            assert!(!changes.has_changed().unwrap());
            for (revision, pointer, hide) in [
                (2, position(20), true),
                (3, position(0), true),
                (4, Value::Null, false),
            ] {
                update(&s, revision, Some(1), pointer, true);
                assert!(changes.has_changed().unwrap());
                let serial = *changes.borrow_and_update();
                let Some(Draw::Present { epoch, cursor }) = s.lock().cursor_draw(MAIN, 17, serial)
                else {
                    panic!()
                };
                let fence = screen
                    .cursor(epoch, native::cursor::sprite(cursor))
                    .unwrap();
                unsafe { device.Commit() }.unwrap();
                silent(&mut out).await;
                fence.wait().unwrap();
                s.cursor_completed(MAIN, 17, serial, epoch);
                let status = next_json(&mut out, "nativeCursor").await;
                assert!(s.event_current("owner", &status));
                assert_eq!(
                    status["payload"],
                    json!({"epoch":2,"revision":revision,"hideLocal":hide})
                );
                assert!(cmd.try_recv().is_err() && s.lock().flow.caught_up(1));
            }
        }
        assert!(s.lock().flow.caught_up(2));
        assert!(cmd.try_recv().is_err());
        gpu.check().unwrap();
        eprintln!("2 frame ACKs, 3 cursor fences, base 1 -> delta 2");
    }

    #[tokio::test]
    async fn native_opt_in_requires_helper_and_layout() {
        for helper in [None, Some(0), Some(2), Some(1)] {
            let (s, mut cmd, queue) = fixture();
            let mut out = canvas(&s, queue);
            let mut ready = json!({"width":200,"height":200});
            if let Some(version) = helper {
                ready["cursor"] = json!(version);
            }
            event(&s, "ready", ready).await;
            assert_eq!(
                next_json(&mut out, "ready").await["payload"],
                json!({"width":200,"height":200})
            );
            let (mut changes, mut frames) = bind(&s);
            update(&s, 1, None, Value::Null, true);
            for (seq, width) in [(1, 200), (2, 20)] {
                s.receive(ipc::Packet::Binary(batch(2, seq, seq - 1, width, seq == 1)))
                    .await
                    .unwrap();
                let frame = frames.try_recv().unwrap();
                s.presented(17, 2, seq, frame.full);
                let presented = next_json(&mut out, "nativePresented").await;
                assert!(s.event_current("owner", &presented));
                let mut expected = json!({"epoch":2,"seq":seq,"full":seq == 1,"backend":"DX12"});
                if helper == Some(1) {
                    expected["cursorVersion"] = json!(1);
                }
                assert_eq!(presented["payload"], expected);
                assert_eq!(
                    cmd.try_recv().unwrap(),
                    json!({"type":"ack","payload":{"seq":seq}})
                );
            }
            // A legacy client never opts in. An eager new client still
            // cannot activate the overlay against a legacy helper.
            update(&s, 2, (helper != Some(1)).then_some(1), position(2), true);
            event(
                &s,
                "cursor",
                json!({"epoch":2,"shape":{"kind":"hidden"},"position":null}),
            )
            .await;
            assert!(!changes.has_changed().unwrap());
            assert_eq!(*changes.borrow_and_update(), 0);
            silent(&mut out).await;
            assert!(cmd.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn no_offer_on_bad_frame_failed_ack_or_ack_that_rebases() {
        for fail_ack in [false, true] {
            let (s, mut cmd, queue) = fixture();
            let mut out = canvas(&s, queue);
            event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
            next_json(&mut out, "ready").await;
            let (changes, mut frames) = bind(&s);
            update(&s, 1, None, Value::Null, true);
            assert!(s
                .receive(ipc::Packet::Binary(batch(2, 1, 0, 199, true)))
                .await
                .is_err());
            s.presented(17, 2, 1, true);
            assert!(frames.try_recv().is_err() && cmd.try_recv().is_err());
            s.receive(ipc::Packet::Binary(batch(2, 2, 0, 200, true)))
                .await
                .unwrap();
            assert_eq!(frames.try_recv().unwrap().seq, 2);
            if fail_ack {
                cmd.close();
            } else {
                // A second offer during the GPU fence requests an immediate refresh.
                s.receive(ipc::Packet::Binary(batch(2, 3, 2, 20, false)))
                    .await
                    .unwrap();
            }
            s.presented(17, 2, 2, true);
            if fail_ack {
                assert!(*s.stop.borrow());
            } else {
                for kind in ["ack", "releaseAll", "refresh"] {
                    assert_eq!(cmd.try_recv().unwrap()["type"], kind);
                }
                assert_eq!(s.lock().flow.epoch(), Some(3));
            }
            assert!(!s.lock().offers_native_cursor());
            assert!(!changes.has_changed().unwrap());
            silent(&mut out).await;
        }
    }

    #[tokio::test]
    async fn queued_layout_cannot_cross_offer_or_blur_and_only_latest_move_can_hide() {
        let (s, _cmd, queue) = fixture();
        let mut out = canvas(&s, queue);
        event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
        next_json(&mut out, "ready").await;
        let (mut changes, mut frames) = bind(&s);
        update(&s, 1, None, Value::Null, true);
        update(&s, 2, Some(1), position(1), true);
        s.receive(ipc::Packet::Binary(batch(2, 1, 0, 200, true)))
            .await
            .unwrap();
        frames.try_recv().unwrap();
        assert!(s.lock().reserve(MAIN, "main", "primary", 1, 3));
        s.presented(17, 2, 1, true);
        let offer = next_json(&mut out, "nativePresented").await;
        assert_eq!(offer["payload"]["cursorVersion"], 1);
        assert!(s.event_current("owner", &offer));
        let commit = |revision| {
            let mut state = s.lock();
            state.layout_pending = None;
            state.apply_pointer(&layout(revision, Some(1), position(1)), true);
        };
        commit(3);
        s.receive_cursor(json!({"epoch":2,"shape":{"kind":"hidden"},"position":null}));
        assert!(!changes.has_changed().unwrap());
        silent(&mut out).await;
        update(&s, 4, Some(1), position(0), true);
        let old = *changes.borrow_and_update();
        assert!(s.lock().reserve(MAIN, "main", "primary", 1, 5));
        s.cursor_completed(MAIN, 17, old, 2);
        s.lock().blur_pointer(MAIN);
        commit(5);
        let clear = *changes.borrow_and_update();
        assert_eq!(s.lock().cursor_draw(MAIN, 17, clear), Some(Draw::Clear));
        s.cursor_completed(MAIN, 17, old, 2);
        silent(&mut out).await;
        for revision in 6..=105 {
            update(&s, revision, Some(1), position(revision as u32), true);
        }
        let latest = *changes.borrow_and_update();
        assert!(matches!(
            s.lock().cursor_draw(MAIN, 17, latest),
            Some(Draw::Present {
                cursor: Cursor {
                    position: Some((105, 99)),
                    ..
                },
                ..
            })
        ));
        s.cursor_completed(MAIN, 17, latest - 1, 2);
        silent(&mut out).await;
        s.cursor_completed(MAIN, 17, latest, 2);
        let hide = next_json(&mut out, "nativeCursor").await;
        assert_eq!(
            hide["payload"],
            json!({"epoch":2,"revision":105,"hideLocal":true})
        );
        assert!(s.event_current("owner", &hide));
        update(&s, 106, None, Value::Null, true);
        assert!(!s.event_current("owner", &hide));
        let disabled = *changes.borrow_and_update();
        assert_eq!(s.lock().cursor_draw(MAIN, 17, disabled), Some(Draw::Clear));
        s.cursor_completed(MAIN, 17, latest, 2);
        silent(&mut out).await;
    }

    #[tokio::test]
    async fn offers_and_feedback_are_fenced_at_handover_revocation_and_occlusion() {
        for transition in ["handover", "revoked", "occluded"] {
            let (s, _cmd, queue) = fixture();
            let mut out = canvas(&s, queue);
            event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
            next_json(&mut out, "ready").await;
            let (mut changes, mut frames) = bind(&s);
            update(&s, 1, None, Value::Null, true);
            s.receive(ipc::Packet::Binary(batch(2, 1, 0, 200, true)))
                .await
                .unwrap();
            frames.try_recv().unwrap();
            s.presented(17, 2, 1, true);
            let offer = next_json(&mut out, "nativePresented").await;
            let mut rgba = image();
            rgba["epoch"] = json!(2);
            s.receive_cursor(rgba.clone());
            update(&s, 2, Some(1), position(7), true);
            let serial = *changes.borrow_and_update();
            s.cursor_completed(MAIN, 17, serial, 2);
            let hide = next_json(&mut out, "nativeCursor").await;
            assert_eq!(
                hide["payload"],
                json!({"epoch":2,"revision":2,"hideLocal":true})
            );
            for msg in [&offer, &hide] {
                assert!(s.event_current("owner", msg));
                assert!(!s.event_current("other", msg));
                for (key, val) in [
                    ("sid", json!("wrong")),
                    ("generation", json!(2)),
                    ("viewId", json!("guest")),
                ] {
                    let mut stale = msg.clone();
                    stale[key] = val;
                    assert!(!s.event_current("owner", &stale));
                }
            }
            match transition {
                "handover" => {
                    let control = Control {
                        session: s.clone(),
                        generation: 1,
                    };
                    control.ticket("guest".into(), 1, true).unwrap();
                    assert!(!s.event_current("owner", &offer));
                    assert!(!s.event_current("owner", &hide));
                    s.receive(ipc::Packet::Binary(batch(2, 2, 1, 20, false)))
                        .await
                        .unwrap();
                    frames.try_recv().unwrap();
                    s.presented(17, 2, 2, false);
                    let delta = next_json(&mut out, "nativePresented").await;
                    assert!(delta["payload"].get("cursorVersion").is_none());
                    let (tx, queue) = mpsc::channel(8);
                    let (cursor, updates) = watch::channel(None);
                    let mut preview = CanvasOutput::new(queue, updates);
                    {
                        let mut state = s.lock();
                        let ticket = state.ticket.take().unwrap();
                        s.begin_preview(
                            &mut state,
                            View {
                                key: "other".into(),
                                id: "guest".into(),
                                tx,
                                cursor,
                            },
                            ticket.issued,
                        )
                        .unwrap();
                    }
                    next_json(&mut out, "nativeFallback").await;
                    next_json(&mut preview, "ready").await;
                    assert!(!s.event_current("other", &delta));
                    assert!(!s.event_current("other", &offer));
                    assert!(!s.event_current("other", &hide));
                    rgba["epoch"] = json!(3);
                    s.receive_cursor(rgba.clone());
                    silent(&mut preview).await;
                }
                "revoked" => s.lock().revoked = true,
                _ => {
                    s.window_lost(MAIN, false);
                    let fallback = next_json(&mut out, "nativeFallback").await;
                    assert_eq!(fallback["payload"]["reason"], "window_hidden");
                }
            }
            assert!(!s.event_current("owner", &offer));
            assert!(!s.event_current("owner", &hide));
            s.cursor_completed(MAIN, 17, serial, 2);
            s.receive_cursor(rgba);
            silent(&mut out).await;
        }
    }

    #[tokio::test]
    async fn native_idle_fence_is_pixel_free_coalesced_and_not_an_ack() {
        let (s, mut cmd, queue) = fixture();
        let mut out = canvas(&s, queue);
        event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
        next_json(&mut out, "ready").await;
        let (mut changes, mut frames) = bind(&s);
        update(&s, 1, None, Value::Null, true);
        let mut rgba = image();
        rgba["epoch"] = json!(2);
        event(&s, "cursor", rgba.clone()).await;
        let before = *changes.borrow_and_update();
        assert_eq!(s.lock().cursor_draw(MAIN, 17, before), Some(Draw::Clear));
        s.receive(ipc::Packet::Binary(batch(2, 1, 0, 200, true)))
            .await
            .unwrap();
        assert_eq!(frames.try_recv().unwrap().seq, 1);
        s.presented(18, 2, 1, true);
        s.presented(17, 2, 1, false);
        s.cursor_completed(MAIN, 17, before, 2);
        silent(&mut out).await;
        s.presented(17, 2, 1, true);
        let offer = next_json(&mut out, "nativePresented").await;
        assert_eq!(offer["payload"]["cursorVersion"], 1);
        assert!(s.event_current("owner", &offer));
        assert!(!changes.has_changed().unwrap());
        update(&s, 2, Some(1), position(5), true);
        assert_eq!(
            cmd.try_recv().unwrap(),
            json!({"type":"ack","payload":{"seq":1}})
        );
        let first = *changes.borrow_and_update();
        assert_ne!(before, first);
        assert!(matches!(
            s.lock().cursor_draw(MAIN, 17, first),
            Some(Draw::Present {
                epoch: 2,
                cursor: Cursor {
                    shape: Shape::Rgba { hot_x: 1, .. },
                    position: Some((5, 99))
                }
            })
        ));
        for (window, id, serial, epoch) in [
            (OTHER, 17, first, 2),
            (MAIN, 18, first, 2),
            (MAIN, 17, before, 2),
            (MAIN, 17, first, 1),
        ] {
            s.cursor_completed(window, id, serial, epoch);
        }
        silent(&mut out).await;
        s.cursor_completed(MAIN, 17, first, 2);
        let status = next_json(&mut out, "nativeCursor").await;
        assert_eq!(
            status["payload"],
            json!({"revision":2,"epoch":2,"hideLocal":true})
        );
        assert!(s.event_current("owner", &status));
        assert!(!s.event_current("wrong", &status));
        event(&s, "cursor", rgba).await;
        assert!(!changes.has_changed().unwrap());
        for i in 0..1000 {
            s.receive_cursor(json!({"epoch":2,"position":{"x":i%200,"y":i/200}}));
        }
        assert!(!s.event_current("owner", &status));
        changes.changed().await.unwrap();
        let latest = *changes.borrow_and_update();
        assert!(matches!(
            s.lock().cursor_draw(MAIN, 17, latest),
            Some(Draw::Present {
                cursor: Cursor {
                    position: Some((199, 4)),
                    ..
                },
                ..
            })
        ));
        assert!(!changes.has_changed().unwrap());
        update(&s, 3, Some(1), position(40), true);
        s.cursor_completed(MAIN, 17, latest, 2);
        silent(&mut out).await;
        for (kind, hide) in [("hidden", true), ("default", false)] {
            event(
                &s,
                "cursor",
                json!({"epoch":2,"shape":{"kind":kind},"position":null}),
            )
            .await;
            let serial = *changes.borrow_and_update();
            assert!(matches!(
                s.lock().cursor_draw(MAIN, 17, serial),
                Some(Draw::Present {
                    cursor: Cursor {
                        position: Some((40, 99)),
                        ..
                    },
                    ..
                })
            ));
            s.cursor_completed(MAIN, 17, serial, 2);
            s.cursor_completed(MAIN, 17, serial, 2);
            let status = next_json(&mut out, "nativeCursor").await;
            assert_eq!(
                status["payload"],
                json!({"epoch":2,"revision":3,"hideLocal":hide})
            );
        }
        assert!(s.lock().flow.caught_up(1));
        assert!(cmd.try_recv().is_err() && frames.try_recv().is_err());
        silent(&mut out).await;
        s.receive(ipc::Packet::Binary(batch(2, 2, 1, 20, false)))
            .await
            .unwrap();
        assert_eq!(frames.try_recv().unwrap().base, 1);
    }

    #[tokio::test]
    async fn native_leave_blur_refresh_and_rebind_fence_old_work() {
        let (s, _cmd, queue) = fixture();
        let mut out = canvas(&s, queue);
        event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
        next_json(&mut out, "ready").await;
        let (mut changes, mut frames) = bind(&s);
        update(&s, 1, None, Value::Null, true);
        s.receive(ipc::Packet::Binary(batch(2, 1, 0, 200, true)))
            .await
            .unwrap();
        frames.try_recv().unwrap();
        s.presented(17, 2, 1, true);
        let offer = next_json(&mut out, "nativePresented").await;
        assert_eq!(offer["payload"]["cursorVersion"], 1);
        update(&s, 2, Some(1), position(0), true);
        event(
            &s,
            "cursor",
            json!({"epoch":2,"shape":{"kind":"hidden"},"position":null}),
        )
        .await;
        let first = *changes.borrow_and_update();
        s.lock().blur_pointer(OTHER);
        assert!(!changes.has_changed().unwrap());
        s.lock().blur_pointer(MAIN);
        s.cursor_completed(MAIN, 17, first, 2);
        silent(&mut out).await;
        for (revision, p, focused) in [
            (3, position(20), false),
            (4, Value::Null, true),
            (5, position(200), true),
            (6, json!({"epoch":1,"x":2,"y":3}), true),
        ] {
            update(&s, revision, Some(1), p, focused);
            s.receive_cursor(json!({"epoch":2,"position":{"x":revision,"y":1}}));
            let serial = *changes.borrow_and_update();
            assert_eq!(
                s.lock().cursor_draw(MAIN, 17, serial),
                Some(Draw::Present {
                    epoch: 2,
                    cursor: Cursor::default()
                })
            );
            s.cursor_completed(MAIN, 17, serial, 2);
            let clear = next_json(&mut out, "nativeCursor").await;
            assert_eq!(
                clear["payload"],
                json!({"epoch":2,"revision":revision,"hideLocal":false})
            );
            assert!(s.event_current("owner", &clear));
        }
        update(&s, 7, Some(1), position(20), true);
        let active = *changes.borrow_and_update();
        {
            let mut state = s.lock();
            state.view.as_mut().unwrap().id = "stale".into();
            assert!(state.cursor_draw(MAIN, 17, active).is_none());
            state.view.as_mut().unwrap().id = "primary".into();
            state.authority.generation += 1;
            assert!(state.cursor_draw(MAIN, 17, active).is_none());
            state.authority.generation -= 1;
            state.view.as_mut().unwrap().key = "new".into();
            assert!(state.cursor_draw(MAIN, 17, active).is_none());
            state.view.as_mut().unwrap().key = "owner".into();
        }
        s.cursor_completed(MAIN, 17, active, 2);
        let old = next_json(&mut out, "nativeCursor").await;
        assert!(s.event_current("owner", &old));
        s.refresh(&mut s.lock()).unwrap();
        assert!(!s.event_current("owner", &offer));
        assert!(!s.event_current("owner", &old));
        let clear = *changes.borrow_and_update();
        assert_eq!(s.lock().cursor_draw(MAIN, 17, clear), Some(Draw::Clear));
        s.cursor_completed(MAIN, 17, active, 2);
        s.receive(ipc::Packet::Binary(batch(3, 2, 0, 200, true)))
            .await
            .unwrap();
        frames.try_recv().unwrap();
        s.presented(17, 3, 2, true);
        let renewed = next_json(&mut out, "nativePresented").await;
        assert_eq!(renewed["payload"]["cursorVersion"], 1);
        assert!(!changes.has_changed().unwrap());
        assert!(!s.event_current("owner", &old));
        assert!(!s.event_current("owner", &offer));
        update(&s, 8, Some(1), Value::Null, true);
        let fresh = *changes.borrow_and_update();
        assert_ne!(fresh, clear);
        s.cursor_completed(MAIN, 17, fresh, 3);
        assert_eq!(
            next_json(&mut out, "nativeCursor").await["payload"],
            json!({"revision":8,"epoch":3,"hideLocal":false})
        );
        update(&s, 9, None, Value::Null, true);
        let disabled = *changes.borrow_and_update();
        assert_eq!(s.lock().cursor_draw(MAIN, 17, disabled), Some(Draw::Clear));
        s.lock().drop_native();
        assert!(changes.changed().await.is_err());
        assert!(s.lock().cursor_draw(MAIN, 17, clear).is_none());
        silent(&mut out).await;
    }
}
