use super::*;
use crate::service::rdp::{flow::Header, DbPool, Output, View};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use tokio::sync::{mpsc, watch};
use worker::{Item, Platform};

#[cfg(windows)]
pub(super) fn pane_session() -> Arc<Session> {
    Harness::new().session
}

struct Harness {
    session: Arc<Session>,
    window: Window,
    commands: crate::service::rdp::commands::Receiver,
    ws: mpsc::Receiver<Output>,
}

#[tokio::test]
async fn barrier_and_data_share_one_wakeup_without_starvation() {
    let mut h = Harness::new();
    let (id, review, task) = h.start(Direction::ToRemote, Fake::default());
    loop {
        if h.session.lock().clips.outgoing.is_some() {
            break;
        }
        assert!(!task.is_finished());
        tokio::task::yield_now().await;
    }
    {
        let mut s = h.session.lock();
        s.clips.barrier =
            Some(json!({"type":"fileClipboardCancel","payload":{"epoch":1,"offerId":secret()}}));
        s.clips.wake.notify_one();
    }
    h.next("fileClipboardCancel").await;
    assert_eq!(h.next("fileClipboardPrepare").await["offerId"], id);
    worker::end(&h.session, &id, "canceled");
    assert!(review.await.is_err());
    assert!(task.await.unwrap().is_err());
}

fn proof() -> Value {
    json!({"epoch":1,"revision":7,"fileClipboardToRemote":"unknown",
        "fileClipboardFromRemote":"allowed","offerTransportReady":true})
}

#[tokio::test]
async fn refresh_replays_current_evidence_and_only_rotation_fences_same_socket_notices() {
    let mut h = Harness::new();
    let s = &h.session;
    {
        let mut state = s.lock();
        s.emit(&state, "capabilities", s.owner_caps(&state));
        s.refresh(&mut state).unwrap();
        assert!(state.clips.evidence.attempt);
        assert_eq!(state.clips.epoch, 1);
    }
    let Output::Json(event) = h.ws.recv().await.unwrap() else {
        panic!()
    };
    assert!(s.event_current("socket", &event));
    let input = |kind: &str| {
        serde_json::from_value(json!({"version":1,"sid":s.sid,"generation":1,
        "viewId":"owner","requestId":2,"type":kind,"payload":{}}))
        .unwrap()
    };
    while h.commands.try_recv().is_ok() {}
    s.input("socket", input("releaseAll")).unwrap();
    assert_eq!(s.lock().clips.epoch, 1);
    s.input("socket", input("refresh")).unwrap();
    assert_eq!(s.lock().clips.epoch, 1);
    assert!(s.event_current("socket", &event));
    let Output::Json(replay) = h.ws.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(replay["payload"], event["payload"]);
    assert!(s.event_current("socket", &replay));
    assert!(s.lock().clips.barrier.is_none());
    s.reset_files(&mut s.lock());
    assert_eq!(s.lock().clips.epoch, 2);
    s.lock().clips.owner = Some(h.window.clone());
    let mut fresh = proof();
    fresh["epoch"] = 2.into();
    s.receive_files("fileClipboardState", fresh);
    assert!(s.lock().clips.evidence.attempt);
    assert!(!s.event_current("socket", &event));
    s.lock().clips.retired_socket = Some("socket".into());
    assert!(!s.files_current(&s.lock()));
}

#[tokio::test]
async fn preview_and_handover_need_fresh_evidence_and_the_real_guest() {
    let h = Harness::new();
    let session = &h.session;
    let control = Control {
        session: session.clone(),
        generation: 1,
    };
    let id = uuid::Uuid::new_v4().to_string();
    control.ticket(id.clone(), 1, true).unwrap();
    let (tx, mut events) = mpsc::channel(16);
    let view = View {
        key: "guest".into(),
        id: id.clone(),
        tx,
        cursor: Default::default(),
    };
    let guest = Window::mock(&format!("ashell-rdp-{id}"), 2);
    {
        let mut state = session.lock();
        state.ticket = None;
        state
            .update_caps(&json!({"dynamicResolution":false}))
            .unwrap();
        session
            .begin_preview(&mut state, view, Instant::now())
            .unwrap();
        assert!(access(session, &state, &guest, &id, 1, false).is_err());
        assert!(access(session, &state, &h.window, "owner", 1, false).is_err());
        let p = state.preview.as_mut().unwrap();
        p.seq = Some(2);
        p.delivered = true;
        session.preview_ack(&mut state, 2).unwrap();
        assert!(!state.clips.evidence.attempt);
        state.clips.owner = Some(guest.clone());
        assert!(access(session, &state, &guest, &id, 2, false).is_ok());
        assert!(access(session, &state, &h.window, "owner", 1, false).is_err());
    }
    let mut ownership = false;
    while let Ok(Output::Json(event)) = events.try_recv() {
        if event["type"] == "ownership" {
            assert_eq!(event["payload"]["fileClipboardToRemote"], true);
            assert_eq!(event["payload"]["fileClipboardFromRemote"], true);
            assert_eq!(event["generation"], 2);
            ownership = true;
        } else {
            assert!(event["payload"]
                .get("fileClipboardCanAttemptToRemote")
                .is_none());
        }
    }
    assert!(ownership);
    session.receive_files("fileClipboardState", proof());
    assert!(!session.lock().clips.evidence.attempt);
    let mut fresh = proof();
    fresh["epoch"] = session.lock().clips.epoch.into();
    session.receive_files("fileClipboardState", fresh);
    assert!(session.lock().clips.evidence.attempt);
}

