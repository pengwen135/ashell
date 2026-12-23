use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

struct Login {
    session: Arc<Session>,
    commands: crate::service::rdp::commands::Receiver,
    ticket: String,
    token: String,
    dir: tempfile::TempDir,
}

impl Login {
    async fn new() -> Self {
        Self::with_sharing(Sharing {
            drive: true,
            text_to_remote: true,
            explicit: true,
            ..Default::default()
        })
        .await
    }

    async fn with_sharing(sharing: Sharing) -> Self {
        Self::with_target(sharing, "example.test", 3389).await
    }

    async fn with_target(sharing: Sharing, host: &str, port: u16) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("login.db");
        let db = models::init_pool(&db_path).await.unwrap();
        let sid = secret();
        let grant = Ticket::new(None, 1);
        let ticket = grant.token.clone();
        let authority = Authority::default();
        let token = authority.token.clone();
        let (commands, rx) = crate::service::rdp::commands::channel(64);
        let session = Arc::new(Session {
            drive: Some(Arc::new(files::Drive::new(&sid, &db_path).unwrap())),
            sharing,
            sid,
            db,
            host: host.into(),
            port,
            state: Mutex::new(State {
                authority,
                ticket: Some(grant),
                size: Some((200, 200)),
                ..Default::default()
            }),
            commands,
            handover_change: Notify::new(),
            start: Notify::new(),
            stop: watch::channel(false).0,
            exited: watch::channel(false).0,
            _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
        });
        SESSIONS
            .lock()
            .unwrap()
            .insert(session.sid.clone(), session.clone());
        Self {
            session,
            commands: rx,
            ticket,
            token,
            dir,
        }
    }

    fn home(&self) -> (String, mpsc::Receiver<Output>) {
        let (_, key, rx) = attach(&self.ticket, "home".into()).unwrap();
        (key, rx)
    }

    fn grant(&self) -> Control {
        authorized(&self.session.sid, &self.token).unwrap()
    }

    fn guest(&self) -> (String, mpsc::Receiver<Output>) {
        let result = self.grant().ticket("guest".into(), 1, true).unwrap();
        let ticket = result["ticket"].as_str().unwrap();
        assert!(attach(ticket, "other".into()).is_err());
        let (_, key, rx) = attach(ticket, "guest".into()).unwrap();
        assert!(attach(ticket, "guest".into()).is_err());
        (key, rx)
    }

    async fn full(&self, epoch: u32, seq: u32) {
        self.session
            .receive(ipc::Packet::Binary(batch(epoch, seq, 0, 200, true)))
            .await
            .unwrap();
    }

    fn send(
        &self,
        key: &str,
        view: &str,
        generation: u64,
        kind: &str,
        payload: Value,
    ) -> AppResult<()> {
        self.session.input(
            key,
            serde_json::from_value(envelope(&self.session.sid, view, generation, kind, payload))
                .unwrap(),
        )
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        self.session.finish();
    }
}

fn envelope(sid: &str, view: &str, generation: u64, kind: &str, payload: Value) -> Value {
    json!({"sid":sid,"viewId":view,"generation":generation,"version":1,"requestId":1,
        "type":kind,"payload":payload})
}

fn json_event(rx: &mut mpsc::Receiver<Output>, kind: &str) -> Value {
    let Output::Json(event) = rx.try_recv().unwrap() else {
        panic!("expected {kind}")
    };
    assert_eq!(event["type"], kind);
    event
}

#[tokio::test]
async fn frame_mode_requires_marker_and_survives_only_completed_handover() {
    let mut login = Login::new().await;
    let (home, mut owner) = login.home();
    let s = &login.session;
    let request = json!({"mode":"60"});
    assert!(login
        .send(&home, "home", 1, "frameMode", request.clone())
        .is_err());
    let packet = |kind: &str, payload| {
        ipc::Packet::Event(ipc::Event {
            kind: kind.into(),
            payload,
        })
    };
    s.receive(packet(
        "ready",
        json!({"width":200,"height":200,"framePacingV1":ipc::PACING}),
    ))
    .await
    .unwrap();
    json_event(&mut owner, "ready");
    assert!(login
        .send(&home, "home", 1, "textureBind", json!({"resource":4}))
        .is_err());
    login
        .send(&home, "home", 1, "frameMode", request.clone())
        .unwrap();
    assert_eq!(
        login.commands.try_recv().unwrap(),
        json!({"type":"frameMode","payload":request})
    );
    s.receive(packet("frameState",json!({"mode":"60","targetFps":60,"codec":"avc444","decoder":"hardware","capsVersion":10,"hardwarePictures":3,"decodeLuid":12,"firstSubresource":0}))).await.unwrap();
    let old = json_event(&mut owner, "frameState");
    assert!(s.event_current(&home, &old));
    assert!(old["payload"].get("decodeLuid").is_none());
    let (guest, mut target) = login.guest();
    json_event(&mut target, "ready");
    assert!(!s.event_current(&home, &old));
    assert!(login
        .send(&guest, "guest", 1, "frameMode", request.clone())
        .is_err());
    assert!(login
        .send(&home, "home", 1, "frameMode", request.clone())
        .is_err());
    login.full(2, 1).await;
    assert!(matches!(target.try_recv(), Ok(Output::Frame(_))));
    s.delivered(&guest, 1);
    login
        .send(&guest, "guest", 1, "ack", json!({"seq":1}))
        .unwrap();
    json_event(&mut target, "ownership");
    let replay = json_event(&mut target, "frameState");
    assert!(s.event_current(&guest, &replay));
    assert_eq!(old["payload"], replay["payload"]);
    assert!(login
        .send(&home, "home", 2, "frameMode", request.clone())
        .is_err());
    login
        .send(&guest, "guest", 2, "frameMode", request)
        .unwrap();
}

#[test]
fn audio_create_volume_is_optional_bounded_and_integral() {
    let mut p = json!({"hostId":1,"width":200,"height":200});
    let parse = |v: &Value| serde_json::from_value::<Create>(v.clone()).map(|r| r.audio_volume);
    assert_eq!(parse(&p).unwrap(), 100);
    for v in [0, 37, 100] {
        p["audioVolume"] = json!(v);
        assert_eq!(parse(&p).unwrap(), v);
    }
    for bad in [json!(-1), json!(101), json!(1.5), json!("7"), Value::Null] {
        p["audioVolume"] = bad;
        assert!(parse(&p).is_err());
    }
}

