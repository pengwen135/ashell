use super::*;
use std::{cell::Cell, fs};

fn setup() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap().join("selected");
    fs::create_dir_all(dir.join("目录")).unwrap();
    (temp, dir)
}
fn enabled_tree(path: &Path) -> Tree {
    let mut root = Root::select(path).unwrap();
    root.creates = true;
    let mut t = Tree::new(Arc::new(root));
    #[cfg(target_os = "macos")]
    {
        t.scratch = Some(Scratch::new(&path.with_file_name("isolated.db"), &t.root).unwrap());
    }
    t.writes.file = 256 << 20;
    t.writes.remaining = 1 << 30;
    t.writes.count = 512;
    t
}
fn create(path: &str, allocation: u64) -> Action {
    Action::Create {
        components: path.split('/').map(str::to_string).collect(),
        allocation,
    }
}
fn chunk(offset: u64, data: &[u8]) -> Action {
    Action::Write {
        offset,
        data: STANDARD.encode(data),
    }
}
fn send(t: &mut Tree, h: u32, action: Action) -> Result<Value> {
    t.operate(h, &action, &|| true)
}
fn empty(dir: &Path) {
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
}

#[test]
fn new_file_empty_chunked_and_read_after_finish() {
    let (_temp, dir) = setup();
    let child = dir.join("目录");
    let mut t = enabled_tree(&dir);
    send(&mut t, 1, create("empty", 0)).unwrap();
    assert!(!dir.join("empty").exists());
    send(&mut t, 1, Action::Finish { size: 0 }).unwrap();
    assert_eq!(fs::metadata(dir.join("empty")).unwrap().len(), 0);
    send(&mut t, 2, create("目录/a", 65537)).unwrap();
    send(&mut t, 2, chunk(0, &vec![11; 65536])).unwrap();
    send(&mut t, 2, Action::Expect { size: 65537 }).unwrap();
    send(&mut t, 2, chunk(65536, b"Z")).unwrap();
    assert!(!child.join("a").exists());
    assert_eq!(send(&mut t, 2, Action::Stat {}).unwrap()["size"], 65537);
    send(&mut t, 2, Action::Finish { size: 65537 }).unwrap();
    assert_eq!(
        send(&mut t, 2, Action::Finish { size: 65537 }),
        Err(Error::Changed)
    );
    drop(t);
    let mut read = Tree::new(Arc::new(Root::select(&dir).unwrap()));
    send(
        &mut read,
        3,
        Action::Open {
            components: vec!["目录".into(), "a".into()],
            kind: "file".into(),
            readable: true,
        },
    )
    .unwrap();
    assert_eq!(
        send(
            &mut read,
            3,
            Action::Read {
                offset: 65536,
                length: 1
            }
        )
        .unwrap()["data"],
        "Wg=="
    );
    assert_eq!(fs::read_dir(child).unwrap().count(), 1);
}

#[test]
fn read_only_missing_parents_and_unsafe_entries() {
    let (_temp, dir) = setup();
    let mut read = Tree::new(Arc::new(Root::select(&dir).unwrap()));
    assert_eq!(send(&mut read, 1, create("file", 0)), Err(Error::Denied));
    let mut t = enabled_tree(&dir);
    for path in [
        "../escape",
        "x:y",
        "CON",
        "x.lnk",
        "a\\b",
        "missing/child",
        ".ssh/key",
        "desktop.ini",
        "autorun.inf",
        "dir/",
        "/abs",
        "a.",
    ] {
        assert!(send(&mut t, 2, create(path, 0)).is_err());
    }
    assert!(!dir.join("missing").exists());
    fs::write(dir.join("existing"), b"old").unwrap();
    fs::hard_link(dir.join("existing"), dir.join("hard")).unwrap();
    assert!(send(&mut t, 3, create("hard", 1)).is_err());
    assert_eq!(fs::read(dir.join("existing")).unwrap(), b"old");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("目录"), dir.join("alias")).unwrap();
        assert!(send(&mut t, 4, create("alias/bad", 0)).is_err());
    }
    empty(&dir.join("目录"));
}