#[tokio::test]
async fn expired_commit_cannot_leave_the_private_writer() {
    let mut h = Harness::new();
    let (id, review, job) = h.start(Direction::ToRemote, Fake::default());
    let q = h.next("fileClipboardPrepare").await;
    h.session.receive_files("fileClipboardPrepared", q);
    review.await.unwrap();
    let receipt = h.commit(&id, Direction::ToRemote);
    {
        let mut state = h.session.lock();
        state.clips.active.as_mut().unwrap().until = Instant::now();
        state.clips.invalidate("expired", true);
    }
    assert_eq!(h.next("fileClipboardCancel").await["offerId"], id);
    assert!(receipt.await.is_err());
    assert!(job.await.unwrap().is_err());
}

impl Harness {
    fn new() -> Self {
        let (sender, commands) = crate::service::rdp::commands::channel(4);
        let (tx, ws) = mpsc::channel(16);
        let window = Window::mock("main", 1);
        let session = Arc::new(Session {
            sid: secret(),
            host: "example.test".into(),
            port: 3389,
            db: DbPool::connect_lazy("sqlite::memory:").unwrap(),
            sharing: Sharing {
                file_to_remote: true,
                file_from_remote: true,
                ..Default::default()
            },
            drive: None,
            state: Mutex::new(State {
                started: true,
                size: Some((640, 480)),
                view: Some(View {
                    key: "socket".into(),
                    id: "owner".into(),
                    tx,
                    cursor: Default::default(),
                }),
                ..Default::default()
            }),
            commands: sender,
            start: Notify::new(),
            handover_change: Notify::new(),
            stop: watch::channel(false).0,
            exited: watch::channel(false).0,
            _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
        });
        {
            let mut s = session.lock();
            assert!(s.flow.offer_header(Header {
                epoch: 1,
                seq: 1,
                base: 0,
                full: true
            }));
            s.flow.delivered(1);
            assert!(s.flow.ack(1));
            let mut ready = json!({});
            session.sharing.configure(&mut ready);
            for key in [
                "fileClipboardVersion",
                "fileClipboardToRemote",
                "fileClipboardFromRemote",
            ] {
                let mut old = ready.clone();
                old.as_object_mut().unwrap().remove(key);
                assert!(session.files_ready(&mut s, &old).is_err());
            }
            session.files_ready(&mut s, &ready).unwrap();
            s.clips.owner = Some(window.clone());
        }
        session.receive_files("fileClipboardState", proof());
        Self {
            session,
            window,
            commands,
            ws,
        }
    }

    async fn next(&mut self, kind: &str) -> Value {
        let mut writer = Writer::new(&self.session, &mut self.commands);
        let cmd = tokio::time::timeout(Duration::from_secs(2), writer.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cmd["type"], kind);
        cmd["payload"].clone()
    }

    fn start(
        &self,
        direction: Direction,
        mut native: impl Platform + Send + 'static,
    ) -> (
        String,
        oneshot::Receiver<Value>,
        tokio::task::JoinHandle<worker::Result<()>>,
    ) {
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        let id = secret();
        self.session.lock().clips.active = Some(Active {
            id: id.clone(),
            direction,
            socket: "socket".into(),
            generation: 1,
            tx,
            phase: Phase::Selecting,
            sent: false,
            reading: None,
            until: Instant::now() + TIME,
        });
        let job = worker::Job {
            session: Arc::downgrade(&self.session),
            id: id.clone(),
            window: self.window.clone(),
            rx,
            epoch: 1,
            revision: 7,
            direction,
        };
        let (reply, result) = oneshot::channel();
        let task = tokio::task::spawn_blocking(move || job.run(&mut native, reply));
        (id, result, task)
    }

