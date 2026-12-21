//! macOS only. All disk operations stay inside fresh test roots and the
//! fixture's own lease. Fixture::add simulates ready, never a real close.
use super::super::platform::macos::{local_failure, same_volume, volume_supported};
use super::*;
use std::os::{
    fd::AsRawFd,
    unix::fs::{MetadataExt, PermissionsExt},
};

fn lease(f: &Fixture) -> &Path {
    f.incoming.parent().unwrap().parent().unwrap()
}

fn no_staging(f: &Fixture) {
    for item in fs::read_dir(lease(f)).unwrap() {
        let name = item.unwrap().file_name();
        assert!(!name.to_string_lossy().starts_with(".ashell-save-"));
    }
    f.empty();
}

#[test]
fn volume_and_unknown_results_fail_closed() {
    let local = libc::MNT_LOCAL as u32;
    let apfs = c"apfs"
        .to_bytes_with_nul()
        .iter()
        .map(|&v| v as libc::c_char)
        .collect::<Vec<_>>();
    assert!(volume_supported(&apfs, local));
    assert!(!volume_supported(&apfs, 0));
    assert!(!volume_supported(&apfs, local | libc::MNT_RDONLY as u32));
    assert!(!volume_supported(
        &apfs,
        local | libc::MNT_IGNORE_OWNERSHIP as u32
    ));
    assert!(!volume_supported(&[104, 102, 115, 0], local));
    assert_eq!(same_volume(1, 2), Err(UNSAFE));
    assert_eq!(same_volume(2, 2), Ok(()));
    for e in [
        libc::ENOTSUP,
        libc::EOPNOTSUPP,
        libc::ENOSYS,
        libc::EXDEV,
        libc::EINVAL,
    ] {
        assert_eq!(local_failure(e), UNSAFE);
        assert_eq!(super::super::platform::publication_failure(e), UNSAFE);
    }
    assert_eq!(local_failure(libc::EEXIST), CHANGED);
    // Errors during private preflight have not touched the selected file.
    for e in [libc::EINTR, libc::EIO, libc::ENOSPC, libc::EDQUOT, 0] {
        assert_eq!(local_failure(e), IO);
    }
}

#[tokio::test]
async fn writing_and_listing_alone_never_authorize_an_ordinary_file() {
    let f = Fixture::new();
    fs::write(f.incoming.join("pending"), b"synthetic").unwrap();
    use super::super::super::ipc;
    for (kind, payload) in [
        ("ready", json!({"width":200,"height":200,"driveClose":1})),
        ("fileReady", json!({"name":"pending"})),
    ] {
        f.session()
            .receive(ipc::Packet::Event(ipc::Event {
                kind: kind.into(),
                payload,
            }))
            .await
            .unwrap();
    }
    for _ in 0..2 {
        let listing = f.drive().list().unwrap();
        assert_eq!(listing[0]["ready"], false);
        assert_eq!(f.choose("pending", "copy"), Err(CHANGED));
    }
    assert!(f.drive().tasks().is_empty());
    assert!(f.session().lock().saves.0.is_empty());
    no_staging(&f);
}

#[tokio::test]
async fn simulated_reopen_between_read_and_commit_is_changed_not_canceled() {
    let f = Fixture::new();
    f.add("file", b"unchanged");
    let job = f.job().await;
    let transfer = job.transfer.clone();
    let result = job.run(|event| {
        if event["stage"] == "committing" {
            // Test-only generation switch. Leave even the inode unchanged.
            f.drive().mark_ready("file");
        }
        Ok(())
    });
    assert_eq!(result, Err(CHANGED));
    assert_eq!(f.task(&transfer)["errorCode"], "RDP_SNAPSHOT_CHANGED");
    no_staging(&f);
}

