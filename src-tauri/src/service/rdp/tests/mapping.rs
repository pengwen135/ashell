//! Synthetic pipe and session fixtures. No desktop, network or credentials.
use super::*;
use crate::service::rdp::{self, file_clipboard, flow::Header, ipc, DbPool, Output, Sharing, View};
use std::sync::Mutex;
use tokio::sync::mpsc;

pub(super) fn session(state: State) -> (Arc<Session>, crate::service::rdp::commands::Receiver) {
    let (commands, rx) = crate::service::rdp::commands::channel(16);
    (
        Arc::new(Session {
            sid: rdp::secret(),
            host: "example.test".into(),
            port: 3389,
            db: DbPool::connect_lazy("sqlite::memory:").unwrap(),
            sharing: Sharing::default(),
            drive: None,
            state: Mutex::new(state),
            commands,
            start: Notify::new(),
            handover_change: Notify::new(),
            stop: watch::channel(false).0,
            exited: watch::channel(false).0,
            _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
        }),
        rx,
    )
}

fn fixture() -> (Link, std::sync::mpsc::Receiver<Job>) {
    let (input, rx) = sync_channel(1);
    let mut link = Link::new(
        true,
        Instant::now(),
        1,
        "example.test",
        3389,
        "reader",
        "LAB",
    );
    link.lease = Some(Lease {
        creates: false,
        epoch: 7,
        connecting: false,
        ready: false,
        state: Status::Unknown,
        retired: watch::channel(false).0,
        released: watch::channel(true).1,
        input: Some(input),
        wake: Arc::default(),
        deadline: Some(Instant::now() + TICKET_TTL),
        last: 0,
        busy: false,
        output: None,
        rate: (Instant::now(), 0),
    });
    (link, rx)
}
#[path = "mapping/create.rs"]
mod create;

fn grant() -> Value {
    json!({"directoryMapping":{"version":1,"epoch":7,"mode":"readOnly","remoteName":"AShellDir"}})
}
fn evidence(state: Status, retired: bool) -> Evidence {
    Evidence {
        epoch: 7,
        state,
        retired,
    }
}
fn opening(id: u32) -> Value {
    json!({"epoch":7,"op":"open","requestId":id,"handle":BASE+id,
        "components":[],"kind":"directory","readable":true})
}

#[test]
fn no_implicit_device_and_exact_grant_echo() {
    let mut unbound = Link::default();
    let packet = json!({"type":"connect","payload":{"fileClipboard":false}});
    assert_eq!(unbound.connect(packet.clone()).unwrap(), packet);
    unbound.ready(&json!({})).unwrap();
    assert!(unbound.ready(&grant()).is_err());
    assert!(!available(false));
    let (mut link, _rx) = fixture();
    assert!(link.ready(&grant()).is_err());
    let sent = link
        .connect(json!({"type":"connect","payload":{}}))
        .unwrap();
    assert_eq!(sent["payload"], grant());
    for bad in [
        json!({}),
        json!({"directoryMapping":null}),
        json!({"directoryMapping":1}),
    ] {
        assert!(link.ready(&bad).is_err());
    }
    for (field, val) in [
        ("mode", json!("readWrite")),
        ("epoch", json!(6)),
        ("version", json!("1")),
        ("remoteName", json!("ASHDIR")),
        ("path", json!("x")),
    ] {
        let mut bad = grant();
        bad["directoryMapping"][field] = val;
        assert!(link.ready(&bad).is_err());
    }
    link.ready(&grant()).unwrap();
    assert!(link.ready(&grant()).is_err());
    assert!(!link.lease.as_ref().unwrap().permitted());
}