    fn commit(&self, id: &str, direction: Direction) -> oneshot::Receiver<Value> {
        let args = Args {
            sid: self.session.sid.clone(),
            control_token: secret(),
            view_id: "owner".into(),
            generation: 1,
            offer_id: Some(id.to_owned()),
            sequence: None,
            direction: Some(direction),
        };
        let (tx, rx) = oneshot::channel();
        let mut s = self.session.lock();
        confirm(
            &self.session,
            &mut s,
            &self.window,
            &args,
            id,
            tx,
            Instant::now() + TIME,
        )
        .unwrap();
        let (tx, _) = oneshot::channel();
        assert!(confirm(
            &self.session,
            &mut s,
            &self.window,
            &args,
            id,
            tx,
            Instant::now() + TIME
        )
        .is_err());
        rx
    }

    fn event(&self, kind: &str, id: &str, mut p: Value) {
        p["epoch"] = 1.into();
        p["offerId"] = id.into();
        self.session.receive_files(kind, p);
    }
}

#[derive(Default, Clone)]
struct Fake {
    deferred: bool,
    demand: Option<Arc<AtomicBool>>,
    published: Arc<AtomicBool>,
    changed: Arc<AtomicBool>,
    data: Arc<Mutex<Vec<u8>>>,
}
impl Platform for Fake {
    fn deferred_version(&self) -> bool {
        self.deferred
    }
    fn check(&self) -> worker::Result<()> {
        if self.changed.load(Ordering::Acquire) {
            Err("changed")
        } else {
            Ok(())
        }
    }
    fn verify(&self) -> worker::Result<()> {
        self.check()
    }
    fn select(&mut self, _: &dyn Fn() -> worker::Result<()>) -> worker::Result<Option<Vec<Item>>> {
        Ok(Some(vec![Item {
            name: "文.bin".into(),
            size: 3,
            kind: worker::ItemKind::File,
        }]))
    }
    fn read(&self, index: usize, offset: u64, len: usize) -> worker::Result<Vec<u8>> {
        assert_eq!((index, offset, len), (0, 1, 2));
        Ok(vec![2, 3])
    }
    fn advertise(&mut self, guard: &dyn Fn() -> worker::Result<()>) -> worker::Result<bool> {
        guard()?;
        Ok(self.demand.is_some())
    }
    fn render(
        &mut self,
        guard: &dyn Fn() -> worker::Result<()>,
        fetch: &mut dyn FnMut(&mut dyn Platform) -> worker::Result<()>,
    ) -> worker::Result<()> {
        while !self.demand.as_ref().unwrap().load(Ordering::Acquire) {
            guard()?;
            std::thread::sleep(Duration::from_millis(2));
        }
        guard()?;
        fetch(self)?;
        self.publish(guard)
    }
    fn stage(&mut self, items: &[Item]) -> worker::Result<()> {
        assert_eq!(items.len(), 2);
        Ok(())
    }
    fn write(&mut self, index: usize, offset: u64, bytes: &[u8]) -> worker::Result<()> {
        assert_eq!(offset, 0);
        if index == 0 {
            assert!(bytes.is_empty());
        }
        self.data.lock().unwrap().extend_from_slice(bytes);
        Ok(())
    }
    fn publish(&mut self, guard: &dyn Fn() -> worker::Result<()>) -> worker::Result<()> {
        guard()?;
        assert_eq!(*self.data.lock().unwrap(), [1, 2, 3]);
        self.published.store(true, Ordering::Release);
        Ok(())
    }
}

#[tokio::test]
async fn delayed_version_check_never_blocks_control_or_leaks_a_canceled_packet() {
    let mut h = Harness::new();
    let native = Fake {
        deferred: true,
        ..Default::default()
    };
    let (id, review, task) = h.start(Direction::ToRemote, native);
    loop {
        if h.session.lock().clips.outgoing.is_some() {
            break;
        }
        assert!(!task.is_finished());
        tokio::task::yield_now().await;
    }
    {
        let mut state = h.session.lock();
        let link = &mut state.clips;
        link.dispatch = worker::Dispatch::Checked(Instant::now() - Duration::from_secs(1));
        assert!(link.next().is_none());
        assert!(matches!(link.dispatch, worker::Dispatch::Checking));
        assert!(link.next().is_none());
        assert!(!link.active.as_ref().unwrap().sent);
    }
    h.session.command("releaseAll", json!({})).unwrap();
    h.next("releaseAll").await;
    assert_eq!(h.next("fileClipboardPrepare").await["offerId"], id);
    worker::end(&h.session, &id, "canceled");
    assert!(review.await.is_err());
    assert!(task.await.unwrap().is_err());
    assert_eq!(h.next("fileClipboardCancel").await["offerId"], id);
    assert!(h.session.lock().clips.outgoing.is_none());
}

