//! No real dialogs, desktop drops, network or user files. Use the same
//! selection, scan, ownership, Drive and worker code as the four commands.
use super::super::{files::Start, DbPool, Output, Sharing, View};
use super::*;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};
use tokio::sync::{mpsc, watch, Notify};

struct Fixture {
    control: Control,
    window: Window,
    root: PathBuf,
    placed: PathBuf,
    _ws: mpsc::Receiver<Output>,
    _helper: crate::service::rdp::commands::Receiver,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        // Resolve ONLY the isolated fixture root (Darwin TMPDIR may use /var).
        let root = temp.path().canonicalize().unwrap().join("input");
        fs::create_dir(&root).unwrap();
        let sid = secret();
        let drive = Arc::new(Drive::new(&sid, &temp.path().join("db")).unwrap());
        let placed = Path::new(drive.path().unwrap()).join("上传");
        let (commands, helper) = crate::service::rdp::commands::channel(16);
        let (tx, ws) = mpsc::channel(16);
        let session = Arc::new(Session {
            sid,
            host: "example.test".into(),
            port: 3389,
            db: DbPool::connect_lazy("sqlite::memory:").unwrap(),
            sharing: Sharing {
                drive: true,
                ..Default::default()
            },
            drive: Some(drive),
            state: std::sync::Mutex::new(State {
                view: Some(View {
                    id: "inline".into(),
                    key: "owner".into(),
                    tx,
                    cursor: Default::default(),
                }),
                started: true,
                size: Some((640, 480)),
                ..Default::default()
            }),
            commands,
            start: Notify::new(),
            handover_change: Notify::new(),
            stop: watch::channel(false).0,
            exited: watch::channel(false).0,
            _permit: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
        });
        Self {
            control: Control {
                session,
                generation: 1,
            },
            window: Window::mock("main", 42),
            root,
            placed,
            _ws: ws,
            _helper: helper,
            _temp: temp,
        }
    }
    fn session(&self) -> &Session {
        &self.control.session
    }
    fn drive(&self) -> &Arc<Drive> {
        self.session().drive.as_ref().unwrap()
    }
    fn choose(&self, kind: Kind, path: PathBuf) -> Result<Value> {
        let op = Operation::begin(&self.control, &self.window)?;
        let roots = source::select(vec![path], kind, op.guard())?;
        op.selected(&self.control, &self.window, roots)
    }
    fn collect(&self, id: &str) -> Result<Value> {
        let (op, roots) = Operation::collect(&self.control, &self.window, id.into())?;
        let items = source::scan(roots, op.guard())?;
        op.collected(&self.control, &self.window, items)
    }
    fn file(&self, bytes: &[u8]) -> Value {
        let path = self.root.join("a.bin");
        fs::write(&path, bytes).unwrap();
        let pick = self.choose(Kind::Files, path).unwrap();
        self.collect(pick["selectionId"].as_str().unwrap()).unwrap()
    }
    fn post(&self, rel: &str, size: u64) -> String {
        let task = self
            .drive()
            .start(Start::Upload {
                name: rel.rsplit('/').next().unwrap().into(),
                relative_path: Some(rel.into()),
                size,
            })
            .unwrap();
        task["transferId"].as_str().unwrap().into()
    }
    fn task(&self, id: &str) -> Value {
        self.drive()
            .tasks()
            .into_iter()
            .find(|t| t["transferId"] == id)
            .unwrap()
    }
    fn claim(&self, batch: &Value, i: usize, id: &str) -> Result<Job> {
        claim(
            &self.control,
            &self.window,
            batch["selectionId"].as_str().unwrap(),
            batch["items"][i]["sourceId"].as_str().unwrap(),
            id.into(),
        )
    }
    fn empty(&self) {
        assert_eq!(fs::read_dir(&self.placed).unwrap().count(), 0);
        let private = self.placed.parent().unwrap().parent().unwrap();
        assert!(fs::read_dir(private)
            .unwrap()
            .all(|p| matches!(p.unwrap().file_name().to_str(), Some(".owner" | "share"))));
    }
}