#[tokio::test]
async fn audio_initial_mute_waits_then_distinguishes_failure_and_recovery() {
    let login = Login::new().await;
    let (home, mut owner) = login.home();
    let s = &login.session;
    s.lock().audio_requested = true;
    s.lock().initial_volume = Some(0);
    let packet = |kind: &str, payload| {
        ipc::Packet::Event(ipc::Event {
            kind: kind.into(),
            payload,
        })
    };
    s.receive(packet(
        "ready",
        json!({"width":200,"height":200,
        "audioPlaybackV1":ipc::AUDIO_V1,"audioInitV1":ipc::AUDIO_INIT}),
    ))
    .await
    .unwrap();
    json_event(&mut owner, "ready");
    assert_eq!(
        json_event(&mut owner, "audioState")["payload"],
        json!({"volume":0,"available":false,"waiting":true})
    );
    login
        .send(&home, "home", 1, "audioVolume", json!({"volume":24}))
        .unwrap();
    for invalid in [
        json!({"volume":24,"available":true,"waiting":true}),
        json!({"volume":24,"available":false,"waiting":1}),
    ] {
        s.receive(packet("audioState", invalid)).await.unwrap();
        assert!(owner.try_recv().is_err());
    }
    for available in [false, true] {
        let p = json!({"volume":24,"available":available,"waiting":false});
        s.receive(packet("audioState", p.clone())).await.unwrap();
        assert_eq!(json_event(&mut owner, "audioState")["payload"], p);
    }
}

#[tokio::test]
async fn audio_volume_requires_desktop_negotiation_and_current_owner() {
    for (requested, marker) in [
        (false, ipc::AUDIO_V1),
        (true, "legacy"),
        (true, ipc::AUDIO_V1),
    ] {
        let mut login = Login::new().await;
        let (home, mut owner) = login.home();
        let s = &login.session;
        s.lock().audio_requested = requested;
        let packet = |kind: &str, payload| {
            ipc::Packet::Event(ipc::Event {
                kind: kind.to_owned(),
                payload,
            })
        };
        s.receive(packet(
            "ready",
            json!({"width":200,"height":200,"audioPlaybackV1":marker}),
        ))
        .await
        .unwrap();
        json_event(&mut owner, "ready");
        let adjust = |p| login.send(&home, "home", 1, "audioVolume", p);
        if !requested || marker != ipc::AUDIO_V1 {
            assert!(adjust(json!({"volume":0})).is_err());
            s.receive(packet("audioState", json!({"volume":1,"available":true})))
                .await
                .unwrap();
            assert!(owner.try_recv().is_err() && login.commands.try_recv().is_err());
            continue;
        }
        assert_eq!(
            json_event(&mut owner, "audioState")["payload"],
            json!({"volume":100,"available":false})
        );
        for p in [
            json!({}),
            json!({"volume":-1}),
            json!({"volume":101}),
            json!({"volume":"1"}),
            json!({"volume":0.5}),
            json!({"volume":true}),
            json!({"volume":1,"other":0}),
        ] {
            assert!(adjust(p).is_err());
        }
        for volume in [0, 37, 100] {
            adjust(json!({"volume":volume})).unwrap();
        }
        for volume in [0, 37, 100] {
            assert_eq!(
                login.commands.try_recv().unwrap(),
                json!({"type":"audioVolume","payload":{"volume":volume}})
            );
        }
        s.receive(packet("audioState", json!({"volume":101,"available":true})))
            .await
            .unwrap();
        assert!(owner.try_recv().is_err());
        let audio = json!({"volume":37,"available":true});
        s.receive(packet("audioState", audio.clone()))
            .await
            .unwrap();
        let stale = json_event(&mut owner, "audioState");
        assert!(s.event_current(&home, &stale));
        let (guest, mut target) = login.guest();
        json_event(&mut target, "ready");
        assert!(!s.event_current(&home, &stale));
        assert!(login
            .send(&guest, "guest", 1, "audioVolume", json!({"volume":0}))
            .is_err());
        assert!(login
            .send(&home, "home", 1, "audioVolume", json!({"volume":0}))
            .is_err());
        login.full(2, 1).await;
        assert!(matches!(target.try_recv(), Ok(Output::Frame(_))));
        s.delivered(&guest, 1);
        login
            .send(&guest, "guest", 1, "ack", json!({"seq":1}))
            .unwrap();
        json_event(&mut target, "ownership");
        let replay = json_event(&mut target, "audioState");
        assert_eq!(replay["payload"], audio);
        assert!(s.event_current(&guest, &replay));
        assert!(!s.event_current(&guest, &stale));
        assert!(login
            .send(&home, "home", 2, "audioVolume", json!({"volume":0}))
            .is_err());
        login
            .send(&guest, "guest", 2, "audioVolume", json!({"volume":0}))
            .unwrap();
    }
}

