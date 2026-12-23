use super::super::{
    attach,
    cursor::{CanvasOutput, Cursor, Shape},
};
use super::*;

fn fixture() -> (
    Arc<Session>,
    crate::service::rdp::commands::Receiver,
    mpsc::Receiver<Output>,
) {
    let (commands, rx) = crate::service::rdp::commands::channel(16);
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
    async fn rebuild_retires_queued_full_and_successor_before_new_epoch() {
        let (s, mut cmd, _queue) = fixture();
        s.lock().size = Some((200, 200));
        let (_changes, mut rx) = bind(&s);
        let full = |epoch, seq| Frame::parse(batch(epoch, seq, 0, 200, true), 200, 200).unwrap();
        {
            let mut state = s.lock();
            let old = full(2, 1);
            assert!(state.flow.offer(&old));
            state.native.as_ref().unwrap().submit(old).unwrap();
            assert!(state.flow.stage(
                Frame::parse(batch(2, 2, 1, 20, false), 200, 200).unwrap(),
                Some(0)
            ));
            native::discard_queued(&mut rx);
            state.reset_flow(true);
            assert!(state.flow.promote().is_none());
            let new = full(3, 3);
            assert!(state.flow.offer(&new));
            state.native.as_ref().unwrap().submit(new).unwrap();
        }
        s.presented(17, 2, 1, true);
        assert!(cmd.try_recv().is_err());
        assert_eq!(rx.try_recv().unwrap().seq, 3);
        s.presented(17, 3, 3, true);
        assert_eq!(cmd.try_recv().unwrap()["payload"]["seq"], 3);
        assert!(s.lock().flow.caught_up(3));
    }

    #[tokio::test]
    async fn native_successor_waits_for_fence_and_reports_only_local_metrics() {
        let (s, mut cmd, queue) = fixture();
        let mut out = canvas(&s, queue);
        event(&s, "ready", json!({"width":200,"height":200,"cursor":1})).await;
        next_json(&mut out, "ready").await;
        let (_changes, mut frames) = bind(&s);
        let delta = |seq| Frame::parse(batch(2, seq, seq - 1, 20, false), 200, 200).unwrap();
        {
            let mut state = s.lock();
            let full = Frame::parse(batch(2, 1, 0, 200, true), 200, 200).unwrap();
            assert!(state.flow.offer(&full));
            state.flow.set_merged(Some(7));
            state.flow.helper_wait(1, 2500);
            state.flow.start_draw(1);
            assert!(!state.flow.stage(delta(3), Some(8)));
            assert!(state.flow.stage(delta(2), Some(9)));
            state.flow.helper_wait(2, 4500);
            assert!(!state.flow.stage(delta(2), Some(10)));
            assert!(state.flow.promote().is_none());
        }
        s.presented(17, 2, 2, false);
        s.presented(17, 1, 1, true);
        assert!(cmd.try_recv().is_err() && frames.try_recv().is_err());
        assert!(!s.lock().flow.interactive());
        for (seq, merged) in [(1, 7), (2, 9)] {
            s.presented(17, 2, seq, seq == 1);
            assert_eq!(
                cmd.try_recv().unwrap(),
                json!({"type":"ack","payload":{"seq":seq}})
            );
            let receipt = next_json(&mut out, "nativePresented").await;
            let perf = &receipt["payload"]["perf"];
            assert_eq!(perf.as_object().unwrap().len(), 3);
            assert_eq!(perf["merged"], merged);
            assert!(perf["queueMs"].as_f64().unwrap() >= if seq == 1 { 2.5 } else { 4.5 });
            for field in ["drawMs", "queueMs"] {
                assert!(perf[field]
                    .as_f64()
                    .is_some_and(|v| v.is_finite() && v >= 0.0));
            }
            if seq == 1 {
                assert_eq!(frames.try_recv().unwrap().seq, 2);
                let mut state = s.lock();
                assert!(state.flow.interactive());
                state.flow.start_draw(2);
            }
        }
        assert!(s.lock().flow.caught_up(2));
        let mut state = s.lock();
        assert!(state.flow.offer(&delta(3)));
        assert!(state.flow.stage(delta(4), Some(12)));
        state.reset_flow(true);
        assert!(state.flow.promote().is_none() && state.flow.perf().is_none());
        assert!(!state.flow.interactive());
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
        for x in 0..150 {
            s.receive_cursor(json!({"epoch":2,"position":{"x":x,"y":1}}));
        }
        event(&s, "cursor", rgba.clone()).await;
        s.cursor_completed(MAIN, 17, first, 2);
        let _ = *changes.borrow_and_update();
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
        assert!(s.event_current("owner", &status));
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

#[tokio::test]
async fn confirmed_paste_requires_matching_live_ready() {
    let (mut s, mut cmd, mut out) = fixture();
    Arc::get_mut(&mut s).unwrap().sharing.text_to_remote = true;
    event(
        &s,
        "ready",
        json!({"width":200,"height":200,"textPasteV1":ipc::PASTE_V1}),
    )
    .await;
    event(&s, "capabilities", json!({"textClipboard":true})).await;
    frame(&s, "owner", 1, 1).await;
    while out.try_recv().is_ok() {}
    assert_eq!(cmd.try_recv().unwrap()["type"], "ack");
    let send = |key: &str, generation: u64, kind: &str, payload: Value| {
        s.input(
            key,
            serde_json::from_value(json!({
                "version":1,"sid":s.sid,"viewId":"primary","generation":generation,
                "requestId":1,"type":kind,"payload":payload
            }))
            .unwrap(),
        )
    };
    send("owner", 1, "textPublish", json!({"id":1,"text":"legacy"})).unwrap();
    let Output::Json(legacy) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(legacy["type"], "textPublished");
    assert_eq!(legacy["payload"], json!({"id":1,"ok":false}));
    assert!(cmd.try_recv().is_err());
    let start = |id: u32| {
        send(
            "owner",
            1,
            "textPaste",
            json!({"id":id,"text":"a","confirm":true}),
        )
    };
    let commit = |id: u32| send("owner", 1, "textPasteCommit", json!({"id":id})).unwrap();
    let cancel = |id: u32| send("owner", 1, "textPasteCancel", json!({"id":id})).unwrap();
    let receipt = |out: &mut mpsc::Receiver<Output>, kind: &str, payload: Value| {
        let Output::Json(v) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(v["type"], kind);
        assert_eq!(v["payload"], payload);
        v
    };
    for (id, flag) in [(1, json!(false)), (2, json!(1)), (3, Value::Null)] {
        send(
            "owner",
            1,
            "textPaste",
            json!({"id":id,"text":"a","confirm":flag}),
        )
        .unwrap();
        receipt(&mut out, "textPasteResult", json!({"id":id,"ok":false}));
    }
    start(4).unwrap();
    event(&s, "textPasteReady", json!({"id":4})).await;
    assert!(out.try_recv().is_err());
    let queued = cmd.try_recv().unwrap();
    assert_eq!(
        queued,
        json!({"type":"textPaste","payload":{"id":4,"text":"a"}})
    );
    cancel(4);
    assert!(!s.paste_write_allowed(&queued));
    receipt(&mut out, "textPasteResult", json!({"id":4,"ok":false}));
    assert_eq!(
        cmd.try_recv().unwrap(),
        json!({"type":"textReset","payload":{"id":1}})
    );
    event(&s, "textResetDone", json!({"id":1})).await;
    start(5).unwrap();
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    commit(5);
    event(&s, "textPasteReady", json!({"id":4})).await;
    assert!(cmd.try_recv().is_err() && out.try_recv().is_err());
    for _ in 0..2 {
        event(&s, "textPasteReady", json!({"id":5})).await;
    }
    let ready = receipt(&mut out, "textPasteReady", json!({"id":5}));
    assert!(s.event_current("owner", &ready));
    assert!(!s.event_current("other", &ready));
    s.paste_ready_sent("other", &ready["payload"]);
    commit(5);
    assert!(cmd.try_recv().is_err());
    s.paste_ready_sent("owner", &ready["payload"]);
    for kind in ["textPasteCommit", "textPasteCancel"] {
        assert!(send("other", 1, kind, json!({"id":5})).is_err());
        assert!(send("owner", 2, kind, json!({"id":5})).is_err());
        for p in [
            json!({"id":0}),
            json!({"id":"5"}),
            json!({"id":5,"extra":1}),
            json!({"id":4294967296u64}),
        ] {
            assert!(send("owner", 1, kind, p).is_err());
        }
    }
    cancel(4);
    commit(4);
    assert!(cmd.try_recv().is_err() && out.try_recv().is_err());
    commit(5);
    commit(5);
    let grant = cmd.try_recv().unwrap();
    assert_eq!(grant, json!({"type":"textPasteCommit","payload":{"id":5}}));
    assert!(cmd.try_recv().is_err());
    assert!(!s.event_current("owner", &ready));
    cancel(5);
    cancel(5);
    assert!(!s.paste_write_allowed(&grant));
    receipt(&mut out, "textPasteResult", json!({"id":5,"ok":false}));
    assert_eq!(cmd.try_recv().unwrap()["type"], "textReset");
    event(&s, "textResetDone", json!({"id":2})).await;
    start(6).unwrap();
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    event(&s, "textPasteResult", json!({"id":5,"ok":true})).await;
    event(&s, "textPasteReady", json!({"id":6})).await;
    let ready = receipt(&mut out, "textPasteReady", json!({"id":6}));
    s.age_paste();
    assert!(!s.event_current("owner", &ready));
    commit(6);
    receipt(&mut out, "textPasteResult", json!({"id":6,"ok":false}));
    assert_eq!(cmd.try_recv().unwrap()["type"], "textReset");
    event(&s, "textResetDone", json!({"id":3})).await;
    start(7).unwrap();
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    event(&s, "textPasteReady", json!({"id":7})).await;
    let ready = receipt(&mut out, "textPasteReady", json!({"id":7}));
    s.paste_ready_sent("owner", &ready["payload"]);
    commit(7);
    let grant = cmd.try_recv().unwrap();
    assert!(s.paste_write_allowed(&grant));
    assert!(!s.paste_write_allowed(&grant));
    event(&s, "textPasteResult", json!({"id":7,"ok":true})).await;
    receipt(&mut out, "textPasteResult", json!({"id":7,"ok":true}));
    start(8).unwrap();
    for _ in 0..15 {
        s.command("ack", json!({"seq":1})).unwrap();
    }
    cancel(8);
    assert!(*s.stop.borrow());
    assert!(!s.paste_write_allowed(&cmd.try_recv().unwrap()));
}

#[tokio::test]
async fn sent_commit_waits_for_helper_or_reports_unknown_once() {
    for outcome in ["accepted", "cancelled", "timeout", "pipe", "handover"] {
        let (mut s, mut cmd, mut out) = fixture();
        Arc::get_mut(&mut s).unwrap().sharing.text_to_remote = true;
        event(
            &s,
            "ready",
            json!({"width":200,"height":200,"textPasteV1":ipc::PASTE_V1}),
        )
        .await;
        event(&s, "capabilities", json!({"textClipboard":true})).await;
        frame(&s, "owner", 1, 1).await;
        while out.try_recv().is_ok() {}
        assert_eq!(cmd.try_recv().unwrap()["type"], "ack");
        let send = |kind: &str, payload: Value| {
            let envelope = json!({
                "version":1,"sid":s.sid,"viewId":"primary","generation":1,
                "requestId":1,"type":kind,"payload":payload
            });
            s.input("owner", serde_json::from_value(envelope).unwrap())
        };
        let request = json!({"id":1,"text":"a","confirm":true});
        send("textPaste", request.clone()).unwrap();
        assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
        event(&s, "textPasteReady", json!({"id":1})).await;
        let Output::Json(ready) = out.try_recv().unwrap() else {
            panic!()
        };
        s.paste_ready_sent("owner", &ready["payload"]);
        send("textPasteCommit", json!({"id":1})).unwrap();
        let commit = cmd.try_recv().unwrap();
        assert!(s.paste_write_allowed(&commit));
        for _ in 0..2 {
            send("textPasteCancel", json!({"id":1})).unwrap();
        }
        assert_eq!(cmd.try_recv().unwrap()["type"], "textReset");
        assert!(cmd.try_recv().is_err() && out.try_recv().is_err());
        assert!(!s.paste_write_allowed(&commit));
        let unknown = json!({"id":1,"unknown":true,"retryable":false});
        let expected = match outcome {
            "pipe" => {
                s.finish();
                unknown
            }
            "timeout" => {
                s.age_paste();
                s.expire_paste();
                s.expire_paste();
                unknown
            }
            "handover" => {
                s.lock().authority.generation += 1;
                s.reset_text(&mut s.lock()).unwrap();
                event(&s, "textPasteResult", json!({"id":1,"ok":true})).await;
                assert!(out.try_recv().is_err());
                continue;
            }
            _ => {
                let result = json!({"id":1,"ok":outcome=="accepted"});
                event(&s, "textPasteResult", result.clone()).await;
                result
            }
        };
        let Output::Json(result) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(result["type"], "textPasteResult");
        assert_eq!(result["payload"], expected);
        assert!(s.event_current("owner", &result));
        assert!(!s.event_current("other", &result));
        assert!(send("textPaste", request).is_err());
        if outcome != "pipe" {
            event(&s, "textPasteResult", json!({"id":1,"ok":true})).await;
            assert!(out.try_recv().is_err() && cmd.try_recv().is_err());
        }
    }
}

#[tokio::test]
async fn paste_receipts_require_live_grant_and_exact_request() {
    let (mut s, mut cmd, mut out) = fixture();
    Arc::get_mut(&mut s).unwrap().sharing.text_to_remote = true;
    event(
        &s,
        "ready",
        json!({"width":200,"height":200,"textPasteV1":ipc::PASTE_V1}),
    )
    .await;
    event(&s, "capabilities", json!({"textClipboard":true})).await;
    frame(&s, "owner", 1, 1).await;
    while out.try_recv().is_ok() {}
    assert_eq!(cmd.try_recv().unwrap()["type"], "ack");
    let send = |id: u64, text: &str| {
        let event = json!({
            "version":1, "sid":s.sid, "viewId":"primary", "generation":1, "requestId":id,
            "type":"textPaste","payload":{"id":id,"text":text}
        });
        s.input("owner", serde_json::from_value(event).unwrap())
    };
    let result = |out: &mut mpsc::Receiver<Output>, id: u32, ok: bool| {
        let Output::Json(v) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(v["type"], "textPasteResult");
        assert_eq!(v["payload"], json!({"id":id,"ok":ok}));
    };
    assert!(send(0, "a").is_err() && send(4294967296, "a").is_err());
    send(1, &"界".repeat(43691)).unwrap();
    result(&mut out, 1, false);
    send(2, &"a".repeat(131072)).unwrap();
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    assert!(send(2, "b").is_err());
    event(&s, "textPasteReady", json!({"id":1})).await;
    assert!(cmd.try_recv().is_err());
    event(&s, "textPasteReady", json!({"id":2})).await;
    event(&s, "textPasteReady", json!({"id":2})).await;
    let commit = cmd.try_recv().unwrap();
    assert!(s.paste_write_allowed(&commit) && cmd.try_recv().is_err());
    event(&s, "textPasteResult", json!({"id":2,"ok":true})).await;
    result(&mut out, 2, true);
    assert!(!s.paste_write_allowed(&commit));
    send(3, "a").unwrap();
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    event(&s, "textPasteResult", json!({"id":3,"ok":true})).await;
    result(&mut out, 3, false);
    send(4, "a").unwrap();
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    event(&s, "textPasteReady", json!({"id":4})).await;
    let old = cmd.try_recv().unwrap();
    s.lock().revoked = true;
    assert!(!s.paste_write_allowed(&old));
    s.lock().revoked = false;
    s.lock().authority.generation += 1;
    assert!(!s.paste_write_allowed(&old));
    event(&s, "textPasteResult", json!({"id":4,"ok":true})).await;
    assert!(out.try_recv().is_err());
}

#[tokio::test]
async fn text_publish_requires_foreground_read_and_exact_ack() {
    let (mut s, mut cmd, mut out) = fixture();
    Arc::get_mut(&mut s).unwrap().sharing = Sharing {
        text_to_remote: true,
        text_from_remote: true,
        explicit: true,
        ..Default::default()
    };
    s.lock().text_listener = true;
    event(
        &s,
        "ready",
        json!({"width":200,"height":200,
        "textPasteV1":ipc::PASTE_V1,"textClipboardSyncV1":ipc::SYNC_V1}),
    )
    .await;
    event(&s, "capabilities", json!({"textClipboard":true})).await;
    frame(&s, "owner", 1, 1).await;
    while out.try_recv().is_ok() {}
    assert_eq!(cmd.try_recv().unwrap()["type"], "ack");
    let publish = |id: u32, text: &str| {
        s.input(
            "owner",
            serde_json::from_value(json!({
                "version":1,"sid":s.sid,"viewId":"primary","generation":1,"requestId":id,
                "type":"textPublish","payload":{"id":id,"text":text}
            }))
            .unwrap(),
        )
        .unwrap();
    };
    let mut receive = |kind: &str, payload: Value| {
        let Output::Json(v) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(v["type"], kind);
        assert_eq!(v["payload"], payload);
        v
    };
    let read = |seq| {
        let mut state = s.lock();
        state.paste.simulated_focus = Some((1, seq));
        s.record_read(&mut state, seq, "same");
    };
    read(4);
    s.local_change();
    let hint = receive("localClipboardChanged", json!({}));
    assert!(s.event_current("owner", &hint));
    assert!(!s.event_current("other", &hint));
    publish(1, "different");
    receive("textPublished", json!({"id":1,"ok":false}));
    publish(2, "same");
    let stale = cmd.try_recv().unwrap();
    read(5);
    assert!(!s.paste_write_allowed(&stale));
    receive("textPublished", json!({"id":2,"ok":false}));
    publish(3, "same");
    event(&s, "textPublished", json!({"id":3,"ok":true})).await;
    let command = cmd.try_recv().unwrap();
    assert_eq!(command["type"], "textPublish");
    assert!(s.paste_write_allowed(&command));
    assert!(!s.paste_write_allowed(&command));
    event(&s, "textPasteReady", json!({"id":3})).await;
    event(&s, "textPasteResult", json!({"id":3,"ok":true})).await;
    assert!(cmd.try_recv().is_err());
    read(6);
    publish(4, "same");
    receive("textPublished", json!({"id":3,"ok":false}));
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    for id in [3, 4, 4] {
        event(&s, "textPublished", json!({"id":id,"ok":true})).await;
    }
    let published = receive("textPublished", json!({"id":4,"ok":true}));
    assert!(s.event_current("owner", &published));
    publish(5, "same");
    receive("textPublished", json!({"id":5,"ok":false}));
    for offer in 1..=2 {
        event(&s, "clipboardOffer", json!({"offer":offer,"sequence":6})).await;
        let offer_notice = receive("remoteTextOffer", json!({"sequence":6}));
        assert!(s.event_current("owner", &offer_notice));
        assert!(!s.event_current("other", &offer_notice));
        event(
            &s,
            "clipboard",
            json!({"offer":offer,"sequence":6,"text":"same"}),
        )
        .await;
        receive("clipboard", json!({"text":"same"}));
    }
    assert!(!s.event_current("owner", &published));
    read(7);
    publish(6, "same");
    let stale = cmd.try_recv().unwrap();
    s.lock().paste.simulated_focus = Some((2, 7));
    assert!(!s.paste_write_allowed(&stale));
    receive("textPublished", json!({"id":6,"ok":false}));
    read(8);
    publish(7, "same");
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    event(&s, "capabilities", json!({"textClipboard":false})).await;
    receive("textPublished", json!({"id":7,"ok":false}));
    let reset = cmd.try_recv().unwrap();
    assert_eq!(reset["type"], "textReset");
    event(&s, "textPublished", json!({"id":7,"ok":true})).await;
    let Output::Json(caps) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(caps["type"], "capabilities");
    event(&s, "textResetDone", reset["payload"].clone()).await;
    event(&s, "capabilities", json!({"textClipboard":true})).await;
    let Output::Json(caps) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(caps["type"], "capabilities");
    read(9);
    publish(8, "same");
    let superseded = cmd.try_recv().unwrap();
    event(&s, "clipboardOffer", json!({"offer":3,"sequence":9})).await;
    assert!(!s.paste_write_allowed(&superseded));
    assert!(!s.take_remote_write(&mut s.lock(), 1, 3, 9, "new remote"));
    read(9);
    publish(9, "same");
    assert!(cmd.try_recv().is_err());
    event(
        &s,
        "clipboard",
        json!({"offer":3,"sequence":9,"text":"new remote"}),
    )
    .await;
    let Output::Json(offer) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(offer["type"], "remoteTextOffer");
    assert_eq!(offer["payload"], json!({"sequence":9}));
    assert!(s.event_current("owner", &offer));
    let Output::Json(cancelled) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(cancelled["type"], "textPublished");
    assert_eq!(cancelled["payload"], json!({"id":8,"ok":false}));
    let Output::Json(blocked) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(blocked["type"], "textPublished");
    assert_eq!(blocked["payload"], json!({"id":9,"ok":false}));
    let Output::Json(remote) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(remote["type"], "clipboard");
    assert!(s.event_current("owner", &remote));
    read(10);
    assert!(!s.event_current("owner", &remote));
    assert!(!s.event_current("owner", &offer));
    publish(10, "same");
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    event(&s, "clipboardOffer", json!({"offer":4,"sequence":10})).await;
    let Output::Json(next) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(next["type"], "remoteTextOffer");
    let Output::Json(retired) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(retired["type"], "textPublished");
    assert_eq!(retired["payload"], json!({"id":10,"ok":false}));
    event(&s, "textPublished", json!({"id":10,"ok":true})).await;
    assert!(out.try_recv().is_err() && cmd.try_recv().is_err());
    read(11);
    publish(11, "same");
    assert!(s.paste_write_allowed(&cmd.try_recv().unwrap()));
    event(
        &s,
        "clipboard",
        json!({"offer":4,"sequence":10,"text":"late"}),
    )
    .await;
    event(&s, "textPublished", json!({"id":11,"ok":true})).await;
    let Output::Json(newer) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(newer["type"], "textPublished");
    assert_eq!(newer["payload"], json!({"id":11,"ok":true}));
    assert!(s.event_current("owner", &newer));
    s.lock().paste.simulated_focus = None;
    assert!(!s.event_current("owner", &hint));
    s.local_change();
    event(&s, "clipboardOffer", json!({"offer":5,"sequence":11})).await;
    event(
        &s,
        "clipboard",
        json!({"offer":5,"sequence":11,"text":"background"}),
    )
    .await;
    assert!(out.try_recv().is_err() && cmd.try_recv().is_err());
}

async fn waiting_text_session() -> (
    Arc<Session>,
    crate::service::rdp::commands::Receiver,
    mpsc::Receiver<Output>,
) {
    let (mut s, cmd, mut out) = fixture();
    Arc::get_mut(&mut s).unwrap().sharing = Sharing {
        explicit: true,
        text_to_remote: true,
        text_from_remote: true,
        ..Default::default()
    };
    s.lock().text_listener = true;
    event(
        &s,
        "ready",
        json!({"width":200,"height":200,
        "textPasteV1":ipc::PASTE_V1,"textClipboardSyncV1":ipc::SYNC_V1}),
    )
    .await;
    event(&s, "capabilities", json!({"textClipboard":true})).await;
    while out.try_recv().is_ok() {}
    (s, cmd, out)
}

#[tokio::test]
async fn text_frame_ready_follows_source_once_even_before_snapshot_reply() {
    for source in [false, true] {
        let (s, mut cmd, mut out) = waiting_text_session().await;
        if source {
            frame(&s, "owner", 1, 1).await;
            assert_eq!(cmd.try_recv().unwrap()["type"], "ack");
            while out.try_recv().is_ok() {}
            s.lock().paste.simulated_focus = Some((1, 42));
            event(&s, "clipboardOffer", json!({"offer":1,"sequence":42})).await;
            let Output::Json(original) = out.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(original["type"], "remoteTextOffer");
            s.lock().reset_flow(true);
        }
        let reply = {
            let mut state = s.lock();
            state.paste.simulated_focus = Some((7, 42));
            s.activate_text(&mut state, 7);
            assert!(s.wait_text_frame(&mut state, "other", 8).is_none());
            assert!(s.wait_text_frame(&mut state, "primary", 6).is_none());
            assert_eq!(s.sync_active(&state), None);
            s.wait_text_frame(&mut state, "primary", 8).unwrap()
        };
        s.receive(ipc::Packet::Binary(batch(2, 2, 0, 200, true)))
            .await
            .unwrap();
        s.delivered("owner", 2);
        while let Ok(item) = out.try_recv() {
            if let Output::Json(v) = item {
                assert_ne!(v["type"], "textFrameReady");
                assert_ne!(v["type"], "remoteTextOffer");
            }
        }
        s.acknowledge(&mut s.lock(), 1).unwrap();
        assert!(out.try_recv().is_err());
        s.acknowledge(&mut s.lock(), 2).unwrap();
        if source {
            let Output::Json(offer) = out.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(offer["type"], "remoteTextOffer");
            assert_eq!(offer["payload"], json!({"sequence":42}));
            assert!(s.event_current("owner", &offer));
        }
        let Output::Json(ready) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(ready["type"], "textFrameReady");
        assert_eq!(ready["payload"], json!({"generation":1}));
        assert_eq!(reply, json!({"pendingFrame":true}));
        assert!(s.event_current("owner", &ready));
        assert!(!s.event_current("other", &ready));
        let mut stale = ready.clone();
        stale["payload"]["generation"] = json!(2);
        assert!(!s.event_current("owner", &stale));
        s.acknowledge(&mut s.lock(), 2).unwrap();
        assert!(s.wait_text_frame(&mut s.lock(), "primary", 9).is_none());
        assert!(out.try_recv().is_err());
        s.lock().paste.simulated_focus = Some((8, 42));
        assert!(!s.event_current("owner", &ready));
    }
}

#[tokio::test]
async fn text_frame_ready_waits_for_queue_capacity() {
    let (s, _cmd, mut out) = waiting_text_session().await;
    s.receive(ipc::Packet::Binary(batch(1, 1, 0, 200, true)))
        .await
        .unwrap();
    s.delivered("owner", 1);
    while out.try_recv().is_ok() {}
    {
        let mut state = s.lock();
        state.paste.simulated_focus = Some((1, 12));
        s.activate_text(&mut state, 1);
        assert!(s.wait_text_frame(&mut state, "primary", 2).is_some());
        let tx = &state.view.as_ref().unwrap().tx;
        for _ in 0..tx.capacity() {
            assert!(tx.try_send(Output::Json(json!({"type":"busy"}))).is_ok());
        }
        s.acknowledge(&mut state, 1).unwrap();
    }
    for _ in 0..out.max_capacity() {
        let Output::Json(v) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(v["type"], "busy");
    }
    let Some(Output::Json(v)) = tokio::time::timeout(std::time::Duration::from_secs(1), out.recv())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(v["type"], "textFrameReady");
    assert!(s.event_current("owner", &v));
    s.cancel_text_frame(&mut s.lock());
    assert!(!s.event_current("owner", &v));
}

#[tokio::test]
async fn text_frame_full_queue_replays_source_before_ready() {
    for scenario in ["current", "switch", "timeout", "revoked", "cancel"] {
        let (s, _cmd, mut out) = waiting_text_session().await;
        frame(&s, "owner", 1, 1).await;
        while out.try_recv().is_ok() {}
        s.lock().paste.simulated_focus = Some((1, 42));
        event(&s, "clipboardOffer", json!({"offer":1,"sequence":42})).await;
        let Output::Json(original) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(original["type"], "remoteTextOffer");
        s.lock().reset_flow(true);
        s.receive(ipc::Packet::Binary(batch(2, 2, 0, 200, true)))
            .await
            .unwrap();
        s.delivered("owner", 2);
        while out.try_recv().is_ok() {}
        {
            let mut state = s.lock();
            state.paste.simulated_focus = Some((3, 42));
            s.activate_text(&mut state, 3);
            assert_eq!(
                s.wait_text_frame(&mut state, "primary", 4),
                Some(json!({"pendingFrame":true}))
            );
            let tx = &state.view.as_ref().unwrap().tx;
            for _ in 0..tx.capacity() {
                assert!(tx.try_send(Output::Json(json!({"type":"busy"}))).is_ok());
            }
            assert_eq!(tx.capacity(), 0);
            s.acknowledge(&mut state, 2).unwrap();
            s.acknowledge(&mut state, 2).unwrap();
            assert!(!*s.stop.borrow());
            match scenario {
                "switch" => state.paste.simulated_focus = Some((5, 42)),
                "timeout" => s.expire_text_frame(&mut state),
                "revoked" => state.revoked = true,
                "cancel" => s.cancel_text_frame(&mut state),
                _ => {}
            }
        }
        for _ in 0..out.max_capacity() {
            let Output::Json(v) = out.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(v["type"], "busy");
        }
        assert!(!s.event_current("owner", &original));
        for (kind, payload) in [
            ("remoteTextOffer", json!({"sequence":42})),
            ("textFrameReady", json!({"generation":1})),
        ] {
            let Some(Output::Json(v)) =
                tokio::time::timeout(std::time::Duration::from_secs(1), out.recv())
                    .await
                    .unwrap()
            else {
                panic!()
            };
            assert_eq!(v["type"], kind);
            assert_eq!(v["payload"], payload);
            assert_eq!(
                s.event_current("owner", &v),
                scenario == "current",
                "{scenario}"
            );
            assert!(!s.event_current("other", &v));
        }
        tokio::task::yield_now().await;
        assert!(out.try_recv().is_err());
        assert!(!*s.stop.borrow());
    }
}

#[tokio::test]
async fn text_frame_ready_rejects_stale_waiters() {
    for reason in [
        "blur",
        "switch",
        "revoke",
        "timeout",
        "cancel",
        "socket",
        "generation",
    ] {
        let (s, _cmd, mut out) = waiting_text_session().await;
        {
            let mut state = s.lock();
            state.paste.simulated_focus = Some((1, 12));
            s.activate_text(&mut state, 1);
            assert!(s.wait_text_frame(&mut state, "primary", 2).is_some());
        }
        s.receive(ipc::Packet::Binary(batch(1, 1, 0, 200, true)))
            .await
            .unwrap();
        s.delivered("owner", 1);
        while out.try_recv().is_ok() {}
        {
            let mut state = s.lock();
            match reason {
                "blur" => state.paste.simulated_focus = None,
                "switch" => {
                    state.paste.simulated_focus = Some((3, 12));
                    s.activate_text(&mut state, 3);
                }
                "revoke" => state.revoked = true,
                "timeout" => s.expire_text_frame(&mut state),
                "cancel" => s.cancel_text_frame(&mut state),
                "socket" => state.view.as_mut().unwrap().key = "replacement".into(),
                "generation" => state.authority.generation += 1,
                _ => unreachable!(),
            }
            s.acknowledge(&mut state, 1).unwrap();
            assert!(state.flow.interactive());
        }
        assert!(out.try_recv().is_err(), "{reason}");
    }
}

#[tokio::test]
async fn text_activation_replays_only_source_across_first_ack() {
    for delayed_body in [false, true] {
        let (mut s, mut cmd, mut out) = fixture();
        Arc::get_mut(&mut s).unwrap().sharing = Sharing {
            explicit: true,
            text_from_remote: true,
            text_to_remote: true,
            ..Default::default()
        };
        s.lock().text_listener = true;
        event(
            &s,
            "ready",
            json!({"width":200,"height":200,
            "textPasteV1":ipc::PASTE_V1,"textClipboardSyncV1":ipc::SYNC_V1}),
        )
        .await;
        event(&s, "capabilities", json!({"textClipboard":true})).await;
        while out.try_recv().is_ok() {}
        let activate = |lease, seq| {
            let mut state = s.lock();
            state.paste.simulated_focus = Some((lease, seq));
            s.activate_text(&mut state, lease);
        };
        activate(1, 42);
        assert_eq!(s.sync_active(&s.lock()), None);
        s.local_change();
        assert!(out.try_recv().is_err());
        frame(&s, "owner", 1, 1).await;
        assert_eq!(cmd.try_recv().unwrap()["type"], "ack");
        assert_eq!(s.sync_active(&s.lock()), Some(1));
        while out.try_recv().is_ok() {}
        event(&s, "clipboardOffer", json!({"offer":1,"sequence":42})).await;
        let Output::Json(original) = out.try_recv().unwrap() else {
            panic!()
        };
        assert!(s.event_current("owner", &original));
        let body = || event(&s, "clipboard", json!({"offer":1,"sequence":42,"text":"B"}));
        let old = if delayed_body {
            None
        } else {
            body().await;
            let Output::Json(old) = out.try_recv().unwrap() else {
                panic!()
            };
            assert!(s.event_current("owner", &old));
            assert!(s.remote_write_allowed(&s.lock(), 1, 1, 42, "B"));
            Some(old)
        };
        s.lock().paste.simulated_focus = None;
        if delayed_body {
            s.lock().reset_flow(true);
        }
        activate(2, 42);
        if delayed_body {
            assert!(out.try_recv().is_err());
            assert_eq!(s.sync_active(&s.lock()), None);
            s.receive(ipc::Packet::Binary(batch(2, 2, 0, 200, true)))
                .await
                .unwrap();
            s.delivered("owner", 2);
            while let Ok(item) = out.try_recv() {
                if let Output::Json(v) = item {
                    assert_ne!(v["type"], "remoteTextOffer");
                }
            }
            s.acknowledge(&mut s.lock(), 1).unwrap();
            assert!(out.try_recv().is_err());
            s.acknowledge(&mut s.lock(), 2).unwrap();
            assert_eq!(cmd.try_recv().unwrap()["type"], "ack");
        }
        let Output::Json(replay) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(replay["type"], "remoteTextOffer");
        assert_eq!(replay["payload"], json!({"sequence":42}));
        assert!(s.event_current("owner", &replay));
        assert!(!s.event_current("owner", &original));
        if let Some(old) = old {
            assert!(!s.event_current("owner", &old));
        }
        body().await;
        assert!(out.try_recv().is_err());
        for lease in [1, 2] {
            assert!(!s.take_remote_write(&mut s.lock(), lease, 1, 42, "B"));
        }
        let publish = |id: u32, seq| {
            s.record_read(&mut s.lock(), seq, "A");
            s.input(
                "owner",
                serde_json::from_value(json!({
                    "version":1,"sid":s.sid,"viewId":"primary","generation":1,"requestId":id,
                    "type":"textPublish","payload":{"id":id,"text":"A"}
                }))
                .unwrap(),
            )
            .unwrap();
        };
        publish(1, 42);
        assert!(cmd.try_recv().is_err());
        let Output::Json(rejected) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(rejected["payload"], json!({"id":1,"ok":false}));
        s.lock().view.as_mut().unwrap().key = "other".into();
        activate(3, 42);
        assert!(!s.event_current("other", &replay));
        assert!(out.try_recv().is_err());
        s.lock().view.as_mut().unwrap().key = "owner".into();
        activate(4, 43);
        assert!(out.try_recv().is_err());
        publish(2, 43);
        let fresh = cmd.try_recv().unwrap();
        assert_eq!(fresh["type"], "textPublish");
        assert!(s.paste_write_allowed(&fresh));
    }
}

#[tokio::test]
async fn manual_write_consumes_only_the_active_body_without_echo() {
    let (mut s, mut cmd, mut out) = fixture();
    Arc::get_mut(&mut s).unwrap().sharing = Sharing {
        explicit: true,
        text_from_remote: true,
        text_to_remote: true,
        ..Default::default()
    };
    s.lock().text_listener = true;
    event(
        &s,
        "ready",
        json!({"width":200,"height":200,
        "textPasteV1":ipc::PASTE_V1,"textClipboardSyncV1":ipc::SYNC_V1}),
    )
    .await;
    event(&s, "capabilities", json!({"textClipboard":true})).await;
    frame(&s, "owner", 1, 1).await;
    while out.try_recv().is_ok() {}
    assert_eq!(cmd.try_recv().unwrap()["type"], "ack");
    s.lock().paste.simulated_focus = Some((1, 42));
    event(&s, "clipboardOffer", json!({"offer":1,"sequence":42})).await;
    assert!(!s.remote_write_allowed(&s.lock(), 1, 1, 42, "B"));
    event(&s, "clipboard", json!({"offer":1,"sequence":42,"text":"B"})).await;
    for kind in ["remoteTextOffer", "clipboard"] {
        let Output::Json(v) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(v["type"], kind);
        assert!(s.event_current("owner", &v));
    }
    assert!(s.remote_write_allowed(&s.lock(), 1, 1, 42, "B"));
    s.lock().paste.simulated_focus = None;
    assert!(!s.take_remote_write(&mut s.lock(), 1, 1, 42, "B"));
    s.lock().paste.simulated_focus = Some((2, 42));
    assert!(!s.take_remote_write(&mut s.lock(), 2, 1, 42, "B"));
    event(&s, "clipboardOffer", json!({"offer":2,"sequence":42})).await;
    event(&s, "clipboard", json!({"offer":2,"sequence":42,"text":"B"})).await;
    assert!(s.take_remote_write(&mut s.lock(), 2, 2, 42, "B"));
    assert!(!s.take_remote_write(&mut s.lock(), 2, 2, 42, "B"));
    s.record_read(&mut s.lock(), 42, "A");
    s.input(
        "owner",
        serde_json::from_value(json!({
            "version":1,"sid":s.sid,"viewId":"primary","generation":1,"requestId":1,
            "type":"textPublish","payload":{"id":1,"text":"A"}
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(cmd.try_recv().is_err());
}

#[tokio::test]
async fn remote_text_offer_fences_manual_and_directional_writes() {
    for inbound in [true, false] {
        let (mut s, _cmd, mut out) = fixture();
        Arc::get_mut(&mut s).unwrap().sharing = Sharing {
            explicit: true,
            text_from_remote: inbound,
            text_to_remote: !inbound,
            ..Default::default()
        };
        s.lock().text_listener = true;
        event(
            &s,
            "ready",
            json!({"width":200,"height":200,
            "textPasteV1":ipc::PASTE_V1,"textClipboardSyncV1":ipc::SYNC_V1}),
        )
        .await;
        event(&s, "capabilities", json!({"textClipboard":true})).await;
        frame(&s, "owner", 1, 1).await;
        while out.try_recv().is_ok() {}
        let announce = |offer: u64, sequence: u32| {
            event(
                &s,
                "clipboardOffer",
                json!({"offer":offer,"sequence":sequence}),
            )
        };
        let body = |offer: u64, sequence: u32| {
            event(
                &s,
                "clipboard",
                json!({"offer":offer,"sequence":sequence,"text":"same"}),
            )
        };
        let write = |seq| {
            let mut state = s.lock();
            let offer = state.paste.latest_offer;
            s.take_remote_write(&mut state, 11, offer, seq, "same")
        };
        let check_offer = |out: &mut mpsc::Receiver<Output>, sequence: u32| {
            let Output::Json(hint) = out.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(hint["type"], "remoteTextOffer");
            assert_eq!(hint["payload"], json!({"sequence":sequence}));
            assert!(s.event_current("owner", &hint));
            hint
        };
        // Same foreground window, but this pane has not been activated.
        announce(1, 5).await;
        body(1, 5).await;
        assert!(out.try_recv().is_err() && !write(5));
        s.lock().paste.simulated_focus = Some((10, 5));
        announce(2, 5).await;
        body(2, 5).await;
        if !inbound {
            assert!(out.try_recv().is_err() && !write(5));
            continue;
        }
        check_offer(&mut out, 5);
        s.local_change();
        let Output::Json(manual) = out.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(manual["type"], "clipboard");
        assert_eq!(manual["payload"], json!({"text":"same"}));
        assert!(s.event_current("owner", &manual));
        assert!(!s.event_current("other", &manual));
        s.lock().view.as_mut().unwrap().key = "replacement".into();
        assert!(!s.event_current("replacement", &manual));
        s.lock().view.as_mut().unwrap().key = "owner".into();
        assert!(out.try_recv().is_err());
        s.lock().paste.simulated_focus = Some((11, 5));
        assert!(!write(5));
        assert!(!s.event_current("owner", &manual));
        assert!(!s.take_remote_write(&mut s.lock(), 10, 2, 5, "same"));
        announce(3, 5).await;
        let hint = check_offer(&mut out, 5);
        s.lock().paste.simulated_focus = Some((11, 6));
        assert!(!s.event_current("owner", &hint));
        body(3, 5).await;
        body(3, 6).await;
        announce(4, 5).await;
        body(4, 5).await;
        assert!(out.try_recv().is_err() && !write(6));
        announce(5, 6).await;
        let hint = check_offer(&mut out, 6);
        announce(6, 6).await;
        assert!(!s.event_current("owner", &hint));
        check_offer(&mut out, 6);
        body(5, 6).await;
        assert!(out.try_recv().is_err());
        body(6, 6).await;
        let Output::Json(old) = out.try_recv().unwrap() else {
            panic!()
        };
        assert!(s.event_current("owner", &old));
        announce(7, 6).await;
        check_offer(&mut out, 6);
        assert!(!s.event_current("owner", &old) && !write(6));
        body(7, 6).await;
        let Output::Json(stale) = out.try_recv().unwrap() else {
            panic!()
        };
        s.lock().paste.simulated_focus = Some((11, 7));
        assert!(!s.event_current("owner", &stale) && !write(6) && !write(7));
        announce(8, 7).await;
        check_offer(&mut out, 7);
        body(8, 7).await;
        let Output::Json(current) = out.try_recv().unwrap() else {
            panic!()
        };
        assert!(s.event_current("owner", &current));
        assert!(!s.take_remote_write(&mut s.lock(), 11, 7, 7, "same"));
        assert!(!s.take_remote_write(&mut s.lock(), 11, 8, 7, "wrong"));
        assert!(write(7) && !write(7));
        body(8, 7).await;
        assert!(out.try_recv().is_err());
    }
}

#[tokio::test]
async fn text_owner_rejects_late_clipboard_until_matching_reset() {
    let (mut s, mut cmd, mut out) = fixture();
    Arc::get_mut(&mut s).unwrap().sharing.text_from_remote = true;
    event(
        &s,
        "ready",
        json!({"width":200,"height":200,"textPasteV1":ipc::PASTE_V1}),
    )
    .await;
    out.try_recv().unwrap();
    for id in 1..=2 {
        s.reset_text(&mut s.lock()).unwrap();
        assert_eq!(
            cmd.try_recv().unwrap(),
            json!({"type":"textReset","payload":{"id":id}})
        );
    }
    event(&s, "textResetDone", json!({"id":1})).await;
    event(&s, "clipboard", json!({"text":"A"})).await;
    assert!(out.try_recv().is_err());
    event(&s, "textResetDone", json!({"id":2})).await;
    event(&s, "clipboard", json!({"text":"B"})).await;
    let Output::Json(msg) = out.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(msg["payload"], json!({"text":"B"}));
}