#[test]
fn strict_native_arguments_only() {
    for kind in ["files", "folder", "drop"] {
        let mut v = json!({"sid":"s","controlToken":"c","kind":kind});
        let valid =
            |v: Value| serde_json::from_value::<Choose>(v).is_ok_and(|c| c.validate().is_ok());
        assert_eq!(valid(v.clone()), kind != "drop");
        v["paths"] = Value::Null;
        assert!(!valid(v.clone()));
        v["paths"] = json!(["a"]);
        assert_eq!(valid(v.clone()), kind == "drop");
        v["path"] = json!("a");
        assert!(!valid(v));
    }
    let mut v = json!({"sid":"s","controlToken":"c","selectionId":"x"});
    assert!(serde_json::from_value::<Collect>(v.clone()).is_ok());
    v["sourceId"] = json!("a");
    v["transferId"] = json!("t");
    v["onProgress"] = json!("__CHANNEL__:1");
    assert!(serde_json::from_value::<SendFile>(v.clone()).is_ok());
    for key in ["path", "content", "size", "relativePath", "name"] {
        let mut bad = v.clone();
        bad[key] = json!("private");
        assert!(serde_json::from_value::<SendFile>(bad).is_err());
    }
    assert!(serde_json::from_value::<Release>(json!({"sid":"s","selectionId":"x"})).is_ok());
    assert!(serde_json::from_value::<Release>(v).is_err());
}

#[tokio::test]
async fn os_drop_is_exact_ordered_single_window_and_short_lived() {
    let f = Fixture::new();
    let owner = Owner::new(&f.session().lock(), &f.window, 1).unwrap();
    let at = Instant::now();
    let receipt = || drop_event::Receipt {
        at,
        owners: HashMap::from([("s".into(), owner.clone())]),
        paths: vec![PathBuf::from("一"), PathBuf::from("two")],
    };
    let paths = ["一".to_string(), "two".to_string()];
    let other = Owner {
        window: Window::mock("main", 43),
        ..owner.clone()
    };
    for wrong in [
        other,
        Owner {
            generation: 2,
            ..owner.clone()
        },
        Owner {
            socket: "new".into(),
            ..owner.clone()
        },
    ] {
        assert_eq!(receipt().consume("s", &wrong, &paths, at), Err(UNSAFE));
    }
    assert_eq!(receipt().consume("other", &owner, &paths, at), Err(UNSAFE));
    assert_eq!(
        receipt().consume("s", &owner, &paths, at + Duration::from_secs(5)),
        Err(UNSAFE)
    );
    assert_eq!(receipt().consume("s", &owner, &paths[..1], at), Err(UNSAFE));
    assert_eq!(
        receipt().consume("s", &owner, &["two".into(), "一".into()], at),
        Err(UNSAFE)
    );
    assert_eq!(
        receipt().consume("s", &owner, &["一".into(), "./two".into()], at),
        Err(UNSAFE)
    );
    assert_eq!(
        receipt().consume("s", &owner, &paths, at).unwrap(),
        receipt().paths
    );
    let mut event = receipt();
    event.owners = HashMap::from([(f.session().sid.clone(), owner.clone())]);
    let events = std::sync::Mutex::new(HashMap::from([(f.window.label.clone(), event)]));
    let take = || drop_event::take_from(&events, &f.control, &f.window, &paths);
    assert_eq!(take().unwrap(), receipt().paths);
    assert_eq!(take(), Err(UNSAFE));
}