#[tokio::test]
async fn stale_authority_and_queued_frames_cannot_cross_the_switch() {
    let mut login = Login::new().await;
    let (home, mut owner) = login.home();
    let control = login.grant();
    assert!(control.ticket("home".into(), 1, true).is_err());
    assert!(control.ticket("guest".into(), 2, true).is_err());
    let task = control
        .with_drive(|d| {
            d.start(files::Start::Upload {
                name: "a.txt".into(),
                size: 3,
                relative_path: None,
            })
        })
        .unwrap();
    let id = task["transferId"].as_str().unwrap().to_owned();
    let upload = control
        .with_drive(|d| d.begin_upload(id.clone(), Body::from("abc")))
        .unwrap();
    login
        .session
        .emit(&login.session.lock(), "clipboard", json!({"text":"old"}));
    let stale = json_event(&mut owner, "clipboard");
    assert!(login.session.event_current(&home, &stale));
    let (guest, mut target) = login.guest();
    let session = &login.session;
    assert_eq!(json_event(&mut target, "ready")["payload"]["preview"], true);
    assert!(control.ticket("another".into(), 1, true).is_err());
    assert!(login
        .send(&guest, "guest", 1, "releaseAll", json!({}))
        .is_err());
    assert!(login.send(&guest, "home", 1, "refresh", json!({})).is_err());
    for _ in 0..10 {
        login.send(&home, "home", 1, "refresh", json!({})).unwrap();
    }
    login.full(2, 1).await;
    assert!(login
        .send(&guest, "guest", 1, "ack", json!({"seq":1}))
        .is_err());
    session.delivered(&home, 1);
    login
        .send(&home, "home", 1, "ack", json!({"seq":1}))
        .unwrap();
    login
        .send(&home, "home", 1, "text", json!({"text":"active"}))
        .unwrap();
    assert!(session.canvas_pending(&guest, 1));
    session
        .receive(ipc::Packet::Binary(batch(2, 2, 1, 20, false)))
        .await
        .unwrap();
    assert!(!session.canvas_pending(&guest, 2));
    assert!(matches!(owner.try_recv(), Ok(Output::Frame(_))));
    assert!(matches!(owner.try_recv(), Ok(Output::Frame(_))));
    // The old owner can still render, but queued clipboard data freezes at ticket issuance.
    assert!(!session.event_current(&home, &stale));
    assert!(!session.event_current(&guest, &stale));
    assert!(matches!(target.try_recv(), Ok(Output::Frame(_))));
    session.delivered(&guest, 1);
    assert!(login
        .send(&guest, "guest", 1, "ack", json!({"seq":2}))
        .is_err());
    login
        .send(&guest, "guest", 1, "ack", json!({"seq":1}))
        .unwrap();
    assert!(!session.canvas_pending(&home, 2));
    assert!(!session.event_current(&home, &stale));
    assert!(!session.event_current(&guest, &stale));
    assert!(login
        .send(&guest, "guest", 1, "ack", json!({"seq":1}))
        .is_err());
    assert!(login
        .send(&home, "home", 2, "text", json!({"text":"stale"}))
        .is_err());
    assert!(login
        .send(&guest, "guest", 2, "text", json!({"text":"rebuilding"}))
        .is_err());
    let old = json_event(&mut owner, "ownership");
    let new = json_event(&mut target, "ownership");
    assert_eq!(old["payload"], json!({"active":false}));
    assert_eq!(new["generation"], 2);
    assert!(session.event_current(&guest, &new));
    assert!(!session.event_current(&home, &new));
    assert_eq!(new["payload"]["drive"], true);
    assert_eq!(new["payload"]["textClipboard"], true);
    assert_eq!(new["payload"]["textToRemote"], true);
    assert_eq!(new["payload"]["textFromRemote"], false);
    assert!(authorized(&session.sid, &login.token).is_err());
    assert!(control.with_drive(|d| d.cancel(&id)).is_err());
    assert!(control.disconnect().await.is_err());
    let active = authorized(
        &session.sid,
        new["payload"]["controlToken"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        active.with_drive(|d| Ok(d.tasks())).unwrap()[0]["status"],
        "running"
    );
    let placed = upload.await.unwrap();
    assert_eq!(placed["status"], "completed");
    assert_eq!(placed["placedPath"], "a.txt");
    let tasks = active.with_drive(|d| Ok(d.tasks())).unwrap();
    assert_eq!(tasks[0], placed);
    assert_eq!(active.with_drive(|d| d.cancel(&id)).unwrap(), placed);
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["transferId"], id);
    assert_eq!(tasks[0]["status"], "completed");
    let mut kinds = vec![];
    while let Ok(c) = login.commands.try_recv() {
        kinds.push(c["type"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        kinds,
        [
            "releaseAll",
            "refresh",
            "ack",
            "text",
            "releaseAll",
            "refresh"
        ]
    );
    login.full(3, 3).await;
    session.delivered(&guest, 3);
    login
        .send(&guest, "guest", 2, "ack", json!({"seq":3}))
        .unwrap();
    session.detach(&home);
    login
        .send(&guest, "guest", 2, "text", json!({"text":"still live"}))
        .unwrap();
    session.detach(&guest);
    assert!(active.ticket("guest".into(), 1, false).is_err());
    let grant = active.ticket("guest".into(), 2, false).unwrap();
    let (_, key, mut resumed) = attach(grant["ticket"].as_str().unwrap(), "guest".into()).unwrap();
    session.detach(&guest);
    assert_eq!(json_event(&mut resumed, "ready")["generation"], 2);
    assert_eq!(session.lock().view.as_ref().unwrap().key, key);
    assert_eq!(active.with_drive(|d| Ok(d.tasks())).unwrap(), tasks);
}

#[tokio::test]
async fn deadline_and_abandoned_preview_preserve_the_controller() {
    let login = Login::new().await;
    let (home, mut owner) = login.home();
    let session = &login.session;
    let grant = login.grant().ticket("guest".into(), 1, true).unwrap();
    session.lock().ticket.as_mut().unwrap().issued -= TICKET_TTL;
    assert!(attach(grant["ticket"].as_str().unwrap(), "guest".into()).is_err());
    tokio::select! {
        _ = session.handover_timer() => panic!(),
        event = timeout(Duration::from_secs(2),owner.recv()) => {
            let Some(Output::Json(msg)) = event.unwrap() else { panic!() };
            assert_eq!(msg["type"],"handoverFailed");
        }
    }
    let (guest, mut target) = login.guest();
    login.full(2, 1).await;
    session.delivered(&guest, 1);
    session.lock().preview.as_mut().unwrap().issued -= TICKET_TTL;
    assert!(login
        .send(&guest, "guest", 1, "ack", json!({"seq":1}))
        .is_err());
    assert!(target.is_closed());
    let ready = json_event(&mut target, "ready");
    assert!(!session.event_current(&guest, &ready));
    assert!(matches!(owner.try_recv(), Ok(Output::Frame(_))));
    assert_eq!(json_event(&mut owner, "handoverFailed")["generation"], 1);
    session.delivered(&home, 1);
    login
        .send(&home, "home", 1, "ack", json!({"seq":1}))
        .unwrap();
    login
        .send(&home, "home", 1, "text", json!({"text":"still active"}))
        .unwrap();
    let (next, _rx) = login.guest();
    session.detach(&guest);
    assert_eq!(session.lock().preview.as_ref().unwrap().target.key, next);
    session.detach(&next);
    assert_eq!(
        json_event(&mut owner, "handoverFailed")["payload"],
        json!({})
    );
    assert!(login.grant().current().is_ok());
}

#[tokio::test]
async fn return_or_disconnect_during_preview_keeps_one_ack_and_one_login() {
    for explicit in [false, true] {
        let mut login = Login::new().await;
        let (home, mut owner) = login.home();
        let (guest, _target) = login.guest();
        let session = &login.session;
        login.full(2, 1).await;
        session.delivered(&guest, 1);
        login
            .send(&guest, "guest", 1, "ack", json!({"seq":1}))
            .unwrap();
        if explicit {
            login.send(&guest, "guest", 2, "return", json!({})).unwrap();
            login.send(&guest, "guest", 2, "return", json!({})).unwrap();
            login.full(3, 2).await;
        }
        session.detach(&guest);
        if !explicit {
            login.full(3, 2).await;
        }
        assert!(matches!(owner.try_recv(), Ok(Output::Frame(_))));
        let inactive = json_event(&mut owner, "ownership");
        assert!(session.event_current(&home, &inactive));
        assert_eq!(json_event(&mut owner, "ready")["payload"]["preview"], true);
        session.delivered(&home, 2);
        login
            .send(&home, "home", 2, "ack", json!({"seq":2}))
            .unwrap();
        assert!(matches!(owner.try_recv(), Ok(Output::Frame(_))));
        assert_eq!(json_event(&mut owner, "ownership")["generation"], 3);
        assert!(session.lock().detached.is_none());
        let mut acks = vec![];
        let mut refresh = 0;
        while let Ok(c) = login.commands.try_recv() {
            match c["type"].as_str().unwrap() {
                "ack" => acks.push(c["payload"]["seq"].as_u64().unwrap()),
                "refresh" => refresh += 1,
                "releaseAll" => (),
                _ => panic!(),
            }
        }
        assert_eq!(acks, [1, 2]);
        assert_eq!(refresh, 2);
        assert!(!*session.stop.borrow());
    }
}

// A small loopback-only client exercises the actual Axum upgrade and WS loop
// without adding a test dependency or connecting to a remote RDP server.
struct Socket(TcpStream);

impl Socket {
    async fn open(addr: std::net::SocketAddr, view: &str, ticket: &str) -> Self {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let request = format!("GET /api/rdp/stream HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://tauri.localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        while !response.ends_with(b"\r\n\r\n") {
            assert!(response.len() < 8192);
            response.push(stream.read_u8().await.unwrap());
        }
        assert!(response.starts_with(b"HTTP/1.1 101"));
        let mut ws = Self(stream);
        ws.send(json!({"type":"attach","viewId":view,"ticket":ticket}))
            .await;
        ws
    }

    async fn send(&mut self, data: Value) {
        let mut data = serde_json::to_vec(&data).unwrap();
        let mut frame = vec![0x81];
        if data.len() < 126 {
            frame.push(0x80 | data.len() as u8);
        } else {
            frame.push(0xfe);
            frame.extend_from_slice(&(data.len() as u16).to_be_bytes());
        }
        let mask = rand::random::<[u8; 4]>();
        frame.extend_from_slice(&mask);
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
        frame.extend(data);
        self.0.write_all(&frame).await.unwrap();
    }

    async fn read(&mut self, opcode: u8) -> Vec<u8> {
        assert_eq!(self.0.read_u8().await.unwrap(), 0x80 | opcode);
        let len = match self.0.read_u8().await.unwrap() {
            126 => u64::from(self.0.read_u16().await.unwrap()),
            127 => self.0.read_u64().await.unwrap(),
            n => u64::from(n),
        };
        assert!(len <= 200_000);
        let mut buf = vec![0; len as usize];
        self.0.read_exact(&mut buf).await.unwrap();
        buf
    }

    async fn event(&mut self, session: &Session, view: &str, kind: &str, generation: u64) -> Value {
        let e: Value = serde_json::from_slice(&self.read(1).await).unwrap();
        assert_eq!(e["version"], 1);
        assert_eq!(e["type"], kind);
        assert_eq!(e["generation"], generation);
        assert_eq!(e["viewId"], view);
        assert_eq!(e["sid"], session.sid);
        assert!(e["requestId"].is_string());
        e["payload"].clone()
    }
}

#[tokio::test]
async fn rdp_axum_direct_handover_and_reclaim() {
    timeout(Duration::from_secs(15), async {
        let mut login = Login::new().await;
        let s = &login.session;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = crate::routers::build_router(AppState {
            db: s.db.clone(),
            desktop: true,
            config: Arc::new(crate::config::AppConfig {
                api_addr: addr.to_string(),
                token: "management".into(),
                db_path: login.dir.path().join("login.db"),
                crypto_key: [0; 32],
            }),
        });
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        s.lock().size = None;
        let mut home = Socket::open(addr, "home", &login.ticket).await;
        s.start.notified().await;
        let size = json!({"width":200,"height":200});
        s.receive(ipc::Packet::Event(ipc::Event {
            kind: "ready".into(),
            payload: size.clone(),
        }))
        .await
        .unwrap();
        assert_eq!(home.event(s, "home", "ready", 1).await, size);
        login.full(1, 1).await;
        assert_eq!(home.read(2).await, batch(1, 1, 0, 200, true));
        home.send(envelope(&s.sid, "home", 1, "ack", json!({"seq":1})))
            .await;
        assert_eq!(
            login.commands.recv().await.unwrap(),
            json!({"type":"ack","payload":{"seq":1}})
        );
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let grant = |token: &str, generation: u64| {
            http.post(format!("http://{addr}/api/rdp/sessions/{}/tickets", s.sid))
                .header("origin", "http://tauri.localhost")
                .header("x-auth-token", "management")
                .header("X-RDP-Control", token)
                .json(&json!({"viewId":"guest","purpose":"handover","generation":generation}))
        };
        assert_eq!(grant(&login.token, 2).send().await.unwrap().status(), 403);
        let response = grant(&login.token, 1).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let grant_data = response.json::<Value>().await.unwrap()["data"].clone();
        assert_eq!(grant_data["generation"], 1);
        assert_eq!(grant_data["expiresIn"], 15);
        assert!(grant_data.get("controlToken").is_none());
        let mut guest = Socket::open(addr, "guest", grant_data["ticket"].as_str().unwrap()).await;
        let preview = json!({"preview":true,"width":200,"height":200});
        assert_eq!(guest.event(s, "guest", "ready", 1).await, preview);
        login.full(2, 2).await;
        assert_eq!(guest.read(2).await, batch(2, 2, 0, 200, true));
        assert_eq!(home.read(2).await, batch(2, 2, 0, 200, true));
        // A hidden home receives the frame but never ACKs.
        guest
            .send(envelope(&s.sid, "guest", 1, "ack", json!({"seq":2})))
            .await;
        let active = guest.event(s, "guest", "ownership", 2).await;
        assert_eq!(active["active"], true);
        assert_eq!(active["textToRemote"], true);
        assert_eq!(active["textFromRemote"], false);
        assert_eq!(
            home.event(s, "home", "ownership", 2).await,
            json!({"active":false})
        );
        assert_eq!(grant(&login.token, 1).send().await.unwrap().status(), 403);
        let transfers = |token: &str| {
            http.post(format!(
                "http://{addr}/api/rdp/sessions/{}/transfers",
                s.sid
            ))
            .header("origin", "http://tauri.localhost")
            .header("x-auth-token", "management")
            .header("X-RDP-Control", token)
            .json(&json!({"direction":"upload","name":"abc.txt","size":3,"relativePath":"abc.txt"}))
        };
        assert_eq!(transfers(&login.token).send().await.unwrap().status(), 403);
        let guest_token = active["controlToken"].as_str().unwrap();
        assert_eq!(transfers(guest_token).send().await.unwrap().status(), 200);
        let exchange=std::path::Path::new(s.drive.as_ref().unwrap().path().unwrap())
            .join("下载").join("project");
        std::fs::create_dir(&exchange).unwrap();
        std::fs::write(exchange.join("data.txt"),b"sample").unwrap();
        let base=format!("http://{addr}/api/rdp/sessions/{}",s.sid);
        let request=|req:reqwest::RequestBuilder,token:&str| {
            req.header("origin","http://tauri.localhost")
                .header("x-auth-token","management").header("X-RDP-Control",token)
        };
        let list=request(http.get(format!("{base}/files")),guest_token)
            .send().await.unwrap().json::<Value>().await.unwrap();
        let item=&list["data"][0];
        assert_eq!(item["directory"],true);
        assert_eq!(item["size"],6);
        let snapshot=|confirmed:bool| request(http.post(format!("{base}/transfers")),guest_token)
            .json(&json!({"direction":"download","fileId":item["fileId"],"confirmSnapshot":confirmed}));
        assert_eq!(snapshot(false).send().await.unwrap().status(),403);
        let response=snapshot(true).send().await.unwrap();
        assert_eq!(response.status(),200);
        let job=response.json::<Value>().await.unwrap()["data"].clone();
        assert!(job["bytesTotal"].as_u64().unwrap()>22);
        let content=format!("{base}/transfers/{}/content",job["transferId"].as_str().unwrap());
        home.send(envelope(&s.sid, "home", 2, "reclaim", json!({})))
            .await;
        assert_eq!(home.event(s, "home", "ready", 2).await, preview);
        login.full(3, 3).await;
        assert_eq!(home.read(2).await, batch(3, 3, 0, 200, true));
        assert_eq!(guest.read(2).await, batch(3, 3, 0, 200, true));
        home.send(envelope(&s.sid, "home", 2, "ack", json!({"seq":3})))
            .await;
        assert_eq!(
            guest.event(s, "guest", "ownership", 3).await,
            json!({"active":false})
        );
        drop(guest);
        let back = home.event(s, "home", "ownership", 3).await;
        assert_eq!(back["active"], true);
        assert_eq!(back["textToRemote"], true);
        assert_eq!(back["textFromRemote"], false);
        assert!(authorized(&s.sid, active["controlToken"].as_str().unwrap()).is_err());
        assert!(authorized(&s.sid, back["controlToken"].as_str().unwrap()).is_ok());
        assert_eq!(transfers(guest_token).send().await.unwrap().status(), 403);
        assert_eq!(s.drive.as_ref().unwrap().tasks().len(), 2);
        assert_eq!(request(http.get(&content),guest_token).send().await.unwrap().status(),403);
        let response=request(http.get(&content),back["controlToken"].as_str().unwrap()).send().await.unwrap();
        assert_eq!(response.status(),200);
        assert_eq!(response.headers()["content-type"],"application/octet-stream");
        assert_eq!(response.headers()["content-disposition"],"attachment");
        let bytes=response.bytes().await.unwrap();
        assert_eq!(job["bytesTotal"],bytes.len());
        assert!(bytes.starts_with(b"PK"));
        assert!(zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap().by_name("project/data.txt").is_ok());
        home.send(envelope(
            &s.sid,
            "home",
            3,
            "text",
            json!({"text":"active"}),
        ))
        .await;
        let mut acks = vec![];
        loop {
            let cmd = login.commands.recv().await.unwrap();
            match cmd["type"].as_str().unwrap() {
                "text" => break,
                "ack" => acks.push(cmd["payload"]["seq"].as_u64().unwrap()),
                "refresh" | "releaseAll" => (),
                _ => panic!(),
            }
        }
        assert_eq!(acks, [2, 3]);
        assert!(!*s.stop.borrow());
        assert!(timeout(Duration::from_millis(25), s.start.notified())
            .await
            .is_err());
        server.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn resize_fences_old_preview_and_failed_return_can_retry() {
    let login = Login::new().await;
    let (home, mut owner) = login.home();
    let (guest, mut target) = login.guest();
    let s = &login.session;
    login.full(2, 1).await;
    s.delivered(&guest, 1);
    s.receive(ipc::Packet::Event(ipc::Event {
        kind: "resize".into(),
        payload: json!({"width":201,"height":200}),
    }))
    .await
    .unwrap();
    assert!(!s.canvas_pending(&guest, 1));
    assert!(login
        .send(&guest, "guest", 1, "ack", json!({"seq":1}))
        .is_err());
    s.receive(ipc::Packet::Binary(batch(3, 2, 0, 201, true)))
        .await
        .unwrap();
    s.delivered(&guest, 2);
    login
        .send(&guest, "guest", 1, "ack", json!({"seq":2}))
        .unwrap();
    assert_eq!(json_event(&mut target, "ready")["payload"]["width"], 200);
    assert!(matches!(target.try_recv(), Ok(Output::Frame(_))));
    assert_eq!(json_event(&mut target, "ready")["payload"]["width"], 201);
    assert!(matches!(target.try_recv(), Ok(Output::Frame(_))));
    let token = json_event(&mut target, "ownership")["payload"]["controlToken"]
        .as_str()
        .unwrap()
        .to_string();
    while owner.try_recv().is_ok() {}
    login.send(&home, "home", 2, "reclaim", json!({})).unwrap();
    s.lock().preview.as_mut().unwrap().issued -= TICKET_TTL;
    s.expire_preview(&mut s.lock());
    assert_eq!(json_event(&mut target, "handoverFailed")["generation"], 2);
    let expired = json_event(&mut owner, "ready");
    assert!(!s.event_current(&home, &expired));
    assert_eq!(json_event(&mut owner, "handoverFailed")["generation"], 2);
    assert!(authorized(&s.sid, &token).is_ok());
    login.send(&home, "home", 2, "reclaim", json!({})).unwrap();
    assert_eq!(json_event(&mut owner, "ready")["payload"]["width"], 201);
    s.receive(ipc::Packet::Binary(batch(5, 3, 0, 201, true)))
        .await
        .unwrap();
    s.delivered(&home, 3);
    login
        .send(&home, "home", 2, "ack", json!({"seq":3}))
        .unwrap();
    assert!(authorized(&s.sid, &token).is_err());
    assert_eq!(s.lock().authority.generation, 3);
}

#[tokio::test]
async fn native_retirement_and_owner_loss_do_not_strand_the_preview() {
    let mut login = Login::new().await;
    let (home, mut owner) = login.home();
    let s = &login.session;
    let (frames, mut native) = mpsc::channel(1);
    s.lock().native = Some(native::Binding {
        window: native::WindowKey {
            owner: 1,
            serial: 1,
        },
        id: 401,
        frames,
    });
    s.lock().layout_pending = Some(native::WindowKey {
        owner: 1,
        serial: 1,
    });
    login.full(1, 1).await;
    assert_eq!(native.try_recv().unwrap().seq, 1);
    let (guest, mut target) = login.guest();
    assert!(native.is_closed());
    assert!(s.lock().layout_pending.is_none());
    assert_eq!(json_event(&mut owner, "nativeFallback")["generation"], 1);
    s.presented(401, 1, 1, true);
    s.detach(&home);
    login.full(2, 2).await;
    assert_eq!(json_event(&mut target, "ready")["payload"]["preview"], true);
    assert!(matches!(target.try_recv(), Ok(Output::Frame(_))));
    s.delivered(&guest, 2);
    login
        .send(&guest, "guest", 1, "ack", json!({"seq":2}))
        .unwrap();
    assert_eq!(json_event(&mut target, "ownership")["generation"], 2);
    assert!(s.lock().detached.is_none());
    assert!(s.lock().home.is_none());
    let mut acks = vec![];
    while let Ok(c) = login.commands.try_recv() {
        if c["type"] == "ack" {
            acks.push(c["payload"]["seq"].as_u64().unwrap());
        }
    }
    assert_eq!(acks, [2]);
}

#[test]
fn clipboard_contract_legacy_and_explicit_ipc() {
    let legacy = serde_json::from_value::<Sharing>(json!({"textClipboard":true})).unwrap();
    assert!(legacy.text_to_remote && legacy.text_from_remote);
    assert!(!legacy.for_view(true).text());
    let mut connect = json!({});
    legacy.configure(&mut connect);
    assert_eq!(connect, json!({"textClipboard":true,"fileClipboard":false}));
    for to in [false, true] {
        for from in [false, true] {
            let mut request =
                json!({"textClipboard":to||from,"textToRemote":to,"textFromRemote":from});
            let sharing = serde_json::from_value::<Sharing>(request.clone()).unwrap();
            let mut connect = json!({});
            sharing.configure(&mut connect);
            assert_eq!(connect["textClipboard"], to || from);
            if to || from {
                assert_eq!(connect["textToRemote"], to);
                assert_eq!(connect["textFromRemote"], from);
            }
            request["textClipboard"] = (!(to || from)).into();
            assert!(serde_json::from_value::<Sharing>(request).is_err());
        }
    }
    for malformed in [
        json!({"textToRemote":false}),
        json!({"textFromRemote":true,"textClipboard":true}),
        json!({"textToRemote":null,"textFromRemote":null}),
        json!({"textToRemote":"true","textFromRemote":false,"textClipboard":true}),
    ] {
        assert!(serde_json::from_value::<Sharing>(malformed).is_err());
    }
}

#[tokio::test]
async fn clipboard_grants_gate_both_ws_directions_and_revoke_immediately() {
    for (to, from) in [(true, false), (false, true), (true, true)] {
        let grant = Sharing {
            drive: true,
            explicit: true,
            text_to_remote: to,
            text_from_remote: from,
            file_to_remote: false,
            file_from_remote: false,
        };
        let mut login = Login::with_sharing(grant).await;
        let (home, mut rx) = login.home();
        let control = login.grant();
        let s = &login.session;
        login.full(1, 1).await;
        assert!(matches!(rx.try_recv(), Ok(Output::Frame(_))));
        s.delivered(&home, 1);
        login
            .send(&home, "home", 1, "ack", json!({"seq":1}))
            .unwrap();
        assert_eq!(login.commands.try_recv().unwrap()["type"], "ack");
        let clipboard = || {
            ipc::Packet::Event(ipc::Event {
                kind: "clipboard".into(),
                payload: json!({"text":"remote"}),
            })
        };
        let send = || login.send(&home, "home", 1, "clipboard", json!({"text":"local"}));
        assert_eq!(send().is_ok(), to);
        assert_eq!(login.commands.try_recv().is_ok(), to);
        s.receive(clipboard()).await.unwrap();
        let stale = if from {
            let msg = json_event(&mut rx, "clipboard");
            assert!(s.event_current(&home, &msg));
            Some(msg)
        } else {
            assert!(rx.try_recv().is_err());
            None
        };
        let expanded = control
            .sharing(Sharing {
                text_to_remote: true,
                text_from_remote: true,
                ..grant
            })
            .await
            .unwrap();
        assert_eq!(expanded["textToRemote"], to);
        assert_eq!(expanded["textFromRemote"], from);
        assert_eq!(expanded["requiresReconnect"], !(to && from));
        assert_eq!(expanded["disconnected"], false);
        s.exited.send_replace(true);
        let result = control
            .sharing(Sharing {
                text_to_remote: false,
                text_from_remote: to && from,
                ..grant
            })
            .await
            .unwrap();
        assert_eq!(result["disconnected"], true);
        assert_eq!(result["textClipboard"], false);
        assert!(*s.stop.borrow());
        assert!(login
            .send(&home, "home", 1, "clipboard", json!({"text":"local"}))
            .is_err());
        assert!(authorized(&s.sid, &login.token).is_err());
        assert!(control.with_drive(|d| Ok(d.tasks())).is_err());
        if let Some(msg) = stale {
            assert!(!s.event_current(&home, &msg));
        }
        s.receive(clipboard()).await.unwrap();
        json_event(&mut rx, "closed");
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn legacy_clipboard_does_not_pass_to_guest() {
    let login = Login::with_sharing(
        serde_json::from_value(json!({"drive":true,"textClipboard":true})).unwrap(),
    )
    .await;
    let (_home, _owner) = login.home();
    let (guest, mut target) = login.guest();
    login.full(2, 1).await;
    login.session.delivered(&guest, 1);
    login
        .send(&guest, "guest", 1, "ack", json!({"seq":1}))
        .unwrap();
    json_event(&mut target, "ready");
    assert!(matches!(target.try_recv(), Ok(Output::Frame(_))));
    let grant = json_event(&mut target, "ownership");
    for k in ["textClipboard", "textToRemote", "textFromRemote"] {
        assert_eq!(grant["payload"][k], false);
    }
    login
        .session
        .receive(ipc::Packet::Event(ipc::Event {
            kind: "clipboard".into(),
            payload: json!({"text":"hidden"}),
        }))
        .await
        .unwrap();
    assert!(target.try_recv().is_err());
    assert!(login
        .send(&guest, "guest", 2, "clipboard", json!({"text":"local"}))
        .is_err());
}

#[cfg(all(windows, feature = "desktop"))]
mod shared;

mod certificates;
mod negotiation;

#[cfg(windows)]
mod runtime;

const GUEST_ID: &str = "d2fdfc01-788a-4633-88e5-91c460acf567";
const MAIN_WINDOW: native::WindowKey = native::WindowKey {
    owner: 11,
    serial: 1,
};
const GUEST_WINDOW: native::WindowKey = native::WindowKey {
    owner: 12,
    serial: 2,
};

#[tokio::test]
async fn preview_and_return_never_restore_a_paste_grant() {
    let mut login = Login::new().await;
    let (home, mut owner) = login.home();
    let s = &login.session;
    for (kind, payload) in [
        (
            "ready",
            json!({"width":200,"height":200,"textPasteV1":ipc::PASTE_V1}),
        ),
        ("capabilities", json!({"textClipboard":true})),
    ] {
        let mut wire = vec![];
        ipc::write(&mut wire, json!({"type":kind,"payload":payload}))
            .await
            .unwrap();
        s.receive(ipc::read(&mut wire.as_slice()).await.unwrap())
            .await
            .unwrap();
    }
    login.full(1, 1).await;
    s.delivered(&home, 1);
    login
        .send(&home, "home", 1, "ack", json!({"seq":1}))
        .unwrap();
    while owner.try_recv().is_ok() {}
    login
        .send(
            &home,
            "home",
            1,
            "textPaste",
            json!({"id":1,"text":"a","confirm":true}),
        )
        .unwrap();
    assert_eq!(login.commands.try_recv().unwrap()["type"], "ack");
    let queued = login.commands.try_recv().unwrap();
    assert!(s.paste_write_allowed(&queued));
    let (guest, mut target) = login.guest();
    assert_eq!(login.commands.try_recv().unwrap()["type"], "textReset");
    assert!(!s.paste_write_allowed(&queued));
    for kind in ["textPasteCommit", "textPasteCancel"] {
        assert!(login
            .send(&guest, "guest", 1, kind, json!({"id":1}))
            .is_err());
    }
    login.full(2, 2).await;
    while target.try_recv().is_ok() {}
    s.delivered(&guest, 2);
    login
        .send(&guest, "guest", 1, "ack", json!({"seq":2}))
        .unwrap();
    assert!(login
        .send(&home, "home", 2, "textPasteCommit", json!({"id":1}))
        .is_err());
    login.send(&home, "home", 2, "reclaim", json!({})).unwrap();
    login.full(3, 3).await;
    while owner.try_recv().is_ok() {}
    s.delivered(&home, 3);
    login
        .send(&home, "home", 2, "ack", json!({"seq":3}))
        .unwrap();
    assert!(!s.paste_write_allowed(&queued));
    login
        .send(&home, "home", 3, "textPasteCommit", json!({"id":1}))
        .unwrap();
    while let Ok(c) = login.commands.try_recv() {
        assert_ne!(c["type"], "textPasteCommit");
    }
}

#[tokio::test]
async fn failed_avc_only_arms_a_fresh_manual_connection_once() {
    let mut login = Login::new().await;
    let (_home, mut owner) = login.home();
    let s = &login.session;
    let key = pacing::RetryKey::new(&s.sid);
    s.lock().pacing.retry = Some(key);
    for (code, expected) in [
        ("RDP_FRAME_FAILED", false),
        ("RDP_AVC_RECOVERY_FAILED", true),
        ("RDP_AVC_RECOVERY_FAILED", false),
    ] {
        s.receive(ipc::Packet::Event(ipc::Event {
            kind: "error".into(),
            payload: json!({"code":code}),
        }))
        .await
        .unwrap();
        assert_eq!(json_event(&mut owner, "error")["payload"]["code"], code);
        assert_eq!(key.take(), expected);
        assert!(login.commands.try_recv().is_err());
    }
}

#[tokio::test]
async fn same_size_recovery_fences_old_native_completion() {
    let mut login = Login::new().await;
    let (home, mut owner) = login.home();
    let s = &login.session;
    let (frames, mut rx) = mpsc::channel(1);
    s.lock().native = Some(native::Binding {
        window: MAIN_WINDOW,
        id: 71,
        frames,
    });
    login.full(1, 1).await;
    assert_eq!(rx.try_recv().unwrap().seq, 1);
    s.receive(ipc::Packet::Event(ipc::Event {
        kind: "resize".into(),
        payload: json!({"width":200,"height":200}),
    }))
    .await
    .unwrap();
    assert!(rx.is_closed());
    assert_eq!(json_event(&mut owner, "resize")["generation"], 1);
    s.presented(71, 1, 1, true);
    assert!(login.commands.try_recv().is_err() && owner.try_recv().is_err());
    login.full(2, 2).await;
    assert!(matches!(owner.try_recv(),Ok(Output::Frame(f)) if f.full && f.base==0 && f.seq==2));
    assert!(s.canvas_pending(&home, 2));
}

#[tokio::test]
async fn overlay_fallback_allows_rebind_and_only_refreshes_an_existing_surface() {
    let mut login = Login::new().await;
    let (_home, mut owner) = login.home();
    let s = &login.session;
    {
        let mut state = s.lock();
        assert!(state.reserve(MAIN_WINDOW, "main", "home", 1, 1));
        s.fallback(&mut state, "overlay");
        assert!(state.layout_pending.is_none());
        assert!(login.commands.try_recv().is_err());
        assert!(state.reserve(MAIN_WINDOW, "main", "home", 1, 2));
        let (frames, rx) = mpsc::channel(1);
        state.native = Some(native::Binding {
            window: MAIN_WINDOW,
            id: 71,
            frames,
        });
        s.fallback(&mut state, "overlay");
        assert!(rx.is_closed());
        assert!(state.reserve(MAIN_WINDOW, "main", "home", 1, 3));
    }
    for _ in 0..2 {
        assert_eq!(
            json_event(&mut owner, "nativeFallback")["payload"]["reason"],
            "overlay"
        );
    }
    assert_eq!(login.commands.try_recv().unwrap()["type"], "releaseAll");
    assert_eq!(login.commands.try_recv().unwrap()["type"], "refresh");
    assert!(login.commands.try_recv().is_err());
    s.finish();
}

#[tokio::test]
async fn geometry_keeps_binding_and_detach_requests_one_canvas_frame() {
    let mut login = Login::new().await;
    let (home, mut owner) = login.home();
    let s = &login.session;
    let (frames, rx) = mpsc::channel(1);
    {
        let mut state = s.lock();
        state.native = Some(native::Binding {
            window: MAIN_WINDOW,
            id: 71,
            frames,
        });
        for revision in 1..=3 {
            assert!(state.reserve(MAIN_WINDOW, "main", "home", 1, revision));
            state.layout_pending = None;
            assert!(state.bound(71));
        }
        assert!(login.commands.try_recv().is_err());
        assert_eq!(s.detach_surface(&mut state).unwrap(), Some(71));
        assert_eq!(s.detach_surface(&mut state).unwrap(), None);
    }
    assert!(rx.is_closed());
    assert_eq!(login.commands.try_recv().unwrap()["type"], "releaseAll");
    assert_eq!(login.commands.try_recv().unwrap()["type"], "refresh");
    assert!(login.commands.try_recv().is_err());
    login.full(2, 1).await;
    assert!(matches!(owner.try_recv(),Ok(Output::Frame(f)) if f.full));
    assert!(s.canvas_pending(&home, 1));
    let (frames, rx) = mpsc::channel(1);
    s.lock().native = Some(native::Binding {
        window: MAIN_WINDOW,
        id: 72,
        frames,
    });
    drop(SupervisorGuard(s.clone()));
    assert!(rx.is_closed());
    assert!(!SESSIONS.lock().unwrap().contains_key(&s.sid));
    assert!(!s.canvas_pending(&home, 1));
    assert!(s.lock().native.is_none());
}

#[tokio::test]
async fn native_guest_only_after_preview_ack_and_until_return() {
    let login = Login::new().await;
    let (home, _owner) = login.home();
    let s = &login.session;
    let label = format!("ashell-rdp-{GUEST_ID}");
    assert!(authorized(&s.sid, GUEST_ID).is_err());
    assert!(authorized(GUEST_ID, &login.token).is_err());
    assert!(!s.lock().reserve(GUEST_WINDOW, &label, "home", 1, 1));
    assert!(s.lock().reserve(MAIN_WINDOW, "main", "home", 1, 1));
    let old = s.lock().capture_detach("main", "home", 1).unwrap();
    let ticket = login.grant().ticket(GUEST_ID.into(), 1, true).unwrap();
    assert!(s.lock().layout_pending.is_none());
    assert!(!s.lock().reserve(MAIN_WINDOW, "main", "home", 1, 2));
    let (_, guest, mut target) =
        attach(ticket["ticket"].as_str().unwrap(), GUEST_ID.into()).unwrap();
    assert_eq!(json_event(&mut target, "ready")["payload"]["preview"], true);
    login.full(2, 1).await;
    assert!(matches!(target.try_recv(),Ok(Output::Frame(f)) if f.full));
    s.delivered(&guest, 1);
    assert!(!s.lock().reserve(GUEST_WINDOW, &label, GUEST_ID, 1, 1));
    assert!(s.lock().capture_detach(&label, GUEST_ID, 1).is_none());
    assert!(!s.lock().reserve(MAIN_WINDOW, "main", "home", 1, 2));
    login
        .send(&guest, GUEST_ID, 1, "ack", json!({"seq":1}))
        .unwrap();
    let ownership = json_event(&mut target, "ownership");
    let token = ownership["payload"]["controlToken"].as_str().unwrap();
    assert!(authorized(&s.sid, &login.token).is_err());
    let active = authorized(&s.sid, token).unwrap();
    assert_eq!(active.generation, 2);
    let other = format!("ashell-rdp-{}", uuid::Uuid::new_v4());
    {
        let mut state = s.lock();
        for (name, view, generation) in [
            ("main", GUEST_ID, 2),
            ("main", "home", 2),
            (&other, GUEST_ID, 2),
            (&label, "home", 2),
            (&label, GUEST_ID, 1),
            (&label, GUEST_ID, 3),
        ] {
            assert!(!state.reserve(GUEST_WINDOW, name, view, generation, 1));
            assert!(state.capture_detach(name, view, generation).is_none());
        }
        assert!(state.reserve(GUEST_WINDOW, &label, GUEST_ID, active.generation, 1));
        assert!(!state.can_detach(MAIN_WINDOW, "main", "home", &old));
    }
    let request = s.lock().capture_detach(&label, GUEST_ID, 2).unwrap();
    assert!(s
        .lock()
        .can_detach(GUEST_WINDOW, &label, GUEST_ID, &request));
    assert!(!s.lock().can_detach(MAIN_WINDOW, &label, GUEST_ID, &request));
    login.send(&home, "home", 2, "reclaim", json!({})).unwrap();
    assert!(!s.lock().reserve(GUEST_WINDOW, &label, GUEST_ID, 2, 2));
    assert!(!s.lock().reserve(MAIN_WINDOW, "main", "home", 2, 1));
    login.full(3, 2).await;
    s.delivered(&home, 2);
    login
        .send(&home, "home", 2, "ack", json!({"seq":2}))
        .unwrap();
    assert!(authorized(&s.sid, token).is_err());
    assert!(s.lock().reserve(MAIN_WINDOW, "main", "home", 3, 1));
    assert!(!s
        .lock()
        .can_detach(GUEST_WINDOW, &label, GUEST_ID, &request));
    assert!(!s.lock().can_detach(MAIN_WINDOW, "main", "home", &old));
    s.window_lost(GUEST_WINDOW, true);
    assert_eq!(s.lock().layout_pending, Some(MAIN_WINDOW));
}

#[tokio::test]
async fn native_guest_survives_home_loss_and_fences_delayed_detach_and_resume() {
    let login = Login::new().await;
    let (home, _owner) = login.home();
    let s = &login.session;
    let label = format!("ashell-rdp-{GUEST_ID}");
    let ticket = login.grant().ticket(GUEST_ID.into(), 1, true).unwrap();
    let (_, guest, mut target) =
        attach(ticket["ticket"].as_str().unwrap(), GUEST_ID.into()).unwrap();
    json_event(&mut target, "ready");
    login.full(2, 1).await;
    s.delivered(&guest, 1);
    login
        .send(&guest, GUEST_ID, 1, "ack", json!({"seq":1}))
        .unwrap();
    assert!(matches!(target.try_recv(), Ok(Output::Frame(_))));
    let event = json_event(&mut target, "ownership");
    let control = authorized(&s.sid, event["payload"]["controlToken"].as_str().unwrap()).unwrap();
    assert!(s.lock().reserve(GUEST_WINDOW, &label, GUEST_ID, 2, 1));
    let pending = s.lock().capture_detach(&label, GUEST_ID, 2).unwrap();
    let (frames, rx) = mpsc::channel(1);
    {
        let mut state = s.lock();
        state.layout_pending = None;
        state.native = Some(native::Binding {
            window: GUEST_WINDOW,
            id: 71,
            frames,
        });
        assert!(state.can_detach(GUEST_WINDOW, &label, GUEST_ID, &pending));
        let stale = state.capture_detach(&label, GUEST_ID, 2).unwrap();
        assert!(state.reserve(GUEST_WINDOW, &label, GUEST_ID, 2, 2));
        assert!(!state.can_detach(GUEST_WINDOW, &label, GUEST_ID, &stale));
    }
    s.detach(&home);
    let reused = native::WindowKey {
        serial: 1,
        ..GUEST_WINDOW
    };
    for window in [MAIN_WINDOW, reused] {
        s.window_lost(window, false);
        s.window_lost(window, true);
        assert_eq!(s.lock().layout_pending, Some(GUEST_WINDOW));
        assert!(s.lock().bound(71));
    }
    assert!(!rx.is_closed());
    assert!(target.try_recv().is_err());
    s.window_lost(GUEST_WINDOW, false);
    assert!(rx.is_closed());
    assert_eq!(
        json_event(&mut target, "nativeFallback")["payload"]["reason"],
        "window_hidden"
    );
    assert!(s.lock().layout_pending.is_none());
    assert!(!s.lock().bound(71));
    s.window_lost(GUEST_WINDOW, true);
    assert!(target.try_recv().is_err());
    s.detach(&guest);
    let grant = control.ticket(GUEST_ID.into(), 2, false).unwrap();
    let (_, resumed, _rx) = attach(grant["ticket"].as_str().unwrap(), GUEST_ID.into()).unwrap();
    assert!(s.lock().reserve(GUEST_WINDOW, &label, GUEST_ID, 2, 1));
    assert!(!s
        .lock()
        .can_detach(GUEST_WINDOW, &label, GUEST_ID, &pending));
    s.window_lost(GUEST_WINDOW, true);
    assert!(s.lock().layout_pending.is_none());
    s.detach(&resumed);
    let alternate = uuid::Uuid::new_v4().to_string();
    let grant = control.ticket(alternate.clone(), 2, false).unwrap();
    let (_, _, _canvas) = attach(grant["ticket"].as_str().unwrap(), alternate.clone()).unwrap();
    assert!(!s
        .lock()
        .owns_window(&format!("ashell-rdp-{alternate}"), &alternate, 2));
}
