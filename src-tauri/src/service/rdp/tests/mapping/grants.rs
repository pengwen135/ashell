use super::*;
use crate::service::rdp::{self, mapping::tests::session, Ticket};
fn fixture() -> (tempfile::TempDir, Choice, State) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().canonicalize().unwrap().join("chosen");
    std::fs::create_dir(&path).unwrap();
    let choice = Choice {
        window: Window::mock("main", 1),
        target: Target::new(1, "example.test", 3389, "reader", "LAB"),
        root: Arc::new(tree::Root::select(&path).unwrap()),
        issued: Instant::now(),
        claimed: false,
        _expiry: oneshot::channel().0,
    };
    let state = State {
        ticket: Some(Ticket::new(None, 1)),
        detached: Some(Instant::now()),
        mapping: Link::new(
            true,
            Instant::now(),
            1,
            "example.test",
            3389,
            "reader",
            "LAB",
        ),
        ..Default::default()
    };
    (temp, choice, state)
}

#[test]
fn only_explicit_second_confirmation_can_grant_create() {
    let (_temp, choice, _state) = fixture();
    assert!(!choice.root.creates);
    for result in [
        MessageDialogResult::Cancel,
        MessageDialogResult::No,
        MessageDialogResult::Yes,
        MessageDialogResult::Ok,
        MessageDialogResult::Custom("取消 / Cancel".into()),
    ] {
        assert!(!explicit_create(result));
    }
    assert!(explicit_create(MessageDialogResult::Custom(
        ALLOW_CREATE.into()
    )));
    let text = choice.target.write_prompt(choice.root.path());
    for part in [
        choice.root.path(),
        "example.test",
        "3389",
        "LAB",
        "reader",
        "AShellDir",
        "ASHDIR",
        "真实普通文件",
        "空间",
        "断开",
        "untrusted",
        "sensitive",
        "Disconnecting",
    ] {
        assert!(text.contains(part));
    }
}

#[test]
fn same_label_other_window_target_account_ticket_and_mode_are_not_authority() {
    let (_temp, mut choice, mut state) = fixture();
    let main = Window::mock("main", 1);
    assert_eq!(choose_allowed(1, "readWrite"), super::super::can_create());
    assert!(!choose_allowed(1, "readwrite"));
    assert!(!choose_allowed(0, "readOnly"));
    assert!(choose_allowed(1, "readOnly"));
    assert!(choice.accepts(&main, &state));
    state.mapping.created = Some(choice.issued - Duration::from_millis(1));
    assert!(!choice.accepts(&main, &state));
    state.mapping.created = Some(Instant::now());
    assert!(!choice.accepts(&Window::mock("main", 2), &state));
    assert!(!choice.accepts(&Window::mock("guest", 1), &state));
    let prompt = choice.target.prompt(choice.root.path());
    for text in [
        "example.test",
        "3389",
        "LAB",
        "reader",
        "只读",
        "AShellDir",
        "ASHDIR",
        choice.root.path(),
    ] {
        assert!(prompt.contains(text));
    }
    for target in [
        Target::new(2, "example.test", 3389, "reader", "LAB"),
        Target::new(1, "other.test", 3389, "reader", "LAB"),
        Target::new(1, "example.test", 3390, "reader", "LAB"),
        Target::new(1, "example.test", 3389, "other", "LAB"),
        Target::new(1, "example.test", 3389, "reader", "OTHER"),
    ] {
        state.mapping.target = Some(target);
        assert!(!choice.accepts(&main, &state));
    }
    state.mapping.target = Some(choice.target.clone());
    choice.issued = Instant::now() - TTL;
    assert!(!choice.accepts(&main, &state));
    state.ticket.as_mut().unwrap().issued = Instant::now() - TICKET_TTL;
    assert!(!Link::fresh(&state));
    state.ticket = Some(Ticket::new(None, 1));
    state.mapping = Link::new(
        false,
        Instant::now(),
        1,
        "example.test",
        3389,
        "reader",
        "LAB",
    );
    assert!(!Link::fresh(&state));
    assert!(
        serde_json::from_value::<Choose>(json!({"hostId":1,"mode":"readOnly","path":"x"})).is_err()
    );
    assert!(serde_json::from_value::<Bind>(
        json!({"sid":"a","controlToken":"b","mappingId":"x","mode":"readWrite"})
    )
    .is_err());
    assert!(serde_json::from_value::<rdp::Create>(
        json!({"hostId":1,"width":640,"height":480,"directoryMapping":{}})
    )
    .is_err());
}

#[tokio::test]
async fn write_binding_cannot_downgrade_or_replay_a_selection() {
    for downgrade in [true, false] {
        let (temp, mut choice, state) = fixture();
        Arc::get_mut(&mut choice.root).unwrap().creates = true;
        let main = choice.window.clone();
        let key = secret();
        CHOICES.lock().unwrap().insert(key.clone(), choice);
        let (s, _rx) = session(state);
        #[cfg(target_os = "macos")]
        {
            s.lock().mapping.registry = Some(temp.path().join("isolated.db"));
        }
        let control = || Control {
            session: s.clone(),
            generation: 1,
        };
        let (pending, _, root, until) = Reservation::begin(control(), key.clone(), &main).unwrap();
        let mut lease = worker(Arc::downgrade(&s), root, until).unwrap();
        let mut released = lease.released.clone();
        if downgrade {
            lease.creates = false;
        }
        let result = pending.commit(&main, lease);
        if downgrade {
            assert!(result.is_err());
            assert!(!s.lock().mapping.bound());
        } else {
            assert_eq!(
                result.unwrap(),
                json!({"remoteName":"AShellDir","mode":"readWrite","status":"bound"})
            );
        }
        assert!(!CHOICES.lock().unwrap().contains_key(&key));
        assert!(Reservation::begin(control(), key, &main).is_err());
        s.finish();
        tokio::time::timeout(Duration::from_secs(4), released.wait_for(|v| *v))
            .await
            .unwrap()
            .unwrap();
        drop(temp);
    }
}

