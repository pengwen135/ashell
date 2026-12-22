//! Offline only. Inject a native selection, never a JS destination or a real dialog.
use super::super::{files::Start, DbPool, Output, Sharing, View};
use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tokio::sync::{mpsc, Notify, Semaphore};

#[cfg(target_os = "macos")]
#[path = "save_macos.rs"]
mod macos;

struct Fixture {
    control: Control,
    window: Window,
    incoming: PathBuf,
    out: PathBuf,
    _ws: mpsc::Receiver<Output>,
    _helper: crate::service::rdp::commands::Receiver,
    _root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().canonicalize().unwrap().join("out");
        fs::create_dir(&out).unwrap();
        let sid = secret();
        let drive = Arc::new(Drive::new(&sid, &root.path().join("db")).unwrap());
        let incoming = Path::new(drive.path().unwrap()).join("下载");
        // Darwin TMPDIR may be reached via /var. Only resolve the isolated
        // fixture root. Never canonicalize a supplied save destination.
        #[cfg(target_os = "macos")]
        let incoming = incoming.canonicalize().unwrap();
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
        });
        Self {
            control: Control {
                session,
                generation: 1,
            },
            window: Window::mock("main", 1),
            incoming,
            out,
            _ws: ws,
            _helper: helper,
            _root: root,
        }
    }
    fn session(&self) -> &Session {
        &self.control.session
    }
    fn drive(&self) -> &Arc<Drive> {
        drive(&self.control).unwrap()
    }
    fn add(&self, name: &str, bytes: &[u8]) {
        fs::write(self.incoming.join(name), bytes).unwrap();
        // Synthetic readiness only. This does not exercise RDPDR close
        // notification or authorize treating a stable size as a close.
        self.drive().mark_ready(name);
        assert!(self
            .drive()
            .list()
            .unwrap()
            .iter()
            .any(|e| e["name"] == name && e["ready"] == true));
    }
    fn choose(&self, name: &str, leaf: &str) -> SaveResult<String> {
        let pending = reserve(&self.control, &self.window, name, "另存为…")?;
        pending.selected(&self.window, Destination::select(self.out.join(leaf))?)
    }
    async fn post(&self, name: &str) -> (String, u64) {
        let e = self
            .drive()
            .list()
            .unwrap()
            .into_iter()
            .find(|e| e["name"] == name)
            .unwrap();
        let task = self
            .drive()
            .clone()
            .prepare(Start::Download {
                file_id: e["fileId"].as_str().unwrap().into(),
                confirm_snapshot: e["directory"] == true,
            })
            .unwrap()
            .finish()
            .await
            .unwrap();
        assert_eq!(task["status"], "queued");
        (
            task["transferId"].as_str().unwrap().into(),
            task["bytesTotal"].as_u64().unwrap(),
        )
    }
    fn task(&self, id: &str) -> Value {
        self.drive()
            .tasks()
            .into_iter()
            .find(|t| t["transferId"] == id)
            .unwrap()
    }
    fn take(&self, save: &str, id: &str, len: u64) -> SaveResult<Job> {
        claim(&self.control, &self.window, save.into(), id.into(), len)
    }
    async fn job(&self) -> Job {
        let grant = self.choose("file", "result").unwrap();
        let (id, n) = self.post("file").await;
        self.take(&grant, &id, n).unwrap()
    }
    fn empty(&self) {
        assert_eq!(fs::read_dir(&self.out).unwrap().count(), 0);
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn unconfirmed(&self, transfer: &str, bytes: u64) {
        let task = self.task(transfer);
        assert_eq!(
            task,
            json!({
                "transferId": transfer, "sid": self.session().sid,
                "direction":"download", "stage":"download", "status":"failed",
                "bytesDone":bytes, "bytesTotal":bytes, "errorCode":"RDP_SAVE_UNCONFIRMED"
            })
        );
        assert_eq!(self.drive().cancel(transfer).unwrap(), task);
        assert_eq!(self.drive().save_worker_error(transfer), UNCONFIRMED);
        assert_eq!(self.task(transfer), task);
        assert!(self.session().lock().saves.0.is_empty());
    }
}