#[tokio::test]
async fn scan_after_confirmation_only_no_private_paths_and_real_empty_file() {
    let f = Fixture::new();
    let dir = f.root.join("文档");
    fs::create_dir_all(dir.join("层")).unwrap();
    let pick = f.choose(Kind::Folder, dir.clone()).unwrap();
    let id = pick["selectionId"].as_str().unwrap();
    assert_eq!(pick, json!({"selectionId":id,"names":["文档"]}));
    assert_eq!(f.collect(id), Err(FOLDER));
    fs::write(dir.join("层").join("空"), []).unwrap();
    let pick = f.choose(Kind::Drop, dir).unwrap();
    let id = pick["selectionId"].as_str().unwrap();
    let batch = f.collect(id).unwrap();
    let source = batch["items"][0]["sourceId"].as_str().unwrap();
    assert_ne!(source, id);
    for s in [id, source] {
        assert_eq!(s.len(), 32);
        assert!(s
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }
    assert_eq!(
        batch,
        json!({"selectionId":id,"items":[{"sourceId":source,"name":"空","size":0,"relativePath":"文档/层/空"}]})
    );
    assert_eq!(f.collect(id), Err(DENIED));
    let task = f.post("文档/层/空", 0);
    let row = f
        .claim(&batch, 0, &task)
        .unwrap()
        .run(|_| panic!("no heartbeat"))
        .unwrap();
    assert_eq!(row["placedPath"], "文档/层/空");
    assert_eq!(row, f.task(&task));
    assert_eq!(fs::metadata(f.placed.join("文档/层/空")).unwrap().len(), 0);
}

#[tokio::test]
async fn changing_choice_detaching_releasing_and_expiry_fence_late_results() {
    let f = Fixture::new();
    let path = f.root.join("a");
    fs::write(&path, b"a").unwrap();
    let old = Operation::begin(&f.control, &f.window).unwrap();
    let roots = source::select(vec![path.clone()], Kind::Files, old.guard()).unwrap();
    let choice = f.choose(Kind::Files, path.clone()).unwrap();
    assert_eq!(old.selected(&f.control, &f.window, roots), Err(DENIED));
    let id = choice["selectionId"].as_str().unwrap();
    let (scan, roots) = Operation::collect(&f.control, &f.window, id.into()).unwrap();
    let items = source::scan(roots, scan.guard()).unwrap();
    let next = f.choose(Kind::Files, path.clone()).unwrap();
    assert_eq!(scan.guard()(), Err(DENIED));
    assert_eq!(scan.collected(&f.control, &f.window, items), Err(DENIED));
    let id = next["selectionId"].as_str().unwrap();
    let other = Window::mock("main", 43);
    assert_eq!(f.session().lock().uploads.release(&other, id), Err(DENIED));
    assert_eq!(
        Operation::collect(&f.control, &other, id.into()).err(),
        Some(DENIED)
    );
    f.session().lock().uploads.expire(Instant::now() + PICK_TTL);
    assert_eq!(f.collect(id), Err(DENIED));
    let batch = f.file(b"abc");
    let id = batch["selectionId"].as_str().unwrap();
    let task = f.post("a.bin", 3);
    let job = f.claim(&batch, 0, &task).unwrap();
    assert_eq!(f.session().lock().uploads.release(&other, id), Err(DENIED));
    for _ in 0..2 {
        assert_eq!(f.session().lock().uploads.release(&f.window, id), Ok(true));
    }
    assert_eq!(job.run(|_| false).unwrap()["status"], "completed");
    let batch = f.file(b"abc");
    f.session()
        .lock()
        .uploads
        .expire(Instant::now() + QUEUE_TTL);
    assert_eq!(f.claim(&batch, 0, &f.post("a.bin", 3)).err(), Some(DENIED));
    let choice = f.choose(Kind::Files, path).unwrap();
    f.session().detach("owner");
    assert_eq!(
        f.collect(choice["selectionId"].as_str().unwrap()),
        Err(DENIED)
    );
}

#[tokio::test]
async fn claim_requires_exact_source_new_post_and_current_controller() {
    let f = Fixture::new();
    let early = f.post("a.bin", 3);
    let batch = f.file(b"abc");
    for id in [
        early,
        f.post("other", 3),
        f.post("dir/a.bin", 3),
        f.post("a.bin", 4),
    ] {
        assert_eq!(f.claim(&batch, 0, &id).err(), Some(DENIED));
        assert_eq!(f.task(&id)["status"], "queued");
    }
    let download = Path::new(f.drive().path().unwrap()).join("下载/a.bin");
    fs::write(download, b"abc").unwrap();
    f.drive().mark_ready("a.bin");
    let entries = f.drive().list().unwrap();
    let down = f
        .drive()
        .start(Start::Download {
            file_id: entries[0]["fileId"].as_str().unwrap().into(),
            confirm_snapshot: false,
        })
        .unwrap();
    assert_eq!(
        f.claim(&batch, 0, down["transferId"].as_str().unwrap())
            .err(),
        Some(DENIED)
    );
    let task = f.post("a.bin", 3);
    let other = Fixture::new();
    assert_eq!(
        other.claim(&batch, 0, &other.post("a.bin", 3)).err(),
        Some(DENIED)
    );
    assert_eq!(
        f.claim(&batch, 0, &other.post("a.bin", 3)).err(),
        Some(DENIED)
    );
    let stale = Control {
        session: f.control.session.clone(),
        generation: 0,
    };
    assert_eq!(Operation::begin(&stale, &f.window).err(), Some(DENIED));
    let id = batch["selectionId"].as_str().unwrap();
    assert_eq!(
        claim(&f.control, &f.window, id, &secret(), task.clone()).err(),
        Some(DENIED)
    );
    f.session().lock().view.as_mut().unwrap().key = "new".into();
    assert_eq!(f.claim(&batch, 0, &task).err(), Some(DENIED));
    f.session().lock().revoked = true;
    assert_eq!(Operation::begin(&f.control, &f.window).err(), Some(DENIED));
}

#[tokio::test]
async fn claimed_copy_survives_preview_and_handover_without_old_progress() {
    let f = Fixture::new();
    let batch = f.file(b"copy");
    let task = f.post("a.bin", 4);
    let job = f.claim(&batch, 0, &task).unwrap();
    let pick = f.choose(Kind::Files, f.root.join("a.bin")).unwrap();
    let idle = f.collect(pick["selectionId"].as_str().unwrap()).unwrap();
    let pending = f.post("a.bin", 4);
    let s = f.session();
    let id = uuid::Uuid::new_v4().to_string();
    let guest = Window::mock(&format!("ashell-rdp-{id}"), 3);
    let (tx, _rx) = mpsc::channel(16);
    s.begin_preview(
        &mut s.lock(),
        View {
            id,
            key: "guest".into(),
            tx,
            cursor: Default::default(),
        },
        Instant::now(),
    )
    .unwrap();
    assert_eq!(Operation::begin(&f.control, &guest).err(), Some(DENIED));
    assert_eq!(f.claim(&idle, 0, &pending).err(), Some(DENIED));
    {
        let mut state = s.lock();
        let preview = state.preview.as_mut().unwrap();
        preview.delivered = true;
        preview.seq = Some(7);
        s.preview_ack(&mut state, 7).unwrap();
    }
    let control = Control {
        session: f.control.session.clone(),
        generation: 2,
    };
    assert!(Operation::begin(&control, &guest).is_ok());
    assert_eq!(Operation::begin(&f.control, &f.window).err(), Some(DENIED));
    let row = job.run(|_| panic!("retired channel")).unwrap();
    assert_eq!(row["status"], "completed");
    assert_eq!(row, f.task(&task));
    assert_eq!(fs::read(f.placed.join("a.bin")).unwrap(), b"copy");
}

#[tokio::test]
async fn multiple_roots_shared_concurrency_and_unclaimed_release() {
    let f = Fixture::new();
    let paths: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|name| {
            let path = f.root.join(name);
            fs::write(&path, name.as_bytes()).unwrap();
            path
        })
        .collect();
    let choice = Operation::begin(&f.control, &f.window).unwrap();
    let roots = source::select(paths, Kind::Files, choice.guard()).unwrap();
    let pick = choice.selected(&f.control, &f.window, roots).unwrap();
    assert_eq!(pick["names"], json!(["a", "b", "c"]));
    let id = pick["selectionId"].as_str().unwrap();
    let batch = f.collect(id).unwrap();
    let a = f.post("a", 1);
    let b = f.post("b", 1);
    let c = f.post("c", 1);
    assert_eq!(f.claim(&batch, 1, &a).err(), Some(DENIED));
    let first = f.claim(&batch, 0, &a).unwrap();
    let second = f.claim(&batch, 1, &b).unwrap();
    assert_eq!(f.claim(&batch, 2, &c).err(), Some(LIMIT));
    assert_eq!(first.run(|_| true).unwrap()["placedPath"], "a");
    assert_eq!(f.session().lock().uploads.release(&f.window, id), Ok(true));
    assert_eq!(f.claim(&batch, 2, &c).err(), Some(DENIED));
    assert_eq!(second.run(|_| true).unwrap()["placedPath"], "b");
    assert_eq!(f.task(&c)["status"], "queued");
    f.drive().cancel(&c).unwrap();
    assert!(!f.placed.join("c").exists());
}