#[tokio::test]
async fn wire_rejects_duplicate_nested_echo_or_private_fields() {
    for raw in [
        r#"{"type":"ready","payload":{"directoryMapping":{"version":1,"epoch":0,"epoch":7,"mode":"readOnly","remoteName":"AShellDir"}}}"#,
        r#"{"type":"directoryMappingState","payload":{"epoch":7,"state":"denied","state":"allowed","retired":false}}"#,
        r#"{"type":"directoryMappingRequest","payload":{"requestId":1,"requestId":2}}"#,
    ] {
        let mut frame = ((raw.len() + 1) as u32).to_le_bytes().to_vec();
        frame.push(1);
        frame.extend(raw.as_bytes());
        assert!(ipc::read(&mut frame.as_slice()).await.is_err());
    }
    for (key, value) in [
        ("op", json!("write")),
        ("handle", json!(BASE)),
        ("components", Value::Null),
        ("readable", json!(1)),
        ("epoch", json!(0)),
        ("requestId", json!(1.5)),
        ("extra", json!(true)),
    ] {
        let mut p = opening(1);
        p[key] = value;
        assert!(Request::parse(p).is_err());
    }
    assert!(Request::parse(
        json!({"op":"close","epoch":7,"requestId":2,"handle":BASE+1,"data":""})
    )
    .is_err());
    assert!(Request::parse(opening(MAX_REQUEST + 1)).is_err());
}

#[test]
fn retired_or_late_evidence_cannot_restore_supply() {
    let (mut link, _rx) = fixture();
    let l = link.lease.as_mut().unwrap();
    assert!(l.update(evidence(Status::Allowed, false)).is_err());
    l.ready = true;
    l.update(evidence(Status::Negotiating, false)).unwrap();
    assert!(l.submit(Request::parse(opening(1)).unwrap()).is_err());
    assert!(l.update(evidence(Status::Allowed, true)).is_err());
    assert!(!l
        .update(Evidence {
            epoch: 8,
            state: Status::Allowed,
            retired: false
        })
        .unwrap());
    assert!(!l.permitted());
    l.update(evidence(Status::Denied, true)).unwrap();
    assert!(!l.update(evidence(Status::Allowed, false)).unwrap());
    assert!(l.state == Status::Denied && !l.permitted());
    assert_eq!(
        link.revoke().unwrap(),
        json!({"type":"directoryMappingRevoke","payload":{"epoch":7}})
    );
}

#[test]
fn one_in_flight_expiry_replay_rate_and_revoke() {
    let (mut link, rx) = fixture();
    let l = link.lease.as_mut().unwrap();
    l.ready = true;
    l.update(evidence(Status::Allowed, false)).unwrap();
    let request = |id| Request::parse(opening(id)).unwrap();
    l.submit(request(3)).unwrap();
    l.submit(request(1)).unwrap();
    assert!(l.submit(request(4)).is_err());
    assert!(matches!(rx.try_recv(),Ok(Job::Execute(q)) if q.id==3));
    assert!(rx.try_recv().is_err());
    l.answer(1, json!({}), true);
    assert!(l.output.is_none());
    l.deadline = Some(Instant::now());
    l.answer(3, json!({}), true);
    assert!(l.output.is_none());
    l.busy = false;
    l.rate = (Instant::now(), 2048);
    assert!(l.submit(request(5)).is_err());
    l.retire(Status::Unknown);
    l.answer(3, json!({}), true);
    assert!(link.take().is_none());
}

#[tokio::test]
async fn blocked_control_precedes_directory_and_revocation_discards_dequeued_bytes() {
    let (mut link, _rx) = fixture();
    let l = link.lease.as_mut().unwrap();
    l.ready = true;
    l.state = Status::Allowed;
    l.busy = true;
    l.last = 4;
    l.answer(4,json!({"type":"directoryMappingResult","payload":{"requestId":4,"epoch":7,"op":"close","status":"ok"}}),true);
    let (s, mut rx) = session(State {
        mapping: link,
        ..Default::default()
    });
    s.command("ack", json!({"seq":7})).unwrap();
    let mut writer = file_clipboard::Writer::new(&s, &mut rx);
    assert_eq!(writer.recv().await.unwrap()["type"], "ack");
    let late = writer.recv().await.unwrap();
    s.finish();
    let mut output = Vec::new();
    assert!(s.write_mapping(&mut output, late).await.is_err());
    assert!(output.is_empty());
}