#[test]
fn invoke_accepts_only_the_top_level_contract() {
    let choose = json!({"sid":"s","controlToken":"c","name":"a","title":"Save as…"});
    assert!(serde_json::from_value::<Choose>(choose.clone()).is_ok());
    assert!(serde_json::from_value::<Choose>(json!({"request":choose})).is_err());
    let download = json!({"sid":"s","controlToken":"c","saveId":"i","transferId":"t","bytesTotal":0,"onProgress":"__CHANNEL__:1"});
    assert!(serde_json::from_value::<Download>(download.clone()).is_ok());
    for (field, bad) in [
        ("path", json!("out")),
        ("contents", json!([])),
        ("bytesTotal", json!(-1)),
        ("bytesTotal", json!(1.5)),
        ("onProgress", json!("bad")),
    ] {
        let mut v = download.clone();
        v[field] = bad;
        assert!(serde_json::from_value::<Download>(v).is_err());
    }
    let mut extra = choose.clone();
    extra["target"] = json!("out");
    assert!(serde_json::from_value::<Choose>(extra).is_err());
    assert!(serde_json::from_value::<Cancel>(json!({"sid":"s","saveId":"i"})).is_ok());
    assert!(
        serde_json::from_value::<Cancel>(json!({"sid":"s","saveId":"i","transferId":"t"})).is_err()
    );
}