#[tokio::test]
async fn delete_during_read_wins_over_late_source_error() {
    let f = Fixture::new();
    let batch = f.file(b"file");
    let task = f.post("a.bin", 4);
    let result = f.claim(&batch, 0, &task).unwrap().execute(
        |_| panic!("no progress after cancellation"),
        |worker, source, progress| {
            worker.run_with(
                source,
                progress,
                |_, _| {
                    f.drive().cancel(&task).unwrap();
                    Err(io::Error::other("local read"))
                },
                |_, _| panic!("canceled write"),
            )
        },
    );
    let row = result.unwrap();
    assert_eq!(row, f.task(&task));
    assert_eq!(row["status"], "canceled");
    assert!(row["errorCode"].is_null());
    f.empty();
}

#[tokio::test]
async fn cancellation_channel_loss_manual_retry_and_collision() {
    let f = Fixture::new();
    let data = vec![7; 160000];
    let batch = f.file(&data);
    let post = || f.post("a.bin", data.len() as u64);
    let first = post();
    let job = f.claim(&batch, 0, &first).unwrap();
    let duplicate = post();
    assert_eq!(f.claim(&batch, 0, &duplicate).err(), Some(DENIED));
    let canceled = job
        .run(|done| {
            assert_eq!(done, 65536);
            f.drive().cancel(&first).unwrap();
            true
        })
        .unwrap();
    assert_eq!(canceled["status"], "canceled");
    assert_eq!(canceled, f.task(&first));
    f.empty();
    for id in [first, duplicate] {
        assert_eq!(f.claim(&batch, 0, &id).err(), Some(DENIED));
    }
    fs::write(f.placed.join("a.bin"), b"original").unwrap();
    let next = post();
    let mut updates = vec![];
    let row = f
        .claim(&batch, 0, &next)
        .unwrap()
        .run(|n| {
            updates.push(n);
            false
        })
        .unwrap();
    assert_eq!(updates, [65536]);
    assert_eq!(row["bytesDone"], data.len() as u64);
    assert_eq!(row, f.task(&next));
    assert_eq!(row["status"], "completed");
    assert_eq!(fs::read(f.placed.join("a.bin")).unwrap(), b"original");
    assert_eq!(
        fs::read(f.placed.join(row["placedPath"].as_str().unwrap())).unwrap(),
        data
    );
    assert_eq!(f.claim(&batch, 0, &post()).err(), Some(DENIED));
}