#[test]
fn two_leases_one_leaf_no_clobber_even_after_last_chunk() {
    let (_temp, dir) = setup();
    let mut a = enabled_tree(&dir);
    let mut b = enabled_tree(&dir);
    for t in [&mut a, &mut b] {
        send(t, 1, create("same", 1)).unwrap();
    }
    send(&mut a, 1, chunk(0, b"a")).unwrap();
    send(&mut b, 1, chunk(0, b"b")).unwrap();
    send(&mut a, 1, Action::Finish { size: 1 }).unwrap();
    assert_eq!(
        send(&mut b, 1, Action::Finish { size: 1 }),
        Err(Error::Conflict)
    );
    assert_eq!(send(&mut b, 2, create("same", 0)), Err(Error::Conflict));
    assert_eq!(fs::read(dir.join("same")).unwrap(), b"a");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    assert_eq!(publication(save::UNCONFIRMED), Error::Unconfirmed);
    assert_eq!(publication(save::IO), Error::Io);
}

#[test]
fn collision_after_vacancy_check_leaves_the_racing_original() {
    let (_temp, dir) = setup();
    let path = dir.join("目录").join("race");
    let mut t = enabled_tree(&dir);
    send(&mut t, 1, create("目录/race", 1)).unwrap();
    send(&mut t, 1, chunk(0, b"r")).unwrap();
    let calls = Cell::new(0);
    let result = t.operate(1, &Action::Finish { size: 1 }, &|| {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            let mut original = File::create_new(&path).unwrap();
            original.write_all(b"local").unwrap();
        }
        true
    });
    assert_eq!(result, Err(Error::Conflict));
    assert_eq!(calls.get(), 2);
    assert_eq!(fs::read(&path).unwrap(), b"local");
    assert_eq!(fs::read_dir(dir.join("目录")).unwrap().count(), 1);
}

#[test]
fn stage_length_mismatch_cannot_be_reported_as_published() {
    let (_temp, dir) = setup();
    let mut t = enabled_tree(&dir);
    send(&mut t, 1, create("目录/bad", 1)).unwrap();
    send(&mut t, 1, chunk(0, b"x")).unwrap();
    // Corrupt only the private test stage, after the acknowledged chunk.
    t.writes
        .pending
        .get_mut(&1)
        .unwrap()
        .stage
        .file()
        .write_all(b"!")
        .unwrap();
    assert_eq!(send(&mut t, 1, Action::Finish { size: 1 }), Err(Error::Io));
    empty(&dir.join("目录"));
}

#[test]
fn partial_failure_and_quota_poison_close_and_reclaim_staging() {
    let (_temp, dir) = setup();
    let mut t = enabled_tree(&dir);
    for bad in [
        chunk(2, b"x"),
        chunk(1, b"xy"),
        Action::Finish { size: 1 },
        Action::Expect { size: 1 },
        Action::Write {
            offset: 1,
            data: "YQ".into(),
        },
        Action::Close {},
    ] {
        send(&mut t, 1, create("目录/x", 2)).unwrap();
        send(&mut t, 1, chunk(0, b"a")).unwrap();
        assert!(send(&mut t, 1, bad).is_err());
        assert_eq!(
            send(&mut t, 1, Action::Finish { size: 1 }),
            Err(Error::Changed)
        );
        empty(&dir.join("目录"));
    }
    t.writes.file = 2;
    t.writes.remaining = 1;
    assert_eq!(send(&mut t, 2, create("目录/x", 3)), Err(Error::Limit));
    send(&mut t, 3, create("目录/x", 0)).unwrap();
    send(&mut t, 3, chunk(0, b"z")).unwrap();
    assert_eq!(send(&mut t, 3, chunk(1, b"q")), Err(Error::Limit));
    t.writes.count = 0;
    assert_eq!(send(&mut t, 4, create("目录/y", 0)), Err(Error::Limit));
    empty(&dir.join("目录"));
}

