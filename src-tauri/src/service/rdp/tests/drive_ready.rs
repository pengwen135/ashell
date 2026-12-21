//! Private wire fixtures. No name-only readiness injection.
use super::super::Start;
use super::*;
use axum::body::to_bytes;
use futures_util::StreamExt;
use std::{fs, sync::Arc};
#[cfg(target_os = "macos")]
use std::{process::Stdio, time::Duration};
#[cfg(target_os = "macos")]
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NAME: &str = "测试.txt";

fn fixture() -> (tempfile::TempDir, Arc<Drive>) {
    let root = tempfile::tempdir().unwrap();
    let drive = Arc::new(Drive::new("isolated", &root.path().join("db")).unwrap());
    (root, drive)
}

fn channel(drive: &Drive) -> UnixStream {
    let (parent, peer) = UnixStream::pair().unwrap();
    parent.set_nonblocking(true).unwrap();
    drive.close_gate.lock().unwrap().stream = Some(parent);
    peer
}

fn record(drive: &Drive, seq: u64, op: u64) -> [u8; RECORD] {
    let mut data = [0; RECORD];
    let file = drive.storage.open(NAME).unwrap().0;
    let s = Object::read(NAME, &file).unwrap();
    for (i, x) in [
        seq, op, s.dev, s.ino, s.size, s.mtime, s.mns, s.ctime, s.cns,
    ]
    .into_iter()
    .enumerate()
    {
        data[i * 8..i * 8 + 8].copy_from_slice(&x.to_le_bytes());
    }
    data[72..].copy_from_slice(&s.leaf);
    data
}

fn list(drive: &Drive, ready: bool) -> String {
    let rows = drive.list().unwrap();
    let row = rows.iter().find(|r| r["name"] == NAME).unwrap();
    assert_eq!(row["ready"], ready);
    row["fileId"].as_str().unwrap().into()
}

fn download(id: &str) -> Start {
    Start::Download {
        file_id: id.into(),
        confirm_snapshot: false,
    }
}

fn queue(drive: &Arc<Drive>, id: &str) -> String {
    drive.start(download(id)).unwrap()["transferId"]
        .as_str()
        .unwrap()
        .into()
}

#[tokio::test]
async fn old_ids_queued_and_streaming_tasks_cannot_cross_a_reopen() {
    let (_root, d) = fixture();
    fs::write(d.storage.incoming().join(NAME), vec![5; 100_000]).unwrap();
    let mut peer = channel(&d);
    d.negotiate_close(Some(1));
    let unready = list(&d, false);
    peer.write_all(&record(&d, 1, 2)).unwrap();
    let first = list(&d, true);
    assert_ne!(unready, first);
    let queued = queue(&d, &first);
    let active = queue(&d, &first);
    let (_, body) = d.clone().begin_download(active).unwrap().await.unwrap();
    let mut stream = body.into_data_stream();
    assert_eq!(stream.next().await.unwrap().unwrap().len(), 65536);
    peer.write_all(&record(&d, 2, 1)).unwrap();
    // Deliberately preserve even the inode, length and both times.
    peer.write_all(&record(&d, 3, 2)).unwrap();
    assert!(d.clone().prepare(download(&first)).is_err());
    assert!(d.clone().begin_download(queued).is_err());
    assert!(stream.next().await.unwrap().is_err());
    let second = list(&d, true);
    assert_ne!(second, first);
    assert!(d.clone().prepare(download(&first)).is_err());
    drop(peer);
    list(&d, false);
}

#[test]
fn missing_negotiation_partial_gap_and_replay_are_fail_closed() {
    for mode in [
        "old", "unknown", "partial", "gap", "replay", "eof", "digest", "reset",
    ] {
        let (_root, d) = fixture();
        fs::write(d.storage.incoming().join(NAME), []).unwrap();
        let mut peer = channel(&d);
        let mut ready = record(&d, 1, 2);
        if mode == "digest" {
            ready[72] ^= 1;
        }
        peer.write_all(&ready).unwrap();
        list(&d, false);
        d.negotiate_close(match mode {
            "old" => None,
            "unknown" => Some(2),
            _ => Some(1),
        });
        match mode {
            "old" | "unknown" | "digest" => (),
            "eof" => drop(peer),
            "partial" => peer.write_all(&record(&d, 2, 1)[..10]).unwrap(),
            "gap" => peer.write_all(&record(&d, 3, 1)).unwrap(),
            "replay" => peer.write_all(&ready).unwrap(),
            "reset" => {
                let mut reset = [0; RECORD];
                reset[0] = 2;
                peer.write_all(&reset).unwrap();
            }
            _ => unreachable!(),
        }
        list(&d, false);
    }
}