#[tokio::test]
async fn read_write_errors_get_snapshot_cleanup_and_revoke() {
    let f = Fixture::new();
    let batch = f.file(b"data");
    for code in [READ, IO] {
        let id = f.post("a.bin", 4);
        let job = f.claim(&batch, 0, &id).unwrap();
        let result = job.execute(
            |_| true,
            |worker, source, progress| {
                worker.run_with(
                    source,
                    progress,
                    |file, buf| {
                        if code == READ {
                            Err(io::Error::other("private source"))
                        } else {
                            file.read(buf)
                        }
                    },
                    |file, buf| {
                        file.write_all(&buf[..1])?;
                        Err(io::Error::other("private staging"))
                    },
                )
            },
        );
        assert_eq!(result, Err(code));
        let row = f.task(&id);
        assert_eq!(row["status"], "failed");
        assert_eq!(row["errorCode"], code);
        assert!(row.get("placedPath").is_none());
        assert_eq!(row, f.drive().cancel(&id).unwrap());
        f.empty();
    }
    let id = f.post("a.bin", 4);
    let job = f.claim(&batch, 0, &id).unwrap();
    f.session().finish();
    assert_eq!(job.run(|_| true).unwrap()["status"], "canceled");
    f.empty();
}

#[tokio::test]
async fn reject_same_stamp_replacement_and_changed_selection() {
    let f = Fixture::new();
    let path = f.root.join("a.bin");
    let batch = f.file(b"old");
    let task = f.post("a.bin", 3);
    let before = fs::metadata(&path).unwrap();
    fs::rename(&path, f.root.join("held")).unwrap();
    fs::write(&path, b"new").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    assert_eq!(
        f.claim(&batch, 0, &task).unwrap().run(|_| true),
        Err(CHANGED)
    );
    assert_eq!(f.task(&task)["errorCode"], CHANGED);
    f.empty();
    let pick = f.choose(Kind::Files, path.clone()).unwrap();
    fs::write(&path, b"changed").unwrap();
    assert_eq!(
        f.collect(pick["selectionId"].as_str().unwrap()),
        Err(CHANGED)
    );
    let dir = f.root.join("dir");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("child"), b"abc").unwrap();
    let pick = f.choose(Kind::Folder, dir.clone()).unwrap();
    fs::rename(&dir, f.root.join("old")).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("child"), b"abc").unwrap();
    assert_eq!(
        f.collect(pick["selectionId"].as_str().unwrap()),
        Err(CHANGED)
    );
}

