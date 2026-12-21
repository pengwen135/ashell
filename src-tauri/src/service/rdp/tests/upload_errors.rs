//! Exercise the real task guard, including the interval before its Drop.
use super::*;
use axum::{body::to_bytes, response::IntoResponse};
use std::{fs, future::pending};

fn fixture() -> (tempfile::TempDir, Arc<Drive>) {
    let dir = tempfile::tempdir().unwrap();
    let drive = Arc::new(Drive::new("test", &dir.path().join("test.db")).unwrap());
    (dir, drive)
}

fn queue(drive: &Arc<Drive>) -> String {
    drive
        .start(Start::Upload {
            name: "file.bin".into(),
            relative_path: None,
            size: 4,
        })
        .unwrap()["transferId"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn lookup(drive: &Drive, id: &str) -> Value {
    drive
        .tasks()
        .into_iter()
        .find(|row| row["transferId"] == id)
        .unwrap()
}

fn failed(drive: &Arc<Drive>, id: &str, code: &str, done: u64) -> Value {
    let row = lookup(drive, id);
    assert_eq!(
        row,
        json!({
            "sid":"test","transferId":id,"direction":"upload","stage":"upload",
            "bytesDone":done,"bytesTotal":4,"status":"failed","errorCode":code
        })
    );
    assert_eq!(drive.cancel(id).unwrap(), row);
    assert_eq!(drive.index.lock().unwrap().tasks[id].reserved, 0);
    assert!(matches!(drive.clone().begin_download(id.to_owned()),
        Err(AppError::Conflict(code)) if code == "RDP_FILE_NOT_READY"));
    row
}

async fn bad_request(error: AppError, message: &str) {
    let response = error.into_response();
    assert_eq!(response.status(), 400);
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body, json!({"code":400,"message":message}));
}

const IO_MESSAGE: &str = "RDP_FILE_IO: check space, permissions and open files";

#[tokio::test]
async fn staging_errors_are_sanitized_and_terminal_before_guard_drop() {
    let (dir, drive) = fixture();
    let blocked = dir.path().join("private-name");
    fs::write(&blocked, b"original").unwrap();
    let id = queue(&drive);
    let running = drive.begin(id.clone(), true).unwrap();
    let error = running.create_upload(&blocked).unwrap_err();
    let row = failed(&drive, &id, "RDP_FILE_IO", 0);
    bad_request(error, IO_MESSAGE).await;
    drop(running);
    assert_eq!(lookup(&drive, &id), row);

    // A read-only handle fails on write or on the later flush of buffered bytes.
    // A second chunk also forces the preceding write result to be observed.
    for chunks in [vec!["data"], vec!["da", "ta"]] {
        let id = queue(&drive);
        let mut running = drive.begin(id.clone(), true).unwrap();
        let file = File::open(&blocked).await.unwrap();
        let input = stream::iter(
            chunks
                .into_iter()
                .map(|s| Ok::<_, io::Error>(Bytes::from(s))),
        );
        let err = running
            .write_upload(file, Body::from_stream(input), Duration::from_secs(60))
            .await
            .unwrap_err();
        let done = lookup(&drive, &id)["bytesDone"].as_u64().unwrap();
        assert!(done <= 4);
        let row = failed(&drive, &id, "RDP_FILE_IO", done);
        bad_request(err, IO_MESSAGE).await;
        drop(running);
        assert_eq!(lookup(&drive, &id), row);
    }
    assert_eq!(fs::read(blocked).unwrap(), b"original");
    assert_eq!(
        fs::read_dir(drive.storage.shared.join("上传"))
            .unwrap()
            .count(),
        0
    );
    let id = queue(&drive);
    let retry = drive.clone().upload(id, Body::from("data")).await.unwrap();
    assert_eq!(retry["placedPath"], "file.bin");
    assert_eq!(lookup(&drive, row["transferId"].as_str().unwrap()), row);
}

#[tokio::test]
async fn failed_publish_removes_staging_and_allows_same_session_collision_retry() {
    let (_dir, drive) = fixture();
    let root = drive.storage.private.path();
    let before = fs::read_dir(root).unwrap().count();
    let upload = drive.storage.shared.join("上传");
    let original = upload.join("file.bin");
    fs::write(&original, b"original").unwrap();
    // Publish cannot create a directory over the existing file.
    let task = drive
        .start(Start::Upload {
            name: "nested.bin".into(),
            relative_path: Some("file.bin/nested.bin".into()),
            size: 4,
        })
        .unwrap();
    let id = task["transferId"].as_str().unwrap();
    let err = drive
        .clone()
        .upload(id.to_owned(), Body::from("data"))
        .await
        .unwrap_err();
    bad_request(err, IO_MESSAGE).await;
    let row = failed(&drive, id, "RDP_FILE_IO", 4);
    assert_eq!(fs::read_dir(root).unwrap().count(), before);
    assert_eq!(fs::read_dir(&upload).unwrap().count(), 1);
    let retry = drive
        .clone()
        .upload(queue(&drive), Body::from("data"))
        .await
        .unwrap();
    let placed = retry["placedPath"].as_str().unwrap();
    assert!(placed.ends_with("-file.bin"));
    assert_eq!(fs::read(upload.join(placed)).unwrap(), b"data");
    assert_eq!(fs::read(original).unwrap(), b"original");
    assert_eq!(lookup(&drive, id), row);
}

#[tokio::test]
async fn idle_timeout_and_body_error_have_distinct_http_and_task_codes() {
    let (_dir, drive) = fixture();
    let id = queue(&drive);
    let mut running = drive.begin(id.clone(), true).unwrap();
    let file = File::from_std(tempfile::tempfile().unwrap());
    let stalled = Body::from_stream(stream::pending::<io::Result<Bytes>>());
    let err = running
        .write_upload(file, stalled, Duration::ZERO)
        .await
        .unwrap_err();
    let row = failed(&drive, &id, "RDP_TRANSFER_TIMEOUT", 0);
    bad_request(err, "RDP_TRANSFER_TIMEOUT").await;
    drop(running);
    assert_eq!(lookup(&drive, &id), row);

    let id = queue(&drive);
    let body = Body::from_stream(stream::iter([
        Ok(Bytes::from_static(b"ab")),
        Err(io::Error::from(io::ErrorKind::ConnectionReset)),
    ]));
    let err = drive.clone().upload(id.clone(), body).await.unwrap_err();
    bad_request(err, "RDP_UPLOAD_INTERRUPTED").await;
    failed(&drive, &id, "RDP_TRANSFER_INTERRUPTED", 2);
}

#[tokio::test]
async fn dropped_uploads_and_cancellation_preserve_partial_progress_and_cleanup() {
    let (_dir, drive) = fixture();
    let root = drive.storage.private.path();
    let before = fs::read_dir(root).unwrap().count();
    let id = queue(&drive);
    drop(
        drive
            .clone()
            .begin_upload(id.clone(), Body::empty())
            .unwrap(),
    );
    failed(&drive, &id, "RDP_TRANSFER_INTERRUPTED", 0);

    for cancel in [false, true] {
        let id = queue(&drive);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let input = stream::iter([Ok::<_, io::Error>(Bytes::from_static(b"ab"))]).chain(
            stream::once(async move {
                tx.send(()).unwrap();
                pending::<io::Result<Bytes>>().await
            }),
        );
        let upload = drive
            .clone()
            .begin_upload(id.clone(), Body::from_stream(input))
            .unwrap();
        let mut upload = Box::pin(upload);
        tokio::select! {
            result = &mut upload => panic!("unexpected completion: {result:?}"),
            signal = rx => signal.unwrap(),
        }
        let mut row = lookup(&drive, &id);
        assert_eq!(row["status"], "running");
        assert!(row["errorCode"].is_null() && row.get("placedPath").is_none());
        assert_eq!(row["bytesDone"], 2);
        if cancel {
            row["status"] = json!("canceled");
            assert_eq!(drive.cancel(&id).unwrap(), row);
        }
        drop(upload);
        if cancel {
            assert_eq!(lookup(&drive, &id), row);
        } else {
            failed(&drive, &id, "RDP_TRANSFER_INTERRUPTED", 2);
        }
        // Windows can finish closing a buffered Tokio file after drop.
        tokio::time::timeout(Duration::from_secs(2), async {
            while fs::read_dir(root).unwrap().count() != before {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            fs::read_dir(drive.storage.shared.join("上传"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[tokio::test]
async fn late_disk_or_body_error_cannot_replace_cancel_or_completion() {
    let (_dir, drive) = fixture();
    for cancel in [true, false] {
        let id = queue(&drive);
        let upload = drive
            .clone()
            .begin_upload(id.clone(), Body::from("data"))
            .unwrap();
        // Hold a delayed error callback for the same running phase.
        let late = Running {
            drive: drive.clone(),
            id: id.clone(),
            preparing: false,
            cancel: drive.index.lock().unwrap().tasks[&id].cancel.subscribe(),
        };
        let row = if cancel {
            let row = drive.cancel(&id).unwrap();
            assert!(matches!(upload.await, Err(AppError::Conflict(_))));
            assert_eq!(row["status"], "canceled");
            assert!(row.get("placedPath").is_none());
            row
        } else {
            let row = upload.await.unwrap();
            assert_eq!(row["status"], "completed");
            assert_eq!(row["placedPath"], "file.bin");
            row
        };
        let failure = late.upload_io::<()>(Err(io::Error::from_raw_os_error(112)));
        assert!(matches!(failure, Err(AppError::Conflict(code)) if code == "RDP_FILE_NOT_READY"));
        drop(late);
        assert!(row["errorCode"].is_null());
        assert_eq!(lookup(&drive, &id), row);
        assert_eq!(drive.cancel(&id).unwrap(), row);
    }

    // Cancellation occurs inside the winning body poll, after select checked the watch.
    let id = queue(&drive);
    let canceled = id.clone();
    let owner = drive.clone();
    let body = Body::from_stream(stream::once(async move {
        owner.cancel(&canceled).unwrap();
        Err::<Bytes, _>(io::Error::from(io::ErrorKind::ConnectionReset))
    }));
    let result = drive.clone().upload(id.clone(), body).await;
    assert!(matches!(result, Err(AppError::Conflict(code)) if code == "RDP_FILE_NOT_READY"));
    let row = lookup(&drive, &id);
    assert_eq!(row["status"], "canceled");
    assert!(row["errorCode"].is_null() && row.get("placedPath").is_none());
}

#[tokio::test]
async fn quota_and_short_body_keep_their_specific_errors() {
    let (_dir, drive) = fixture();
    let id = queue(&drive);
    let err = drive
        .clone()
        .upload(id.clone(), Body::from("large"))
        .await
        .unwrap_err();
    bad_request(err, "RDP_FILE_QUOTA").await;
    failed(&drive, &id, "RDP_FILE_QUOTA", 0);
    let id = queue(&drive);
    let err = drive
        .clone()
        .upload(id.clone(), Body::from("abc"))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::BadRequest(code) if code == "RDP_INVALID_REQUEST"));
    failed(&drive, &id, "RDP_LENGTH_MISMATCH", 3);
    assert_eq!(
        fs::read_dir(drive.storage.shared.join("上传"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn terminal_history_never_uses_an_active_slot_or_releases_published_bytes() {
    let (_dir, drive) = fixture();
    let first = queue(&drive);
    drive
        .clone()
        .upload(first.clone(), Body::from("data"))
        .await
        .unwrap();
    for _ in 0..HISTORY + LIMITS.count {
        let id = queue(&drive);
        drive.cancel(&id).unwrap();
    }
    assert!(drive.tasks().len() <= HISTORY + LIMITS.count);
    assert!(!drive.index.lock().unwrap().tasks.contains_key(&first));
    assert_eq!(drive.audit().unwrap(), None);
    assert_eq!(drive.index.lock().unwrap().usage.bytes, 4);
    let id = queue(&drive);
    assert!(drive.clone().upload(id, Body::from("bad")).await.is_err());
    let active: Vec<_> = (1..LIMITS.count).map(|_| queue(&drive)).collect();
    assert!(drive
        .start(Start::Upload {
            name: "more".into(),
            relative_path: None,
            size: 1
        })
        .is_err());
    drive.cancel(&active[0]).unwrap();
    let retry = queue(&drive);
    assert_eq!(lookup(&drive, &retry)["status"], "queued");
}

#[tokio::test]
async fn over_limit_item_does_not_hide_or_retire_its_neighbor() {
    let (_dir, drive) = fixture();
    let incoming = drive.storage.incoming();
    fs::write(incoming.join("good"), b"okay").unwrap();
    drive.mark_ready("good");
    let bad = incoming.join("oversize");
    fs::File::create(&bad)
        .unwrap()
        .set_len(LIMITS.file + 1)
        .unwrap();
    for _ in 0..2 {
        assert_eq!(drive.audit().unwrap(), Some("RDP_DRIVE_LIMIT"));
        assert!(!drive.revoked());
        assert!(drive
            .start(Start::Upload {
                name: "more".into(),
                relative_path: None,
                size: 1
            })
            .is_err());
    }
    let rows = drive.list().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "good");
    let job = drive
        .start(Start::Download {
            file_id: rows[0]["fileId"].as_str().unwrap().into(),
            confirm_snapshot: false,
        })
        .unwrap();
    let (_, body) = drive
        .clone()
        .begin_download(job["transferId"].as_str().unwrap().into())
        .unwrap()
        .await
        .unwrap();
    assert_eq!(&to_bytes(body, 8).await.unwrap()[..], b"okay");
    fs::remove_file(bad).unwrap();
    assert_eq!(drive.audit().unwrap(), None);
    let id = queue(&drive);
    drive.clone().upload(id, Body::from("data")).await.unwrap();
}

#[test]
fn audit_budget_change_fences_an_already_running_upload() {
    let (_dir, drive) = fixture();
    let id = queue(&drive);
    let running = drive.begin(id.clone(), true).unwrap();
    running.check_chunk(1).unwrap();
    let path = drive.storage.incoming().join("too-large");
    fs::File::create(&path)
        .unwrap()
        .set_len(LIMITS.file + 1)
        .unwrap();
    assert_eq!(drive.audit().unwrap(), Some("RDP_DRIVE_LIMIT"));
    assert!(running.check_chunk(1).is_err());
    failed(&drive, &id, "RDP_FILE_QUOTA", 0);
    fs::remove_file(path).unwrap();
    assert_eq!(drive.audit().unwrap(), None);
    let retry = queue(&drive);
    assert_ne!(id, retry);
}

#[cfg(unix)]
#[test]
fn root_identity_loss_is_distinct_from_a_single_bad_entry() {
    use std::os::unix::fs::symlink;
    let (_dir, drive) = fixture();
    let path = drive.storage.incoming();
    fs::write(path.join("good"), b"keep").unwrap();
    symlink("good", path.join("alias")).unwrap();
    assert_eq!(drive.audit().unwrap(), Some("RDP_FILE_UNSAFE"));
    assert_eq!(drive.list().unwrap().len(), 1);
    fs::rename(&path, drive.storage.shared.join("held")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(drive.audit().is_err());
    assert!(drive.list().is_err());
}