#[tokio::test]
async fn only_bytes_from_a_simulated_ready_file_reach_the_clone() {
    let f = Fixture::new();
    let data = vec![17; 150_003];
    let path = f.incoming.join("file");
    fs::write(&path, &data).unwrap();
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    // SAFETY: synthetic attribute on the disposable input file only.
    let attribute = c"org.ashell.fixture";
    let value = b"external";
    assert_eq!(
        unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                attribute.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        },
        0
    );
    drop(file);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    f.drive().mark_ready("file"); // deliberately simulated, no watcher
    f.drive().list().unwrap();
    let job = f.job().await;
    let transfer = job.transfer.clone();
    let source = fs::metadata(&path).unwrap();
    let mut chunks = Vec::new();
    let outcome = job
        .run_with(
            |_| Ok(()),
            |stage, chunk| {
                let s = stage.metadata()?;
                assert_eq!(s.nlink(), 0);
                assert_ne!((s.dev(), s.ino()), (source.dev(), source.ino()));
                assert_eq!(s.mode() & 0o7777, 0o600);
                no_staging(&f);
                chunks.push(chunk.len());
                stage.write_all(chunk)
            },
        )
        .unwrap();
    assert_eq!(chunks, [65536, 65536, 18931]);
    assert_eq!(
        outcome,
        json!({"status":"saved","transferId":transfer,"bytesDone":data.len()})
    );
    let dest = f.out.join("result");
    assert_eq!(fs::read(&dest).unwrap(), data);
    let output = fs::File::open(dest).unwrap();
    assert_eq!(output.metadata().unwrap().mode() & 0o7777, 0o600);
    // SAFETY: zero-length query on the new fixture destination.
    assert_eq!(
        unsafe {
            libc::fgetxattr(
                output.as_raw_fd(),
                attribute.as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ENOATTR)
    );
}

#[tokio::test]
async fn lease_and_redirected_subtree_are_not_durable_destinations() {
    let f = Fixture::new();
    f.add("file", b"private");
    for parent in [lease(&f), f.incoming.as_path()] {
        let path = parent.join("must-not-publish");
        let pending = reserve(&f.control, &f.window, "file", "Save as…").unwrap();
        let id = pending
            .selected(&f.window, Destination::select(path.clone()).unwrap())
            .unwrap();
        let (transfer, total) = f.post("file").await;
        let job = f.take(&id, &transfer, total).unwrap();
        assert_eq!(
            job.run(|_| panic!("copy started inside lease")),
            Err(UNSAFE)
        );
        assert!(!path.exists());
        no_staging(&f);
    }
}

#[tokio::test]
async fn occupied_after_last_inspection_is_never_replaced_or_unlinked() {
    let f = Fixture::new();
    f.add("file", b"staged");
    let job = f.job().await;
    let _source = job.reader.open().unwrap();
    let mut stage = job.destination.create(&job.reader, job.total).unwrap();
    stage.file().write_all(b"staged").unwrap();
    stage.file().sync_all().unwrap();
    let path = f.out.join("result");
    let result = stage.publish(&job.destination, || {
        fs::File::create_new(&path)
            .unwrap()
            .write_all(b"winner")
            .unwrap();
        Ok(())
    });
    assert_eq!(result, Err(CHANGED));
    stage.discard().unwrap();
    drop(stage);
    assert_eq!(fs::read(&path).unwrap(), b"winner");
    assert_eq!(fs::read_dir(&f.out).unwrap().count(), 1);
}