#[tokio::test]
async fn replacing_selection_while_waiting_for_dispatch_discards_commit() {
    let mut h = Harness::new();
    let native = Fake {
        deferred: true,
        ..Default::default()
    };
    let (id, review, task) = h.start(Direction::ToRemote, native.clone());
    let q = h.next("fileClipboardPrepare").await;
    h.session.receive_files("fileClipboardPrepared", q);
    review.await.unwrap();
    let receipt = h.commit(&id, Direction::ToRemote);
    loop {
        {
            let mut state = h.session.lock();
            if state.clips.outgoing.is_some() {
                state.clips.dispatch =
                    worker::Dispatch::Checked(Instant::now() - Duration::from_secs(1));
                native.changed.store(true, Ordering::Release);
                assert!(state.clips.next().is_none());
                break;
            }
        }
        assert!(!task.is_finished());
        tokio::task::yield_now().await;
    }
    assert!(receipt.await.is_err());
    assert_eq!(task.await.unwrap(), Err("changed"));
    worker::end(&h.session, &id, "changed");
    assert_eq!(h.next("fileClipboardCancel").await["offerId"], id);
    assert!(matches!(
        h.session.lock().clips.dispatch,
        worker::Dispatch::Direct
    ));
}

#[tokio::test]
async fn attempt_promotion_and_ack_then_one_range_no_drive_or_text() {
    let mut h = Harness::new();
    let (id, review, job) = h.start(Direction::ToRemote, Fake::default());
    h.session.command("releaseAll", json!({})).unwrap();
    h.next("releaseAll").await;
    let q = h.next("fileClipboardPrepare").await;
    assert_eq!(
        q,
        json!({"offerId":id,"epoch":1,"revision":7,"direction":"toRemote","items":[{"name":"文.bin","size":3}]})
    );
    h.session.receive_files("fileClipboardPrepared", q);
    assert_eq!(
        review.await.unwrap(),
        json!({"offerId":id,"count":1,"bytesTotal":3,"names":["文.bin"]})
    );
    let mut receipt = h.commit(&id, Direction::ToRemote);
    let q = h.next("fileClipboardCommit").await;
    assert_eq!(
        q,
        json!({"offerId":id,"epoch":1,"revision":7,"direction":"toRemote"})
    );
    let mut allowed = proof();
    allowed["fileClipboardToRemote"] = "allowed".into();
    h.session.receive_files("fileClipboardState", allowed);
    h.event(
        "fileClipboardOffered",
        &secret(),
        json!({"direction":"toRemote"}),
    );
    assert!(receipt.try_recv().is_err());
    h.event("fileClipboardOffered", &id, json!({"direction":"toRemote"}));
    assert_eq!(
        receipt.await.unwrap(),
        json!({"offerId":id,"direction":"toRemote","status":"offered"})
    );
    // An ordinary refresh while Explorer still holds this offer must keep
    // both the revision and the worker serving delayed range requests.
    h.session
        .input(
            "socket",
            serde_json::from_value(json!({
                "version":1,"sid":h.session.sid,"generation":1,"viewId":"owner",
                "requestId":3,"type":"refresh","payload":{}
            }))
            .unwrap(),
        )
        .unwrap();
    h.next("releaseAll").await;
    h.next("refresh").await;
    assert_eq!(h.session.lock().clips.epoch, 1);
    let read = json!({"index":0,"offset":1,"length":2,"requestId":1});
    h.event("fileClipboardRead", &id, read.clone());
    assert_eq!(
        h.next("fileClipboardData").await,
        json!({"offerId":id,"epoch":1,"index":0,
        "offset":1,"length":2,"requestId":1,"data":"AgM="})
    );
    h.event("fileClipboardRead", &id, read);
    assert_eq!(job.await.unwrap(), Err("failed"));
    worker::end(&h.session, &id, "failed");
    assert_eq!(
        h.next("fileClipboardCancel").await,
        json!({"offerId":id,"epoch":1})
    );
    assert!(!*h.session.stop.borrow());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn unix_handles_are_private_until_the_exact_offer_ack() {
    use super::super::unix::{Board, Clipboard};
    use std::{fs, path::PathBuf};
    struct Local(PathBuf);
    impl Board for Local {
        fn check(&self) -> worker::Result<()> {
            Ok(())
        }
        fn selection(&self) -> worker::Result<Option<Vec<PathBuf>>> {
            Ok(Some(vec![self.0.join("zero"), self.0.join("sample")]))
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("zero"), []).unwrap();
    fs::write(root.join("sample"), [1, 2, 3]).unwrap();
    let mut h = Harness::new();
    let (id, review, job) = h.start(Direction::ToRemote, Clipboard::new(Local(root)));
    let q = h.next("fileClipboardPrepare").await;
    assert_eq!(
        q,
        json!({"offerId":id,"epoch":1,"revision":7,"direction":"toRemote",
        "items":[{"name":"zero","size":0},{"name":"sample","size":3}]})
    );
    h.session.receive_files("fileClipboardPrepared", q);
    assert_eq!(
        review.await.unwrap(),
        json!({"offerId":id,"count":2,"bytesTotal":3,"names":["zero","sample"]})
    );
    assert!(h.session.lock().clips.outgoing.is_none());
    let mut receipt = h.commit(&id, Direction::ToRemote);
    h.next("fileClipboardCommit").await;
    h.event(
        "fileClipboardOffered",
        &secret(),
        json!({"direction":"toRemote"}),
    );
    assert!(receipt.try_recv().is_err());
    h.event("fileClipboardOffered", &id, json!({"direction":"toRemote"}));
    assert_eq!(
        receipt.await.unwrap(),
        json!({"offerId":id,"direction":"toRemote","status":"offered"})
    );
    h.event(
        "fileClipboardRead",
        &id,
        json!({"index":1,"requestId":1,"offset":1,"length":2}),
    );
    assert_eq!(h.next("fileClipboardData").await["data"], "AgM=");
    worker::end(&h.session, &id, "canceled");
    assert_eq!(h.next("fileClipboardCancel").await["offerId"], id);
    assert!(job.await.unwrap().is_err());
}

#[test]
fn boundary_requires_explicit_direction_and_exact_sequence() {
    assert!(matches_sequence(None, 0));
    assert!(matches_sequence(Some(7), 7));
    assert!(!matches_sequence(Some(7), 8));
    assert!(!matches_sequence(Some(7), 0));
    let mut p = json!({"sid":secret(),"viewId":"owner","generation":1,
        "controlToken":secret(),"action":"read","sequence":7});
    let parse = |p: &Value| serde_json::from_value::<Boundary>(p.clone());
    let mut grant = Sharing {
        text_to_remote: true,
        ..Default::default()
    };
    assert!(!parse(&p).unwrap().permitted(grant, true));
    grant.explicit = true;
    assert!(parse(&p).unwrap().permitted(grant, true));
    assert!(!parse(&p).unwrap().permitted(grant, false));
    p["action"] = "write".into();
    p["text"] = "hello".into();
    assert!(!parse(&p).unwrap().permitted(grant, true));
    grant.text_from_remote = true;
    assert!(parse(&p).unwrap().permitted(grant, true));
    p["action"] = "manualWrite".into();
    grant.text_to_remote = false;
    assert!(parse(&p).unwrap().permitted(grant, true));
    assert!(!parse(&p).unwrap().permitted(grant, false));
    grant.text_from_remote = false;
    assert!(!parse(&p).unwrap().permitted(grant, true));
    grant.text_from_remote = true;
    p["action"] = "write".into();
    p["text"] = "bad\0text".into();
    assert!(!parse(&p).unwrap().permitted(grant, true));
    p.as_object_mut().unwrap().remove("text");
    p["action"] = "snapshot".into();
    assert!(!parse(&p).unwrap().permitted(grant, true));
    p.as_object_mut().unwrap().remove("sequence");
    assert!(parse(&p).unwrap().permitted(grant, true));
    for action in ["activate", "deactivate"] {
        let mut binding = p.clone();
        binding["action"] = action.into();
        assert!(parse(&binding).unwrap().permitted(grant, true));
        assert_eq!(
            parse(&binding).unwrap().permitted(grant, false),
            action == "deactivate"
        );
        binding["sequence"] = 7.into();
        assert!(!parse(&binding).unwrap().permitted(grant, true));
        binding.as_object_mut().unwrap().remove("sequence");
        binding["text"] = "unexpected".into();
        assert!(!parse(&binding).unwrap().permitted(grant, true));
    }
    for v in [
        json!(0),
        json!(-1),
        json!(4294967296u64),
        json!(0.5),
        Value::Null,
    ] {
        p["sequence"] = v;
        assert!(parse(&p).is_err());
        let mut file = p.clone();
        file.as_object_mut().unwrap().remove("action");
        file["direction"] = "fromRemote".into();
        assert!(serde_json::from_value::<Args>(file).is_err());
    }
}

#[tokio::test]
async fn delayed_file_receipt_precedes_content_and_cancel_blocks_late_demand() {
    for cancel in [true, false] {
        let mut h = Harness::new();
        let request = Arc::new(AtomicBool::new(false));
        let fake = Fake {
            demand: Some(request.clone()),
            ..Default::default()
        };
        let (id, review, job) = h.start(Direction::FromRemote, fake.clone());
        let mut q = h.next("fileClipboardPrepare").await;
        q["items"] = json!([{"name":"a","size":0},{"name":"b","size":3}]);
        h.session.receive_files("fileClipboardPrepared", q);
        review.await.unwrap();
        let receipt = h.commit(&id, Direction::FromRemote);
        h.next("fileClipboardCommit").await;
        h.event(
            "fileClipboardReadable",
            &id,
            json!({"direction":"fromRemote"}),
        );
        assert_eq!(receipt.await.unwrap()["status"], "clipboardReady");
        assert!(h.session.lock().clips.outgoing.is_none());
        assert!(fake.data.lock().unwrap().is_empty());
        if cancel {
            worker::end(&h.session, &id, "canceled");
        }
        request.store(true, Ordering::Release);
        if !cancel {
            for data in ["", "AQID"] {
                let mut q = h.next("fileClipboardRead").await;
                q["data"] = data.into();
                h.session.receive_files("fileClipboardData", q);
            }
            tokio::time::timeout(Duration::from_secs(2), async {
                while !fake.published.load(Ordering::Acquire) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            worker::end(&h.session, &id, "canceled");
        }
        assert_eq!(job.await.unwrap(), Err("changed"));
        assert_eq!(fake.published.load(Ordering::Acquire), !cancel);
        assert!(h.session.lock().clips.outgoing.is_none());
    }
}

#[tokio::test]
async fn inbound_empty_size_probe_and_content_before_receipt() {
    let mut h = Harness::new();
    let fake = Fake::default();
    let (id, review, job) = h.start(Direction::FromRemote, fake.clone());
    let mut q = h.next("fileClipboardPrepare").await;
    assert!(q.get("items").is_none());
    q["items"] = json!([{"name":"a","size":0},{"name":"b","size":3}]);
    h.session.receive_files("fileClipboardPrepared", q);
    assert_eq!(review.await.unwrap()["count"], 2);
    assert!(h.session.lock().clips.outgoing.is_none());
    let receipt = h.commit(&id, Direction::FromRemote);
    h.next("fileClipboardCommit").await;
    h.event(
        "fileClipboardReadable",
        &id,
        json!({"direction":"fromRemote"}),
    );
    for (index, length, data) in [(0, 0, ""), (1, 3, "AQID")] {
        let mut q = h.next("fileClipboardRead").await;
        assert_eq!(
            q,
            json!({"epoch":1,"offerId":id,"index":index,"offset":0,"length":length,"requestId":index+1})
        );
        assert!(!fake.published.load(Ordering::Acquire));
        q["data"] = data.into();
        h.session.receive_files("fileClipboardData", q);
    }
    assert_eq!(
        receipt.await.unwrap(),
        json!({"offerId":id,"direction":"fromRemote","status":"clipboardReady"})
    );
    assert!(fake.published.load(Ordering::Acquire));
    h.event("fileClipboardEnded", &id, json!({"reason":"expired"}));
    assert_eq!(job.await.unwrap(), Err("changed"));
    assert_eq!(
        h.session.lock().clips.ended.front(),
        Some(&json!({"offerId":id,"reason":"expired"}))
    );
}

#[tokio::test]
async fn cancel_and_rotation_cannot_be_undone_by_late_receipts() {
    let mut h = Harness::new();
    let (id, review, job) = h.start(Direction::ToRemote, Fake::default());
    let q = h.next("fileClipboardPrepare").await;
    worker::end(&h.session, &id, "canceled");
    worker::end(&h.session, &id, "canceled");
    h.session.receive_files("fileClipboardPrepared", q);
    assert!(review.await.is_err());
    assert!(job.await.unwrap().is_err());
    assert_eq!(h.session.lock().clips.ended.len(), 1);
    h.next("fileClipboardCancel").await;
    let (id, review, job) = h.start(Direction::ToRemote, Fake::default());
    let q = h.next("fileClipboardPrepare").await;
    h.session.receive_files("fileClipboardPrepared", q);
    review.await.unwrap();
    let receipt = h.commit(&id, Direction::ToRemote);
    h.next("fileClipboardCommit").await;
    h.session.reset_files(&mut h.session.lock());
    let Output::Json(canceled) = h.ws.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(canceled["payload"]["reason"], "canceled");
    let Output::Json(ended) = h.ws.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(ended["type"], "fileClipboardEnded");
    assert_eq!(ended["payload"], json!({"offerId":id,"reason":"changed"}));
    assert!(h.session.event_current("socket", &ended));
    assert!(!h.session.event_current("guest", &ended));
    h.event("fileClipboardOffered", &id, json!({"direction":"toRemote"}));
    assert!(receipt.await.is_err());
    assert!(job.await.unwrap().is_err());
    assert_eq!(h.next("fileClipboardReset").await, json!({"epoch":2}));
    h.session.receive_files("fileClipboardState", proof());
    assert!(!h.session.lock().clips.evidence.attempt);
}

#[tokio::test]
async fn current_socket_only_partial_caps_and_revocation() {
    let mut h = Harness::new();
    let session = &h.session;
    {
        let mut state = session.lock();
        assert!(access(session, &state, &h.window, "owner", 1, true).is_ok());
        assert!(access(session, &state, &h.window, "owner", 2, true).is_err());
        assert!(access(session, &state, &Window::mock("main", 2), "owner", 1, true).is_err());
        assert!(access(session, &state, &h.window, "other", 1, true).is_err());
        state.update_caps(&json!({"textClipboard":true})).unwrap();
        let caps = session.owner_caps(&state);
        assert_eq!(caps["fileClipboardCanAttemptToRemote"], true);
        assert_eq!(caps["fileClipboardToRemote"], "unknown");
        assert!(caps.get("offerTransportReady").is_none());
        session.emit(&state, "capabilities", caps);
    }
    let Output::Json(old) = h.ws.recv().await.unwrap() else {
        panic!()
    };
    assert!(session.event_current("socket", &old));
    let mut denied = proof();
    denied["fileClipboardToRemote"] = "denied".into();
    session.receive_files("fileClipboardState", denied);
    assert!(!session.event_current("socket", &old));
    let control = Control {
        session: session.clone(),
        generation: 1,
    };
    session.exited.send_replace(true);
    let result = control
        .sharing(Sharing {
            file_from_remote: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(result["disconnected"], true);
    assert_eq!(result["fileClipboard"], false);
    assert!(session.lock().closed);
}

#[tokio::test]
async fn changed_selection_or_wrong_phase_must_never_publish() {
    let mut h = Harness::new();
    let native = Fake::default();
    let (id, review, job) = h.start(Direction::FromRemote, native.clone());
    h.next("fileClipboardPrepare").await;
    h.event(
        "fileClipboardReadable",
        &id,
        json!({"direction":"fromRemote"}),
    );
    assert!(review.await.is_err());
    assert!(job.await.unwrap().is_err());
    h.next("fileClipboardCancel").await;
    let (_, review, job) = h.start(Direction::FromRemote, native.clone());
    let mut q = h.next("fileClipboardPrepare").await;
    native.changed.store(true, Ordering::Release);
    q["items"] = json!([{"name":"a","size":0}]);
    h.session.receive_files("fileClipboardPrepared", q);
    assert!(review.await.is_err());
    assert_eq!(job.await.unwrap(), Err("changed"));
    assert!(!native.published.load(Ordering::Acquire));
}

// Drive the real worker and sealed Unix staging tree up to a simulated
// native button action. No window, pasteboard, desktop or remote host.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn staged_inbound_files_need_a_live_final_copy_and_exact_ownership() {
    use super::super::unix::{Board, Clipboard};
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::mpsc as sync};

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Accept,
        Refuse,
        Revoke,
        Handover,
        Expire,
        Changed,
        Cancel,
        LostOwnership,
        ReplacedFile,
    }
    struct Sheet {
        parent: PathBuf,
        shown: Option<oneshot::Sender<()>>,
        click: sync::Receiver<Case>,
        copied: Arc<AtomicBool>,
        changed: Arc<AtomicBool>,
    }
    impl Board for Sheet {
        fn check(&self) -> worker::Result<()> {
            (!self.changed.load(Ordering::Acquire))
                .then_some(())
                .ok_or(worker::CHANGED)
        }
        fn selection(&self) -> worker::Result<Option<Vec<PathBuf>>> {
            panic!("inbound must never read a local selection")
        }
        fn private_parent(&self) -> worker::Result<PathBuf> {
            Ok(self.parent.clone())
        }
        fn publish_copy(
            &mut self,
            files: &[PathBuf],
            guard: &dyn Fn() -> worker::Result<()>,
        ) -> worker::Result<()> {
            assert_eq!(files.len(), 2);
            assert_eq!(fs::read(&files[0]).unwrap(), Vec::<u8>::new());
            assert_eq!(fs::read(&files[1]).unwrap(), [1, 2, 3]);
            self.shown.take().unwrap().send(()).unwrap();
            let action = self.click.recv_timeout(Duration::from_secs(2)).unwrap();
            if action == Case::Refuse {
                return Err("canceled");
            }
            guard()?;
            self.check()?;
            assert!(!self.copied.swap(true, Ordering::AcqRel));
            if action == Case::LostOwnership {
                self.changed.store(true, Ordering::Release);
            }
            Ok(())
        }
    }
    use Case::*;
    for case in [
        Accept,
        Refuse,
        Revoke,
        Handover,
        Expire,
        Changed,
        Cancel,
        LostOwnership,
        ReplacedFile,
    ] {
        // Only the Finder adapter can wait for user input inside publish_copy.
        if case == ReplacedFile && !cfg!(target_os = "macos") {
            continue;
        }
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
        let (shown, opened) = oneshot::channel();
        let (button, click) = sync::sync_channel(1);
        let copied = Arc::new(AtomicBool::new(false));
        let changed = Arc::new(AtomicBool::new(false));
        let sheet = Sheet {
            parent: parent.clone(),
            shown: Some(shown),
            click,
            copied: copied.clone(),
            changed: changed.clone(),
        };
        let mut h = Harness::new();
        let (id, review, job) = h.start(Direction::FromRemote, Clipboard::new(sheet));
        let mut q = h.next("fileClipboardPrepare").await;
        q["items"] = json!([{"name":"empty","size":0},{"name":"文.txt","size":3}]);
        h.session.receive_files("fileClipboardPrepared", q);
        assert_eq!(review.await.unwrap()["bytesTotal"], 3);
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
        let mut receipt = h.commit(&id, Direction::FromRemote);
        h.next("fileClipboardCommit").await;
        h.event(
            "fileClipboardReadable",
            &id,
            json!({"direction":"fromRemote"}),
        );
        for data in ["", "AQID"] {
            let mut q = h.next("fileClipboardRead").await;
            q["data"] = data.into();
            h.session.receive_files("fileClipboardData", q);
        }
        opened.await.unwrap();
        assert!(!copied.load(Ordering::Acquire));
        assert!(matches!(
            receipt.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        match case {
            Revoke => {
                let mut state = proof();
                state["fileClipboardFromRemote"] = "denied".into();
                h.session.receive_files("fileClipboardState", state);
            }
            Handover => h.session.reset_files(&mut h.session.lock()),
            Expire => h.session.lock().clips.active.as_mut().unwrap().until = Instant::now(),
            Changed => changed.store(true, Ordering::Release),
            Cancel => worker::end(&h.session, &id, "canceled"),
            ReplacedFile => {
                let folder = fs::read_dir(&parent)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                fs::write(folder.join("文.txt"), [4, 5, 6, 7]).unwrap();
            }
            _ => {}
        }
        button.send(case).unwrap();
        if case == Accept {
            assert_eq!(
                receipt.await.unwrap(),
                json!({"offerId":id,"direction":"fromRemote","status":"clipboardReady"})
            );
            h.session
                .input(
                    "socket",
                    serde_json::from_value(json!({"version":1,"sid":h.session.sid,
                "generation":1,"viewId":"owner","requestId":3,"type":"releaseAll","payload":{}}))
                    .unwrap(),
                )
                .unwrap();
            assert!(h.session.lock().clips.active.is_some());
            assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
            worker::end(&h.session, &id, "expired");
        } else {
            assert!(receipt.await.is_err(), "{case:?}");
        }
        assert!(job.await.unwrap().is_err());
        assert_eq!(
            copied.load(Ordering::Acquire),
            matches!(case, Accept | LostOwnership),
            "{case:?}"
        );
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 0, "{case:?}");
    }
}