#[tokio::test]
async fn wrong_target_burns_only_the_callers_ticket_and_blocks_login() {
    let (_temp, c, mut state) = fixture();
    let key = secret();
    let main = c.window.clone();
    CHOICES.lock().unwrap().insert(key.clone(), c);
    state.mapping.target.as_mut().unwrap().domain = "another".into();
    let (s, _rx) = session(state);
    assert!(Reservation::begin(
        Control {
            session: s.clone(),
            generation: 1
        },
        key.clone(),
        &main
    )
    .is_err());
    assert!(!CHOICES.lock().unwrap().contains_key(&key));
    let state = s.lock();
    assert!(state.ticket.is_none() && !state.mapping.bound() && state.mapping.blocks_attach());
}

#[tokio::test]
async fn bind_claim_excludes_attach_and_commits_once_then_pumps_real_worker() {
    let (_temp, c, state) = fixture();
    let main = c.window.clone();
    let key = secret();
    CHOICES.lock().unwrap().insert(key.clone(), c);
    let ticket = state.ticket.as_ref().unwrap().token.clone();
    let (s, mut rx) = session(state);
    SESSIONS.lock().unwrap().insert(s.sid.clone(), s.clone());
    let owner = || Control {
        session: s.clone(),
        generation: 1,
    };
    let (pending, _, root, until) = Reservation::begin(owner(), key.clone(), &main).unwrap();
    assert!(rdp::attach(&ticket, "early".into()).is_err());
    assert!(owner().ticket("bypass".into(), 1, false).is_err());
    assert!(Reservation::begin(owner(), key.clone(), &main).is_err());
    let lease = worker(Arc::downgrade(&s), root, until).unwrap();
    let epoch = lease.epoch;
    assert_eq!(
        pending.commit(&main, lease).unwrap(),
        json!({"mode":"readOnly","remoteName":"AShellDir","status":"bound"})
    );
    assert!(!CHOICES.lock().unwrap().contains_key(&key));
    let (_session, _key, _out) = rdp::attach(&ticket, "owner".into()).unwrap();
    assert!(Reservation::begin(owner(), key, &main).is_err());
    let connect = s
        .lock()
        .mapping
        .connect(json!({"type":"connect","payload":{}}))
        .unwrap();
    s.lock().mapping.ready(&connect["payload"]).unwrap();
    s.receive_mapping(
        "directoryMappingState",
        json!({"epoch":epoch,"state":"allowed","retired":false}),
    )
    .unwrap();
    s.receive_mapping(
        "directoryMappingRequest",
        json!({"epoch":epoch,"op":"open","components":[],
        "requestId":1,"handle":0x40000001,"kind":"directory","readable":true}),
    )
    .unwrap();
    let mut writer = rdp::file_clipboard::Writer::new(&s, &mut rx);
    let result = tokio::time::timeout(Duration::from_secs(3), writer.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["payload"]["directory"], true);
    assert_eq!(result["payload"]["status"], "ok");
    let mut out = Vec::new();
    s.write_mapping(&mut out, result).await.unwrap();
    let ipc::Packet::Event(event) = ipc::read(&mut out.as_slice()).await.unwrap() else {
        panic!()
    };
    assert_eq!(event.kind, "directoryMappingResult");
    assert_eq!(event.payload["epoch"], epoch);
    s.finish();
    assert!(s.lock().mapping.lease.as_ref().unwrap().input.is_none());
    s.exited.send_replace(true);
    owner().wait_for_exit().await.unwrap();
}

#[tokio::test]
async fn discarded_during_bind_or_lost_bind_future_closes_unattached_session() {
    for discard in [false, true] {
        let (_temp, c, state) = fixture();
        let main = c.window.clone();
        let key = secret();
        CHOICES.lock().unwrap().insert(key.clone(), c);
        let (s, _rx) = session(state);
        let (pending, _, root, until) = Reservation::begin(
            Control {
                session: s.clone(),
                generation: 1,
            },
            key.clone(),
            &main,
        )
        .unwrap();
        if discard {
            CHOICES.lock().unwrap().remove(&key);
            assert!(pending
                .commit(&main, worker(Arc::downgrade(&s), root, until).unwrap())
                .is_err());
        } else {
            drop(pending);
        }
        {
            let mut state = s.lock();
            assert!(
                state.ticket.is_none()
                    && state.mapping.blocks_attach()
                    && !state.started
                    && !state.mapping.bound()
            );
            assert!(state.mapping.abandoned.is_some());
            state.mapping.abandoned = Some(Instant::now());
        }
        tokio::time::timeout(Duration::from_secs(1), s.mapping_expiry())
            .await
            .unwrap();
        s.finish();
        assert!(s.lock().closed);
        assert!(!CHOICES.lock().unwrap().contains_key(&key));
    }
}