#[tokio::test]
async fn links_unsafe_names_and_bounded_roots() {
    let f = Fixture::new();
    let dir = f.root.join("folder");
    fs::create_dir(&dir).unwrap();
    let path = f.root.join("a");
    fs::write(&path, b"a").unwrap();
    for name in ["alias.LNK", "shortcut.url", "x.webloc"] {
        assert_eq!(f.choose(Kind::Files, f.root.join(name)), Err(UNSAFE));
    }
    assert_eq!(f.choose(Kind::Files, dir.clone()), Err(UNSAFE));
    assert_eq!(f.choose(Kind::Folder, path.clone()), Err(UNSAFE));
    // PathBuf::push folds ".." for verbatim Windows paths. Append to
    // OsString so the picker receives the actual untrusted spelling.
    let mut raw = dir.as_os_str().to_owned();
    let sep = std::path::MAIN_SEPARATOR;
    raw.push(format!("{sep}..{sep}a"));
    assert!(raw.to_str().unwrap().contains(&format!("{sep}..{sep}")));
    assert_eq!(f.choose(Kind::Files, raw.into()), Err(UNSAFE));
    assert_eq!(
        source::bounded(&vec![path.clone(); Drive::upload_limits().0 + 1]),
        Err(QUOTA)
    );
    fs::hard_link(&path, dir.join("linked")).unwrap();
    let pick = f.choose(Kind::Folder, dir.clone()).unwrap();
    assert_eq!(
        f.collect(pick["selectionId"].as_str().unwrap()),
        Err(UNSAFE)
    );
    #[cfg(unix)]
    {
        fs::remove_file(dir.join("linked")).unwrap();
        std::os::unix::fs::symlink(&path, dir.join("linked")).unwrap();
        assert_eq!(f.choose(Kind::Files, dir.join("linked")), Err(UNSAFE));
        std::os::unix::fs::symlink(&dir, f.root.join("alias")).unwrap();
        assert_eq!(
            f.choose(Kind::Files, f.root.join("alias/linked")),
            Err(UNSAFE)
        );
        use std::os::unix::ffi::OsStrExt;
        let fifo = std::ffi::CString::new(dir.join("s").as_os_str().as_bytes()).unwrap();
        // SAFETY: unique FIFO inside the private fixture, no readers/writers.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(f.choose(Kind::Files, dir.join("s")), Err(UNSAFE));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn replacement_while_copying_is_never_published() {
    let f = Fixture::new();
    let batch = f.file(b"old");
    let task = f.post("a.bin", 3);
    let job = f.claim(&batch, 0, &task).unwrap();
    let result = job.run(|_| {
        fs::rename(f.root.join("a.bin"), f.root.join("held")).unwrap();
        fs::write(f.root.join("a.bin"), b"new").unwrap();
        true
    });
    assert_eq!(result, Err(CHANGED));
    assert_eq!(f.task(&task)["errorCode"], CHANGED);
    f.empty();
}
