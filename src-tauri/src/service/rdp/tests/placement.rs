use super::*;
use std::{fs, path::PathBuf};

fn queue(drive: &Arc<files::Drive>, path: &str, size: u64) -> String {
    let task = drive
        .start(files::Start::Upload {
            name: path.rsplit('/').next().unwrap().to_owned(),
            relative_path: path.contains('/').then(|| path.to_owned()),
            size,
        })
        .unwrap();
    assert_eq!(task["status"], "queued");
    assert!(task.get("placedPath").is_none());
    task["transferId"].as_str().unwrap().to_owned()
}

fn lookup(drive: &files::Drive, id: &str) -> Value {
    drive
        .tasks()
        .into_iter()
        .find(|t| t["transferId"] == id)
        .unwrap()
}

fn verify(drive: &files::Drive, result: &Value, expected: &[u8]) -> String {
    let id = result["transferId"].as_str().unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["stage"], "placed");
    assert_eq!(result["direction"], "upload");
    assert_eq!(lookup(drive, id), *result);
    assert_eq!(drive.cancel(id).unwrap(), *result);
    let path = result["placedPath"].as_str().unwrap();
    assert!(storage::relative(path, path.rsplit('/').next().unwrap()));
    let file = PathBuf::from(drive.path().unwrap()).join("上传").join(path);
    assert_eq!(fs::read(file).unwrap(), expected);
    path.to_owned()
}

fn renamed(name: &str) -> &str {
    let (prefix, suffix) = name.split_once('-').unwrap();
    assert_eq!(prefix.len(), 8);
    assert!(prefix
        .bytes()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert!(!suffix.is_empty());
    suffix
}

#[tokio::test]
async fn placement_concurrent_nested_uploads_preserve_every_file() {
    let dir = tempfile::tempdir().unwrap();
    let drive = Arc::new(files::Drive::new("test", &dir.path().join("test.db")).unwrap());
    let upload = |path: &str, data: &'static str| {
        let id = queue(&drive, path, data.len() as u64);
        drive.clone().begin_upload(id, Body::from(data)).unwrap()
    };
    let plain = upload("plain.txt", "plain").await.unwrap();
    assert_eq!(verify(&drive, &plain, b"plain"), "plain.txt");
    let path = "项目/中文二级/同名.bin";
    let original = upload(path, "original").await.unwrap();
    assert_eq!(verify(&drive, &original, b"original"), path);
    let left = upload(path, "left");
    let right = upload(path, "right");
    let running: Vec<_> = drive
        .tasks()
        .into_iter()
        .filter(|t| t["status"] == "running")
        .collect();
    assert_eq!(running.len(), 2);
    assert!(running.iter().all(|t| t.get("placedPath").is_none()));
    let (left, right) = tokio::join!(left, right);
    let a = verify(&drive, &left.unwrap(), b"left");
    let b = verify(&drive, &right.unwrap(), b"right");
    assert_ne!(a, b);
    for placed in [a, b] {
        assert_eq!(
            renamed(placed.strip_prefix("项目/中文二级/").unwrap()),
            "同名.bin"
        );
    }
    assert_eq!(verify(&drive, &original, b"original"), path);
}

fn full_path(name: &str) -> String {
    let parent = format!("{}/", "项".repeat(66)).repeat(5);
    let padding = "x".repeat(1024 - parent.len() - name.len() - 1);
    let path = format!("{parent}{padding}/{name}");
    assert_eq!(path.len(), 1024);
    path
}

#[tokio::test]
async fn placement_respects_utf8_name_and_relative_path_limits() {
    let dir = tempfile::tempdir().unwrap();
    let drive = Arc::new(files::Drive::new("test", &dir.path().join("test.db")).unwrap());
    let long = format!("{}😀.txt", "文".repeat(64));
    assert_eq!(long.len(), 200);
    for (path, suffix) in [
        (long, format!("{}.txt", "文".repeat(62))),
        (full_path("界界界界界a.bin"), "界界.bin".to_owned()),
        (format!("{} abcdefghi", "a".repeat(190)), "a".repeat(190)),
    ] {
        let publish = |data: &'static str| {
            drive
                .clone()
                .upload(queue(&drive, &path, 1), Body::from(data))
        };
        let first = publish("a").await.unwrap();
        let second = publish("b").await.unwrap();
        assert_eq!(verify(&drive, &first, b"a"), path);
        let placed = verify(&drive, &second, b"b");
        let parent = &path[..path.len() - path.rsplit('/').next().unwrap().len()];
        assert_eq!(renamed(placed.strip_prefix(parent).unwrap()), suffix);
    }
}

#[tokio::test]
async fn placement_no_room_and_cancellation_leave_no_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let drive = Arc::new(files::Drive::new("test", &dir.path().join("test.db")).unwrap());
    let path = full_path("x");
    let original = drive
        .clone()
        .upload(queue(&drive, &path, 1), Body::from("a"))
        .await
        .unwrap();
    let share = PathBuf::from(drive.path().unwrap());
    let private = share.parent().unwrap();
    let before = fs::read_dir(private).unwrap().count();
    let id = queue(&drive, &path, 1);
    let result = drive.clone().upload(id.clone(), Body::from("b")).await;
    assert!(
        matches!(result, Err(crate::errors::AppError::Conflict(code)) if code == storage::NAME_CONFLICT)
    );
    let failed = lookup(&drive, &id);
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["errorCode"], storage::NAME_CONFLICT);
    assert!(failed.get("placedPath").is_none());
    let id = queue(&drive, &path, 1);
    let running = drive
        .clone()
        .begin_upload(id.clone(), Body::from("c"))
        .unwrap();
    let canceled = drive.cancel(&id).unwrap();
    assert_eq!(canceled["status"], "canceled");
    assert!(canceled.get("placedPath").is_none());
    assert!(running.await.is_err());
    assert_eq!(lookup(&drive, &id), canceled);
    assert_eq!(verify(&drive, &original, b"a"), path);
    assert_eq!(
        fs::read_dir(share.join("上传").join(&path).parent().unwrap())
            .unwrap()
            .count(),
        1
    );
    assert_eq!(fs::read_dir(private).unwrap().count(), before);
}