#[tokio::test]
async fn dialog_cannot_outlive_a_detach_or_revocation() {
    let f = Fixture::new();
    f.add("file", b"data");
    let old = Control {
        session: f.control.session.clone(),
        generation: 0,
    };
    assert_eq!(
        reserve(&old, &f.window, "file", "Save as…").err(),
        Some(DENIED)
    );
    let pending = reserve(&f.control, &f.window, "file", "Save as…").unwrap();
    f.session().detach("owner");
    assert!(pending.cancel.has_changed().is_err());
    assert!(f.session().lock().saves.0.is_empty());
    let second = Fixture::new();
    second.add("file", b"data");
    let pending = reserve(&second.control, &second.window, "file", "Save as…").unwrap();
    second.session().finish();
    assert!(pending.cancel.has_changed().is_err());
    assert_eq!(second.choose("file", "new"), Err(DENIED));
    second.empty();
    f.empty();
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
#[tokio::test]
async fn unsupported_staging_is_refused_before_post() {
    let f = Fixture::new();
    f.add("file", b"data");
    assert_eq!(f.choose("file", "new"), Err(UNSAFE));
    assert!(f.session().lock().saves.0.is_empty());
    assert!(f.drive().tasks().is_empty());
    f.empty();
    fs::write(f.out.join("existing"), b"keep").unwrap();
    assert_eq!(f.choose("file", "existing"), Err(CHANGED));
    assert_eq!(fs::read(f.out.join("existing")).unwrap(), b"keep");
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod supported {
    use super::*;
    #[tokio::test]
    async fn ordinary_and_empty_only_complete_after_publish() {
        for data in [vec![], vec![0x45; 150001]] {
            let f = Fixture::new();
            f.add("报告.txt", &data);
            let id = f.choose("报告.txt", "副本.txt").unwrap();
            assert_eq!(id.len(), 32);
            assert!(id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert!(f.drive().tasks().is_empty());
            f.empty();
            let (transfer, total) = f.post("报告.txt").await;
            let job = f.take(&id, &transfer, total).unwrap();
            assert_eq!(f.take(&id, &transfer, total).err(), Some(DENIED));
            assert!(f.drive().clone().begin_download(transfer.clone()).is_err());
            let path = f.out.join("副本.txt");
            let mut events = vec![];
            let saved = job
                .run(|event| {
                    assert_eq!(f.task(&transfer)["status"], "running");
                    assert!(!path.exists());
                    assert_eq!(event.as_object().unwrap().len(), 2);
                    assert!(event["bytesDone"].as_u64().unwrap() <= total);
                    events.push(event);
                    Ok(())
                })
                .unwrap();
            assert_eq!(events[0], json!({"stage":"saving","bytesDone":0}));
            assert_eq!(
                events.last().unwrap(),
                &json!({"stage":"committing","bytesDone":total})
            );
            assert!(events.len() <= 2 + data.len().div_ceil(65536));
            assert_eq!(
                saved,
                json!({"status":"saved","transferId":transfer,"bytesDone":data.len()})
            );
            assert_eq!(fs::read(path).unwrap(), data);
            assert_eq!(fs::read_dir(&f.out).unwrap().count(), 1);
            assert_eq!(f.drive().cancel(&transfer).unwrap()["status"], "completed");
            assert_eq!(f.task(&transfer)["stage"], "savedLocally");
            assert!(!cancel(f.session(), &f.window, &id));
            assert_eq!(f.take(&id, &transfer, total).err(), Some(DENIED));
        }
    }

    #[tokio::test]
    async fn sustained_progress_has_no_lifetime_cap_or_idle_ticks() {
        const BLOCK: usize = 65536;
        const BLOCKS: usize = 172;
        let f = Fixture::new();
        let data = vec![3; BLOCK * BLOCKS];
        f.add("file", &data);
        let job = f.job().await;
        let transfer = job.transfer.clone();
        let start = Instant::now();
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let mut writes = 0;
        let mut reports = 0;
        let mut last_time = Duration::ZERO;
        let mut last_bytes = 0;
        let mut end = false;
        let result = job.copy(
            &mut |event| {
                assert!(!end);
                let bytes = event["bytesDone"].as_u64().unwrap();
                assert_eq!(f.task(&transfer)["bytesDone"], bytes);
                if event["stage"] == "committing" {
                    end = true;
                    assert_eq!(bytes, data.len() as u64);
                } else {
                    assert_eq!(event["stage"], "saving");
                    if reports == 0 {
                        assert_eq!(bytes, 0);
                    } else {
                        assert!(bytes > last_bytes);
                        assert!(elapsed.get() - last_time >= PROGRESS_INTERVAL);
                        assert!(elapsed.get() - last_time <= Duration::from_secs(2));
                    }
                    last_bytes = bytes;
                    last_time = elapsed.get();
                    reports += 1;
                }
                Ok(())
            },
            |file, chunk| {
                file.write_all(chunk)?;
                writes += 1;
                // Four fast writes coalesce. Then simulate >120s of active
                // writing after notification 100 without sleeping.
                let delta = if writes <= 4 {
                    Duration::from_millis(25)
                } else {
                    Duration::from_secs(2)
                };
                elapsed.set(elapsed.get() + delta);
                Ok(())
            },
            || start + elapsed.get(),
        );
        assert_eq!(writes, BLOCKS);
        assert_eq!(reports, 2 + BLOCKS - 4);
        assert!(end);
        assert_eq!(last_bytes, data.len() as u64);
        assert_eq!(
            job.finish(result).unwrap(),
            json!({"status":"saved","transferId":transfer,"bytesDone":data.len()})
        );
        assert_eq!(fs::read(f.out.join("result")).unwrap(), data);
    }

    #[tokio::test]
    async fn lost_confirmation_survives_cancel_revocation_and_worker_drop() {
        for mode in ["reply", "terminal-update", "drop"] {
            let f = Fixture::new();
            f.add("file", b"saved?");
            let job = f.job().await;
            let transfer = job.transfer.clone();
            let grant = job.id.clone();
            // Publish for real inside the fixture, then lose confirmation
            // while the task is still protected by commit admission.
            job.copy(
                &mut |_| Ok(()),
                |file, bytes| file.write_all(bytes),
                Instant::now,
            )
            .unwrap();
            assert!(!cancel(f.session(), &f.window, &grant));
            assert_eq!(f.drive().cancel(&transfer).unwrap()["status"], "running");
            f.session().lock().saves.close();
            f.drive().revoke();
            assert_eq!(f.drive().save_worker_error(&transfer), UNCONFIRMED);
            match mode {
                "drop" => drop(job),
                "terminal-update" => {
                    // A second update now fails. Neither a late cancellation
                    // nor the missing terminal transition may replace the code.
                    assert_eq!(job.reader.finish(Err(UNCONFIRMED)), Err(UNCONFIRMED));
                    assert_eq!(job.reader.finish(Err(CANCELED)), Err(UNCONFIRMED));
                    assert_eq!(job.reader.finish(Ok(())), Err(UNCONFIRMED));
                    assert_eq!(job.finish(Err(UNCONFIRMED)), Err(UNCONFIRMED));
                }
                _ => {
                    // Inject a late cancellation notification even though the
                    // normal cancellation endpoints already refuse it.
                    f.session().lock().saves.0[&grant].cancel.send_replace(true);
                    assert_eq!(job.finish(Err(UNCONFIRMED)), Err("RDP_SAVE_UNCONFIRMED"));
                }
            }
            f.unconfirmed(&transfer, 6);
            assert_eq!(fs::read(f.out.join("result")).unwrap(), b"saved?");
            assert_eq!(fs::read_dir(&f.out).unwrap().count(), 1);
        }
    }

    #[tokio::test]
    async fn failed_notification_before_commit_is_still_io() {
        let f = Fixture::new();
        f.add("file", b"ready");
        let job = f.job().await;
        let transfer = job.transfer.clone();
        let result = job.run(|event| {
            if event["stage"] == "committing" {
                Err(IO)
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err(IO));
        assert_eq!(f.task(&transfer)["errorCode"], "RDP_FILE_IO");
        assert_eq!(f.drive().save_worker_error(&transfer), IO);
        f.empty();
    }

    #[cfg(unix)]
    #[test]
    fn unix_publication_preserves_definite_failures() {
        use super::super::platform::publication_failure;
        assert_eq!(publication_failure(libc::EEXIST), CHANGED);
        for err in [libc::ENOSPC, libc::EDQUOT, libc::EACCES, libc::EROFS] {
            assert_eq!(publication_failure(err), IO);
        }
        for err in [libc::EINTR, libc::EIO, libc::ETIMEDOUT, 0] {
            assert_eq!(publication_failure(err), UNCONFIRMED);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_publication_distinguishes_rejection_from_lost_reply() {
        use super::super::platform::rename_result;
        use windows_sys::Win32::Foundation::{
            STATUS_ACCESS_DENIED, STATUS_DISK_FULL, STATUS_IO_DEVICE_ERROR, STATUS_IO_TIMEOUT,
            STATUS_OBJECT_NAME_COLLISION, STATUS_PENDING, STATUS_SHARING_VIOLATION,
        };
        assert_eq!(rename_result(0), Ok(()));
        assert_eq!(rename_result(STATUS_OBJECT_NAME_COLLISION), Err(CHANGED));
        assert_eq!(rename_result(STATUS_SHARING_VIOLATION), Err(CHANGED));
        assert_eq!(rename_result(STATUS_ACCESS_DENIED), Err(IO));
        assert_eq!(rename_result(STATUS_DISK_FULL), Err(IO));
        for status in [
            STATUS_IO_TIMEOUT,
            STATUS_IO_DEVICE_ERROR,
            STATUS_PENDING,
            -1,
        ] {
            assert_eq!(rename_result(status), Err(UNCONFIRMED));
        }
    }

    #[tokio::test]
    async fn zip_is_the_confirmed_snapshot_and_uses_its_encoded_length() {
        let f = Fixture::new();
        let dir = f.incoming.join("docs");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/item"), b"frozen").unwrap();
        f.drive().list().unwrap();
        assert_eq!(f.choose("docs", "bad"), Err(CHANGED));
        let grant = f.choose("docs.zip", "copy.zip").unwrap();
        let (id, total) = f.post("docs").await;
        assert!(total > 6);
        fs::write(dir.join("sub/item"), b"later").unwrap();
        f.take(&grant, &id, total).unwrap().run(|_| Ok(())).unwrap();
        let file = fs::File::open(f.out.join("copy.zip")).unwrap();
        assert_eq!(file.metadata().unwrap().len(), total);
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let mut text = String::new();
        zip.by_name("docs/sub/item")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "frozen");
        f.add("docs.zip", b"ambiguous");
        assert_eq!(f.choose("docs.zip", "bad"), Err(CHANGED));
    }

    #[tokio::test]
    async fn invalid_suggestions_and_replayed_or_mismatched_tasks() {
        let f = Fixture::new();
        f.add("file", b"abc");
        f.add("other", b"def");
        for name in [
            "",
            "..",
            "../file",
            "dir/file",
            r"dir\file",
            "NUL.txt",
            "file:stream",
            "bad.",
            "abc\u{202e}txt",
        ] {
            assert_eq!(f.choose(name, "out"), Err(UNSAFE));
            assert_eq!(target_name(Path::new(name)), Err(UNSAFE));
        }
        assert_eq!(f.choose("absent", "out"), Err(CHANGED));
        assert_eq!(
            reserve(&f.control, &f.window, "file", "arbitrary").err(),
            Some(UNSAFE)
        );
        let (old, n) = f.post("file").await;
        let grant = f.choose("file", "result").unwrap();
        assert_eq!(f.take(&grant, &old, n).err(), Some(CHANGED));
        assert_eq!(f.task(&old)["status"], "queued");
        let grant = f.choose("file", "result").unwrap();
        let (wrong, n) = f.post("other").await;
        assert_eq!(f.take(&grant, &wrong, n).err(), Some(CHANGED));
        let grant = f.choose("file", "result").unwrap();
        let upload = f
            .drive()
            .start(Start::Upload {
                name: "file".into(),
                size: n,
                relative_path: None,
            })
            .unwrap();
        assert_eq!(
            f.take(&grant, upload["transferId"].as_str().unwrap(), n)
                .err(),
            Some(CHANGED)
        );
        let grant = f.choose("file", "result").unwrap();
        let (id, n) = f.post("file").await;
        assert_eq!(f.take(&grant, &id, n + 1).err(), Some(CHANGED));
        assert_eq!(f.take(&grant, &id, n).err(), Some(DENIED));
        let grant = f.choose("file", "result").unwrap();
        let (id, n) = f.post("file").await;
        f.drive().cancel(&id).unwrap();
        assert_eq!(f.take(&grant, &id, n).err(), Some(CHANGED));
        f.empty();
    }

    #[tokio::test]
    async fn same_window_only_bounded_selection_and_expiration() {
        let f = Fixture::new();
        let other = Fixture::new();
        f.add("file", b"x");
        other.add("file", b"x");
        let pending = reserve(&f.control, &f.window, "file", "Save as…").unwrap();
        assert_eq!(
            reserve(&f.control, &f.window, "file", "Save as…").err(),
            Some(DENIED)
        );
        drop(pending); // native dialog canceled
        let grant = f.choose("file", "result").unwrap();
        let (id, n) = f.post("file").await;
        let recycled = Window::mock("main", 2);
        assert!(!cancel(f.session(), &recycled, &grant));
        assert!(!cancel(other.session(), &f.window, &grant));
        assert_eq!(other.take(&grant, &id, n).err(), Some(DENIED));
        assert_eq!(
            claim(&f.control, &recycled, grant.clone(), id.clone(), n).err(),
            Some(DENIED)
        );
        assert!(cancel(f.session(), &f.window, &grant));
        assert!(!cancel(f.session(), &f.window, &grant));
        let ids: Vec<_> = (0..MAX_SAVES)
            .map(|_| f.choose("file", "result").unwrap())
            .collect();
        assert_eq!(f.choose("file", "result"), Err(DENIED));
        f.session().lock().saves.expire_at(Instant::now() + TTL);
        for id in ids {
            assert!(!cancel(f.session(), &f.window, &id));
        }
        let pending = reserve(&f.control, &f.window, "file", "Save as…").unwrap();
        f.session().lock().view.as_mut().unwrap().key = "resumed".into();
        assert_eq!(
            pending.selected(&f.window, Destination::select(f.out.join("late")).unwrap()),
            Err(DENIED)
        );
        let grant = f.choose("file", "result").unwrap();
        f.session().detach("resumed");
        assert!(!cancel(f.session(), &f.window, &grant));
        assert_eq!(f.choose("file", "result"), Err(DENIED));
        f.empty();
    }

    #[tokio::test]
    async fn handover_retires_selection_but_keeps_claimed_copy_in_session() {
        let f = Fixture::new();
        f.add("file", b"once");
        let job = f.job().await;
        let transfer = job.transfer.clone();
        let idle = f.choose("file", "idle").unwrap();
        let pending = reserve(&f.control, &f.window, "file", "Save as…").unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let guest = Window::mock(&format!("ashell-rdp-{id}"), 3);
        assert_eq!(
            reserve(&f.control, &guest, "file", "Save as…").err(),
            Some(DENIED)
        );
        let (tx, _ws) = mpsc::channel(16);
        let s = f.session();
        s.begin_preview(
            &mut s.lock(),
            View {
                id,
                key: "second".into(),
                tx,
                cursor: Default::default(),
            },
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            pending.selected(&f.window, Destination::select(f.out.join("late")).unwrap()),
            Err(CANCELED)
        );
        assert!(!cancel(s, &f.window, &idle));
        assert_eq!(
            reserve(&f.control, &guest, "file", "Save as…").err(),
            Some(DENIED)
        );
        assert_eq!(f.choose("file", "bad"), Err(DENIED));
        {
            let mut state = s.lock();
            let preview = state.preview.as_mut().unwrap();
            preview.delivered = true;
            preview.seq = Some(7);
            s.preview_ack(&mut state, 7).unwrap();
            state.saves.destroyed("main", 2, false);
        }
        let new_control = Control {
            session: f.control.session.clone(),
            generation: 2,
        };
        assert_eq!(f.choose("file", "bad"), Err(DENIED));
        assert_eq!(
            reserve(&new_control, &f.window, "file", "Save as…").err(),
            Some(DENIED)
        );
        let choice = reserve(&new_control, &guest, "file", "Save as…").unwrap();
        let grant = choice
            .selected(&guest, Destination::select(f.out.join("new")).unwrap())
            .unwrap();
        assert!(!cancel(s, &guest, &job.id));
        assert_eq!(
            claim(&new_control, &guest, grant, transfer.clone(), 4).err(),
            Some(CHANGED)
        );
        job.run(|_| panic!("old channel after handover")).unwrap();
        assert_eq!(fs::read(f.out.join("result")).unwrap(), b"once");
        assert_eq!(f.drive().tasks().len(), 1);
        assert_eq!(f.task(&transfer)["status"], "completed");
        assert_eq!(f.task(&transfer)["stage"], "savedLocally");
    }

    #[tokio::test]
    async fn cancel_until_commit_and_revoke_clear_staging() {
        for mode in ["window", "session", "disconnect", "task", "grant"] {
            let f = Fixture::new();
            f.add("file", &[8; 100]);
            let job = f.job().await;
            let id = job.id.clone();
            let transfer = job.transfer.clone();
            let result = job.run(|event| {
                if event["stage"] == "committing" {
                    assert_eq!(f.task(&transfer)["status"], "running");
                    match mode {
                        "window" => f.session().lock().saves.destroyed("main", 1, false),
                        "session" => f.session().finish(),
                        "disconnect" => f.session().detach("owner"),
                        "task" => {
                            assert_eq!(f.drive().cancel(&transfer).unwrap()["status"], "canceled")
                        }
                        _ => {
                            assert!(cancel(f.session(), &f.window, &id));
                            assert!(!cancel(f.session(), &f.window, &id));
                        }
                    }
                }
                Ok(())
            });
            assert_eq!(result, Err(CANCELED));
            assert_eq!(f.task(&transfer)["status"], "canceled");
            assert!(f.session().lock().saves.0.is_empty());
            f.empty();
        }
    }

    #[tokio::test]
    async fn partial_write_error_cleanup_and_new_explicit_retry() {
        let f = Fixture::new();
        let data = vec![42; 131073];
        f.add("file", &data);
        let job = f.job().await;
        let id = job.id.clone();
        let transfer = job.transfer.clone();
        let mut first = true;
        let failed = job.run_with(
            |_| Ok(()),
            |file, bytes| {
                if first {
                    first = false;
                    return file.write_all(bytes);
                }
                file.write_all(&bytes[..1])?;
                Err(std::io::ErrorKind::StorageFull.into())
            },
        );
        assert_eq!(failed, Err(IO));
        f.empty();
        let task = f.task(&transfer);
        assert_eq!(task["status"], "failed");
        assert_eq!(task["errorCode"], "RDP_FILE_IO");
        assert_eq!(task["bytesDone"], 65536);
        assert!(task.get("placedPath").is_none());
        assert_eq!(f.take(&id, &transfer, 131073).err(), Some(DENIED));
        let dropped = f.job().await;
        let transfer = dropped.transfer.clone();
        drop(dropped);
        assert_eq!(f.task(&transfer)["errorCode"], "RDP_TRANSFER_INTERRUPTED");
        assert_eq!(f.job().await.run(|_| Err(IO)), Err(IO));
        f.empty();
        f.job().await.run(|_| Ok(())).unwrap();
        assert_eq!(fs::read(f.out.join("result")).unwrap(), data);
    }

    fn replace_same_stamp(path: &Path) {
        let before = fs::metadata(path).unwrap();
        // Keep the old inode allocated until its replacement really exists.
        let held = path.with_file_name("previous");
        fs::rename(path, &held).unwrap();
        let mut replacement = fs::File::create_new(path).unwrap();
        replacement.write_all(b"new").unwrap();
        drop(replacement);
        let replacement = fs::OpenOptions::new().write(true).open(path).unwrap();
        replacement
            .set_modified(before.modified().unwrap())
            .unwrap();
        drop(replacement);
        fs::remove_file(held).unwrap();
        let after = fs::metadata(path).unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    }

    #[tokio::test]
    async fn recheck_after_dialog_and_after_selection_before_post() {
        let f = Fixture::new();
        f.add("file", b"old");
        let pending = reserve(&f.control, &f.window, "file", "Save as…").unwrap();
        f.add("file", b"changed");
        assert_eq!(
            pending.selected(&f.window, Destination::select(f.out.join("late")).unwrap()),
            Err(CHANGED)
        );
        let grant = f.choose("file", "new").unwrap();
        f.add("file", b"changed again");
        let (id, n) = f.post("file").await;
        assert_eq!(f.take(&grant, &id, n).err(), Some(CHANGED));
        assert_eq!(f.task(&id)["status"], "queued");
        assert!(f.session().lock().saves.0.is_empty());
        f.empty();
    }

    #[tokio::test]
    async fn cancellation_cannot_reverse_an_admitted_commit() {
        let f = Fixture::new();
        f.add("file", b"");
        let job = f.job().await;
        let _source = job.reader.open().unwrap();
        #[cfg(target_os = "macos")]
        let mut stage = job.destination.create(&job.reader, job.total).unwrap();
        #[cfg(not(target_os = "macos"))]
        let mut stage = job.destination.create().unwrap();
        stage.file().sync_all().unwrap();
        stage
            .publish(&job.destination, || {
                job.commit()?;
                assert!(!cancel(f.session(), &f.window, &job.id));
                assert_eq!(
                    f.drive().cancel(&job.transfer).unwrap()["status"],
                    "running"
                );
                Ok(())
            })
            .unwrap();
        drop(stage);
        job.reader.finish(Ok(())).unwrap();
        assert_eq!(f.task(&job.transfer)["status"], "completed");
        assert_eq!(fs::metadata(f.out.join("result")).unwrap().len(), 0);
    }

    #[tokio::test]
    async fn reject_replaced_source_and_existing_or_replaced_target() {
        let f = Fixture::new();
        f.add("file", b"abc");
        let job = f.job().await;
        replace_same_stamp(&f.incoming.join("file"));
        f.drive().mark_ready("file");
        assert_eq!(job.run(|_| Ok(())), Err(CHANGED));
        f.empty();
        f.drive().list().unwrap();
        let target = f.out.join("result");
        let job = f.job().await;
        assert_eq!(
            job.run(|event| {
                if event["stage"] == "saving" && event["bytesDone"] == 0 {
                    fs::write(&target, b"old").unwrap();
                }
                if event["stage"] == "committing" {
                    replace_same_stamp(&target);
                }
                Ok(())
            }),
            Err(CHANGED)
        );
        assert_eq!(f.choose("file", "result"), Err(CHANGED));
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read_dir(&f.out).unwrap().count(), 1);
        fs::hard_link(&target, f.out.join("alias")).unwrap();
        assert_eq!(f.choose("file", "alias"), Err(UNSAFE));
    }

    #[cfg(windows)]
    #[test]
    fn staged_handle_is_self_cleaning_without_rust_drop() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap().join("unpublished");
        let dest = Destination::select(path.clone()).unwrap();
        let mut stage = dest.create().unwrap();
        stage.file().write_all(b"staged").unwrap();
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        let mut stage = std::mem::ManuallyDrop::new(stage);
        // SAFETY: simulate kernel handle teardown without invoking Stage::drop.
        unsafe { std::ptr::drop_in_place(stage.file()) };
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        assert!(!path.exists());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn no_replace_even_if_a_file_appears_after_the_last_check() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap().join("raced");
        let dest = Destination::select(path.clone()).unwrap();
        let mut stage = dest.create().unwrap();
        stage.file().write_all(b"staged").unwrap();
        stage.file().sync_all().unwrap();
        let result = stage.publish(&dest, || {
            fs::File::create_new(&path)
                .unwrap()
                .write_all(b"other")
                .unwrap();
            Ok(())
        });
        assert_eq!(result, Err(CHANGED));
        stage.discard().unwrap();
        drop(stage);
        assert_eq!(fs::read(&path).unwrap(), b"other");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linked_into_moved_parent_requires_local_confirmation() {
        let f = Fixture::new();
        f.add("file", b"copy");
        let job = f.job().await;
        let transfer = job.transfer.clone();
        let _source = job.reader.open().unwrap();
        let mut stage = job.destination.create().unwrap();
        stage.file().write_all(b"copy").unwrap();
        stage.file().sync_all().unwrap();
        job.reader.progress(job.total).unwrap();
        let moved = f.out.with_file_name("previous");
        let result = stage.publish(&job.destination, || {
            job.commit()?;
            fs::rename(&f.out, &moved).unwrap();
            fs::create_dir(&f.out).unwrap();
            fs::write(f.out.join("result"), b"keep").unwrap();
            Ok(())
        });
        drop(stage);
        assert_eq!(job.finish(result), Err(UNCONFIRMED));
        f.unconfirmed(&transfer, 4);
        assert_eq!(fs::read(moved.join("result")).unwrap(), b"copy");
        assert_eq!(fs::read(f.out.join("result")).unwrap(), b"keep");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_follow_for_parent_leaf_or_replaced_directory() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        f.add("file", b"safe");
        let root = f.out.parent().unwrap();
        symlink(&f.incoming, f.out.join("link")).unwrap();
        assert_eq!(f.choose("file", "link/name"), Err(UNSAFE));
        symlink(f.incoming.join("file"), f.out.join("leaf")).unwrap();
        assert_eq!(f.choose("file", "leaf"), Err(UNSAFE));
        let job = f.job().await;
        assert_eq!(
            job.run(|event| {
                if event["stage"] == "committing" {
                    fs::rename(&f.out, root.join("moved")).unwrap();
                    fs::create_dir(&f.out).unwrap();
                }
                Ok(())
            }),
            Err(CHANGED)
        );
        f.empty();
        assert!(!root.join("moved/result").exists());
        assert_eq!(fs::read(f.incoming.join("file")).unwrap(), b"safe");
    }
}