#[test]
fn revoke_at_publication_idle_expiry_abort_and_disconnect() {
    let (_temp, dir) = setup();
    let mut t = enabled_tree(&dir);
    send(&mut t, 1, create("目录/x", 1)).unwrap();
    send(&mut t, 1, chunk(0, b"z")).unwrap();
    let calls = Cell::new(0);
    assert_eq!(
        t.operate(1, &Action::Finish { size: 1 }, &|| {
            calls.set(calls.get() + 1);
            calls.get() == 1
        }),
        Err(Error::Denied)
    );
    assert_eq!(calls.get(), 2);
    send(&mut t, 2, create("目录/y", 0)).unwrap();
    send(&mut t, 3, create("目录/z", 0)).unwrap();
    assert_eq!(send(&mut t, 4, create("目录/extra", 0)), Err(Error::Limit));
    t.writes.pending.get_mut(&2).unwrap().idle = Instant::now();
    t.expire();
    assert_eq!(
        send(&mut t, 2, Action::Finish { size: 0 }),
        Err(Error::Changed)
    );
    send(&mut t, 3, Action::Abort {}).unwrap();
    empty(&dir.join("目录"));
    send(&mut t, 5, create("目录/left", 0)).unwrap();
    drop(t);
    empty(&dir.join("目录"));
}

#[test]
fn parent_substitution_cannot_redirect_publication() {
    let (_temp, dir) = setup();
    let mut t = enabled_tree(&dir);
    send(&mut t, 1, create("目录/x", 0)).unwrap();
    let moved = fs::rename(dir.join("目录"), dir.join("moved"));
    #[cfg(windows)]
    if let Err(ref err) = moved {
        assert!(matches!(err.raw_os_error(), Some(5 | 32)));
        send(&mut t, 1, Action::Abort {}).unwrap();
        empty(&dir.join("目录"));
        return;
    }
    moved.unwrap();
    fs::create_dir(dir.join("目录")).unwrap();
    assert!(send(&mut t, 1, Action::Finish { size: 0 }).is_err());
    empty(&dir.join("目录"));
    empty(&dir.join("moved"));
}

#[test]
fn rounded_allocation_cannot_confirm_a_prefix_or_truncation() {
    let (_temp, dir) = setup();
    let mut t = enabled_tree(&dir);
    for bad in [
        Action::Finish { size: 1 },
        Action::Expect { size: 0 },
        Action::Allocate { size: 0 },
    ] {
        send(&mut t, 1, create("x", 0)).unwrap();
        send(&mut t, 1, Action::Allocate { size: 4096 }).unwrap();
        send(&mut t, 1, chunk(0, b"x")).unwrap();
        assert!(send(&mut t, 1, bad).is_err());
        assert!(!dir.join("x").exists());
    }
    send(&mut t, 2, create("x", 0)).unwrap();
    send(&mut t, 2, Action::Allocate { size: 4096 }).unwrap();
    send(&mut t, 2, Action::Expect { size: 1 }).unwrap();
    send(&mut t, 2, chunk(0, b"x")).unwrap();
    send(&mut t, 2, Action::Finish { size: 1 }).unwrap();
    assert_eq!(fs::read(dir.join("x")).unwrap(), b"x");
}

#[test]
fn held_parent_mismatch_retires_writer_before_next_chunk() {
    let (_temp, dir) = setup();
    let mut t = enabled_tree(&dir);
    send(&mut t, 1, create("目录/partial", 2)).unwrap();
    send(&mut t, 1, chunk(0, b"a")).unwrap();
    // A real, different directory handle must fail even where the open
    // staging file prevents physically renaming its parent.
    let other = t.root.leaf().file.try_clone().unwrap();
    t.writes.pending.get_mut(&1).unwrap().chain[0].file = other;
    assert_eq!(send(&mut t, 1, chunk(1, b"b")), Err(Error::Changed));
    assert_eq!(
        send(&mut t, 1, Action::Finish { size: 2 }),
        Err(Error::Changed)
    );
    empty(&dir.join("目录"));
}