#[tokio::test]
async fn next_request_can_arrive_after_last_byte_before_windows_flush_wakes() {
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };
    struct Sink(Arc<Session>);
    impl tokio::io::AsyncWrite for Sink {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            assert!(self.0.lock().mapping.lease.as_ref().unwrap().busy);
            Poll::Ready(Ok(bytes.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(
                self.0
                    .receive_mapping("directoryMappingRequest", opening(3)),
            )
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }
    let (mut link, rx) = fixture();
    let l = link.lease.as_mut().unwrap();
    l.ready = true;
    l.state = Status::Allowed;
    l.last = 2;
    l.busy = true;
    let (s, _control) = session(State {
        mapping: link,
        started: true,
        ..Default::default()
    });
    let data = json!({"type":"directoryMappingResult","payload":{"requestId":2,"epoch":7,
        "handle":BASE+1,"op":"close","status":"ok"}});
    s.write_mapping(&mut Sink(s.clone()), data).await.unwrap();
    assert!(matches!(rx.try_recv(),Ok(Job::Execute(q)) if q.id==3));
    assert!(s.lock().mapping.lease.as_ref().unwrap().current(3));
}

#[tokio::test]
async fn revoke_aborts_a_partially_written_reply_and_expires_stale_data() {
    use tokio::io::AsyncReadExt;
    let (mut link, _rx) = fixture();
    let l = link.lease.as_mut().unwrap();
    l.ready = true;
    l.state = Status::Allowed;
    l.busy = true;
    l.last = 2;
    l.deadline = Some(Instant::now() + BUDGET);
    let data = json!({"type":"directoryMappingResult","payload":{"requestId":2,"epoch":7,
        "handle":BASE+1,"op":"read","status":"ok","data":"YWJj"}});
    l.answer(2, data.clone(), true);
    let (s, _control) = session(State {
        mapping: link,
        ..Default::default()
    });
    let (mut writer, mut reader) = tokio::io::duplex(1);
    let send = s.write_mapping(&mut writer, data);
    let revoke = async {
        reader.read_u8().await.unwrap();
        s.finish();
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(1), async { tokio::join!(send, revoke) })
            .await
            .unwrap();
    assert!(result.is_err());
    assert!(s.lock().mapping.take().is_none());
}

#[tokio::test]
async fn only_current_controller_receives_mapping_and_handover_preserves_the_device() {
    let (mut mapping, _rx) = fixture();
    let l = mapping.lease.as_mut().unwrap();
    l.ready = true;
    l.state = Status::Allowed;
    l.deadline = None;
    let (tx, mut old) = mpsc::channel(16);
    let (s, _commands) = session(State {
        mapping,
        started: true,
        size: Some((640, 480)),
        view: Some(View {
            key: "original".into(),
            id: "first".into(),
            tx,
            cursor: Default::default(),
        }),
        ..Default::default()
    });
    let (tx, mut guest) = mpsc::channel(16);
    let mut state = s.lock();
    state.update_caps(&json!({"fileTransfer":true})).unwrap();
    s.replay_mapping(&state);
    let Output::Json(previous) = old.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(previous["payload"]["directoryMapping"], "allowed");
    assert_eq!(previous["payload"]["fileTransferState"], "unknown");
    assert!(state.flow.offer_header(Header {
        epoch: 1,
        seq: 1,
        base: 0,
        full: true
    }));
    state.flow.delivered(1);
    assert!(state.flow.ack(1));
    s.begin_preview(
        &mut state,
        View {
            key: "guest".into(),
            id: "second".into(),
            tx,
            cursor: Default::default(),
        },
        Instant::now(),
    )
    .unwrap();
    while let Ok(Output::Json(msg)) = guest.try_recv() {
        assert!(msg["payload"].get("directoryMapping").is_none());
    }
    let p = state.preview.as_mut().unwrap();
    p.seq = Some(2);
    p.delivered = true;
    s.preview_ack(&mut state, 2).unwrap();
    assert_eq!(state.mapping.lease.as_ref().unwrap().epoch, 7);
    drop(state);
    assert!(!s.event_current("original", &previous));
    let Output::Json(role) = guest.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(role["payload"]["directoryMappingMode"], MODE);
    let Output::Json(snapshot) = guest.try_recv().unwrap() else {
        panic!()
    };
    assert!(s.event_current("guest", &snapshot));
    assert_eq!(snapshot["payload"]["directoryMapping"], "allowed");
    assert!(snapshot["payload"].get("epoch").is_none());
    s.receive_mapping(
        "directoryMappingState",
        json!({"epoch":7,"state":"unknown","retired":true}),
    )
    .unwrap();
    assert!(!s.event_current("guest", &snapshot));
}