#[test]
fn delayed_receipt_cannot_stamp_same_name_size_and_mtime() {
    let (_root, d) = fixture();
    let path = d.storage.incoming().join(NAME);
    fs::write(&path, b"one").unwrap();
    let mut peer = channel(&d);
    d.negotiate_close(Some(1));
    let old = record(&d, 1, 2);
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    fs::rename(&path, d.storage.incoming().join("held")).unwrap();
    fs::write(&path, b"two").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    peer.write_all(&old).unwrap();
    list(&d, false);
    assert!(d.list().unwrap().iter().all(|row| row["ready"] == false));
}

#[tokio::test]
async fn empty_closed_file_and_single_use_claim() {
    let (_root, d) = fixture();
    fs::write(d.storage.incoming().join(NAME), []).unwrap();
    let mut peer = channel(&d);
    d.negotiate_close(Some(1));
    peer.write_all(&record(&d, 1, 2)).unwrap();
    let id = queue(&d, &list(&d, true));
    let (len, body) = d.clone().begin_download(id.clone()).unwrap().await.unwrap();
    assert_eq!(len, 0);
    assert!(to_bytes(body, 1).await.unwrap().is_empty());
    assert!(d.clone().begin_download(id).is_err());
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires APFS and absolute ASHELL_RDP_TEST_PEER Go/cgo test binary, synthetic IRPs"]
async fn darwin_real_descriptor_and_reopen_across_processes() {
    use super::super::super::ipc;
    tokio::time::timeout(Duration::from_secs(30), async {
        let path = std::path::PathBuf::from(std::env::var_os("ASHELL_RDP_TEST_PEER").unwrap());
        assert!(path.is_absolute());
        let (_root, d) = fixture();
        let mut cmd = Command::new(path);
        cmd.env_clear()
            .arg("-test.run=^TestDriveClosePipePeer$")
            .env("ASHELL_RDP_TEST_CLOSE", "1")
            .current_dir(d.storage.shared.canonicalize().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        d.prepare_close(&mut cmd).unwrap();
        let mut child = ipc::spawn_guarded(cmd, vec![d.child_guard().unwrap()]).unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        d.negotiate_close(Some(1));
        assert_eq!(output.read_u8().await.unwrap(), 1);
        list(&d, false);
        input.write_u8(1).await.unwrap();
        assert_eq!(output.read_u8().await.unwrap(), 2);
        let old = list(&d, true);
        let queued = queue(&d, &old);
        input.write_u8(2).await.unwrap();
        assert_eq!(output.read_u8().await.unwrap(), 3);
        assert!(d.clone().begin_download(queued).is_err());
        list(&d, false);
        input.write_u8(3).await.unwrap();
        assert_eq!(output.read_u8().await.unwrap(), 4);
        let fresh = list(&d, true);
        assert_ne!(old, fresh);
        let (_, body) = d
            .clone()
            .begin_download(queue(&d, &fresh))
            .unwrap()
            .await
            .unwrap();
        assert_eq!(&to_bytes(body, 4).await.unwrap()[..], b"efgh");
        input.write_u8(4).await.unwrap();
        assert!(child.wait().await.unwrap().success());
        list(&d, false);
    })
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn closing_one_of_two_writers_or_reopening_is_not_a_receipt() {
    let (_root, d) = fixture();
    let path = d.storage.incoming().join(NAME);
    let first = File::create(&path).unwrap();
    let second = File::options().write(true).open(&path).unwrap();
    drop(first);
    list(&d, false);
    drop(second);
    list(&d, false);
    let mut peer = channel(&d);
    d.negotiate_close(Some(1));
    peer.write_all(&record(&d, 1, 2)).unwrap();
    list(&d, true);
    peer.write_all(&record(&d, 2, 1)).unwrap();
    let _writer = File::options().write(true).open(&path).unwrap();
    list(&d, false);
    drop(peer);
    list(&d, false);
}