#[tokio::test]
async fn reject_unsafe_lease_unexpected_attributes_and_short_write() {
    let f = Fixture::new();
    f.add("file", b"payload");
    let job = f.job().await;
    // Restrict permissions further instead of granting any new permissions.
    fs::set_permissions(lease(&f), fs::Permissions::from_mode(0o500)).unwrap();
    let result = job.run(|_| Ok(()));
    fs::set_permissions(lease(&f), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(result, Err(UNSAFE));
    no_staging(&f);
    let failed = f.job().await.run_with(
        |_| Ok(()),
        |file, chunk| {
            file.write_all(chunk)?;
            // SAFETY: only the held anonymous staging file is modified.
            let rc = unsafe {
                libc::fsetxattr(
                    file.as_raw_fd(),
                    c"org.ashell.unexpected".as_ptr(),
                    b"x".as_ptr().cast(),
                    1,
                    0,
                    0,
                )
            };
            assert_eq!(rc, 0);
            Ok(())
        },
    );
    assert_eq!(failed, Err(UNSAFE));
    no_staging(&f);
    assert_eq!(f.job().await.run_with(|_| Ok(()), |_, _| Ok(())), Err(IO));
    no_staging(&f);
    assert_eq!(
        f.job().await.run_with(
            |_| Ok(()),
            |_, _| Err(std::io::Error::from_raw_os_error(libc::ENOSPC))
        ),
        Err(IO)
    );
    no_staging(&f);
}

#[tokio::test]
async fn source_mutation_during_copy_never_publishes() {
    let f = Fixture::new();
    f.add("file", b"original");
    let result = f.job().await.run(|event| {
        if event["stage"] == "committing" {
            let path = f.incoming.join("file");
            fs::rename(&path, f.incoming.join("held")).unwrap();
            fs::write(path, b"modified").unwrap();
        }
        Ok(())
    });
    assert_eq!(result, Err(CHANGED));
    no_staging(&f);
}

#[tokio::test]
async fn post_clone_sync_and_metadata_errors_preserve_the_download() {
    for mode in ["sync", "missing", "replacement"] {
        let f = Fixture::new();
        f.add("file", b"copy");
        let job = f.job().await;
        let transfer = job.transfer.clone();
        let _source = job.reader.open().unwrap();
        let mut stage = job.destination.create(&job.reader, job.total).unwrap();
        stage.file().write_all(b"copy").unwrap();
        stage.file().sync_all().unwrap();
        job.reader.progress(job.total).unwrap();
        let path = f.out.join("result");
        let held = f.out.join("held");
        let result = stage.publish_with_sync(
            &job.destination,
            || job.commit(),
            |_| {
                assert_eq!(fs::read(&path).unwrap(), b"copy");
                if mode == "sync" {
                    return Err(IO);
                }
                fs::rename(&path, &held).unwrap();
                if mode == "replacement" {
                    fs::File::create_new(&path)
                        .unwrap()
                        .write_all(b"keep this")
                        .unwrap();
                }
                Ok(())
            },
        );
        drop(stage);
        assert_eq!(job.finish(result), Err(UNCONFIRMED));
        f.unconfirmed(&transfer, 4);
        assert_eq!(
            fs::read(if mode == "sync" { &path } else { &held }).unwrap(),
            b"copy"
        );
        if mode == "replacement" {
            assert_eq!(fs::read(&path).unwrap(), b"keep this");
        }
    }
}

#[tokio::test]
async fn last_instant_parent_move_cannot_redirect_the_clone_or_report_success() {
    let f = Fixture::new();
    f.add("file", b"copy");
    let job = f.job().await;
    let _source = job.reader.open().unwrap();
    let mut stage = job.destination.create(&job.reader, job.total).unwrap();
    stage.file().write_all(b"copy").unwrap();
    stage.file().sync_all().unwrap();
    let moved = f.out.with_file_name("previous");
    let transfer = job.transfer.clone();
    job.reader.progress(job.total).unwrap();
    let result = stage.publish(&job.destination, || {
        job.commit()?;
        // Move only our test output directory, at the commit boundary.
        fs::rename(&f.out, &moved).unwrap();
        fs::create_dir(&f.out).unwrap();
        fs::write(f.out.join("result"), b"keep").unwrap();
        Ok(())
    });
    assert_eq!(result, Err(UNCONFIRMED));
    drop(stage);
    assert_eq!(job.finish(result), Err(UNCONFIRMED));
    f.unconfirmed(&transfer, 4);
    // The syscall addressed the pinned directory. Once that path is lost,
    // neither directory may be cleaned up on the user's behalf.
    assert_eq!(fs::read(moved.join("result")).unwrap(), b"copy");
    assert_eq!(fs::read(f.out.join("result")).unwrap(), b"keep");
}

#[tokio::test]
async fn simulated_close_and_mid_copy_revocation_release_private_fd() {
    let f = Fixture::new();
    f.add("file", &vec![7; 131_072]);
    let job = f.job().await;
    let transfer = job.transfer.clone();
    let mut writes = 0;
    let result = job.run_with(
        |_| Ok(()),
        |file, bytes| {
            writes += 1;
            file.write_all(bytes)?;
            f.drive().revoke();
            Ok(())
        },
    );
    assert_eq!(writes, 1);
    assert_eq!(result, Err(CANCELED));
    assert_eq!(f.task(&transfer)["status"], "canceled");
    no_staging(&f);
}
