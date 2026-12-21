use super::*;
use std::fs;

fn directory() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    // Darwin /var may itself be a link. Resolve only the test-owned base.
    let path = temp.path().canonicalize().unwrap().join("chosen");
    fs::create_dir(&path).unwrap();
    (temp, path)
}
fn tree(path: &Path) -> Tree {
    Tree::new(Arc::new(Root::select(path).unwrap()))
}
fn open(parts: &[&str], readable: bool) -> Action {
    Action::Open {
        components: parts.iter().map(|p| p.to_string()).collect(),
        kind: "any".into(),
        readable,
    }
}
fn read(offset: u64, length: u32) -> Action {
    Action::Read { offset, length }
}
fn list(restart: bool, pattern: &str) -> Action {
    Action::List {
        restart,
        pattern: pattern.into(),
    }
}
fn run(tree: &mut Tree, id: u32, op: Action) -> Result<Value> {
    tree.operate(id, &op, &|| true)
}

#[test]
fn desktop_read_only_enumeration_stat_range_empty_and_close() {
    let (_temp, dir) = directory();
    let sub = dir.join("中文");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("a.bin"), b"abc").unwrap();
    fs::write(sub.join("empty"), []).unwrap();
    let mut t = tree(&dir);
    assert_eq!(run(&mut t, 1, open(&[], true)).unwrap()["directory"], true);
    assert_eq!(run(&mut t, 1, list(true, "*")).unwrap()["name"], "中文");
    assert_eq!(run(&mut t, 1, list(false, "*")), Err(Error::End));
    run(&mut t, 2, open(&["中文"], true)).unwrap();
    assert_eq!(run(&mut t, 2, list(true, "a.bin")).unwrap()["size"], 3);
    assert_eq!(run(&mut t, 2, list(false, "*")), Err(Error::Denied));
    let meta = run(&mut t, 3, open(&["中文", "a.bin"], true)).unwrap();
    assert_eq!(run(&mut t, 3, Action::Stat {}).unwrap(), meta);
    assert_eq!(run(&mut t, 3, read(1, 2)).unwrap(), json!({"data":"YmM="}));
    assert_eq!(run(&mut t, 3, read(3, 0)).unwrap(), json!({"data":""}));
    assert_eq!(run(&mut t, 3, read(2, 2)), Err(Error::Denied));
    assert_eq!(run(&mut t, 3, read(u64::MAX, 1)), Err(Error::Denied));
    run(&mut t, 4, open(&["中文", "empty"], true)).unwrap();
    assert_eq!(run(&mut t, 4, read(0, 0)).unwrap(), json!({"data":""}));
    run(&mut t, 3, Action::Close {}).unwrap();
    assert_eq!(run(&mut t, 3, Action::Stat {}), Err(Error::Changed));
    drop(t);
    assert_eq!(fs::read(sub.join("a.bin")).unwrap(), b"abc");
}

#[test]
fn bounded_names_and_private_namespaces() {
    for bad in [
        "",
        ".",
        "..",
        " a",
        "a ",
        "a.",
        "x/y",
        r"a\b",
        "x:y",
        r"\\host",
        "C:",
        "NUL.txt",
        "COM²",
        "globalroot",
        "Device",
        "volume{x}",
        "x\u{200d}",
        "x.lnk",
        "x.desktop",
        "x.URL",
        "x.webloc",
        ".ashell",
        "ashell-rdp-012345678901234567890123",
        ".ashell-rdp-clipboard-x",
        "ashell-helper-test",
        "rdp-leases",
        ".ashell-save-temp",
    ] {
        assert!(!safe(bad), "{bad}");
    }
    assert!(valid(&[]));
    assert!(!valid(&vec!["x".into(); 33]));
    assert!(!valid(&vec!["x".repeat(200); 11]));
    assert!(!valid(&vec!["字".repeat(65); 23]));
}

#[test]
fn aliases_links_and_special_entries_cannot_be_listed_or_read() {
    let (_temp, dir) = directory();
    let outside = dir.parent().unwrap().join("outside");
    fs::write(&outside, b"outside").unwrap();
    fs::hard_link(&outside, dir.join("second")).unwrap();
    fs::create_dir(dir.join(".ashell")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.parent().unwrap(), dir.join("parent")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(dir.join("socket")).unwrap();
        assert!(Root::select(&dir.join("parent")).is_err());
    }
    let mut t = tree(&dir);
    for parts in [
        &["second"][..],
        &["..", "outside"],
        &["link"],
        &["parent", "outside"],
        &["socket"],
        &[".ashell"],
    ] {
        assert!(run(&mut t, 1, open(parts, true)).is_err());
    }
    run(&mut t, 2, open(&[], true)).unwrap();
    assert_eq!(run(&mut t, 2, list(true, "*")), Err(Error::End));
    assert_eq!(fs::read(&outside).unwrap(), b"outside");
}

#[test]
fn change_between_io_and_delivery_strips_data_and_retires_handle() {
    let (_temp, dir) = directory();
    let path = dir.join("item");
    fs::write(&path, b"old").unwrap();
    let mut t = tree(&dir);
    run(&mut t, 1, open(&["item"], true)).unwrap();
    let q = Request {
        epoch: 3,
        id: 5,
        handle: 1,
        action: read(0, 3),
    };
    let v = t.answer(&q, || true);
    assert_eq!(v["payload"]["data"], "b2xk");
    fs::write(&path, b"different").unwrap();
    assert_eq!(
        t.recheck(v)["payload"],
        json!({"status":"changed","epoch":3,"requestId":5,"op":"read","handle":1})
    );
    assert!(!t.handles.contains_key(&1));
    assert_eq!(fs::read(&path).unwrap(), b"different");
}

#[cfg(unix)]
#[test]
fn replaced_ancestor_and_equal_length_same_time_replacement_are_fenced() {
    let (_temp, dir) = directory();
    let path = dir.join("item");
    fs::write(&path, b"old").unwrap();
    let stamp = fs::metadata(&path).unwrap().modified().unwrap();
    let mut t = tree(&dir);
    run(&mut t, 1, open(&["item"], true)).unwrap();
    fs::rename(&path, dir.join("original")).unwrap();
    fs::write(&path, b"new").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    assert_eq!(run(&mut t, 1, read(0, 3)), Err(Error::Changed));
    fs::rename(&dir, dir.with_file_name("moved")).unwrap();
    fs::create_dir(&dir).unwrap();
    assert!(t.root.verify().is_err());
    assert!(run(&mut t, 2, open(&[], true)).is_err());
}

#[cfg(windows)]
#[test]
fn windows_pins_block_replacement_and_reject_noncanonical_spelling() {
    let (_temp, dir) = directory();
    let path = dir.join("Item");
    fs::write(&path, b"old").unwrap();
    let mut t = tree(&dir);
    run(&mut t, 1, open(&["Item"], true)).unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_BACKUP_SEMANTICS};
    for name in [&path, &dir] {
        let err = File::options()
            .read(true)
            .access_mode(DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(name)
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(32)); // ERROR_SHARING_VIOLATION
    }
    assert!(fs::rename(&path, dir.join("moved")).is_err());
    assert!(fs::rename(&dir, dir.with_file_name("moved")).is_err());
    assert!(run(&mut t, 2, open(&["item"], true)).is_err());
    assert!(run(&mut t, 2, open(&["Item:stream"], true)).is_err());

    // POSIX replacement can unlink a *destination* even if an open
    // handle denies DELETE. Always exercise the replacement check, also
    // on systems that require delete sharing for the destination.
    let replacement = dir.join("replacement");
    fs::write(&replacement, b"new").unwrap();
    if let Err(e) = fs::rename(&replacement, &path) {
        assert!(matches!(e.raw_os_error(), Some(5 | 32)));
        t.handles.get_mut(&1).unwrap().chain[0].file = File::open(&path).unwrap();
        fs::rename(&path, dir.join("moved")).unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert_eq!(fs::read(dir.join("moved")).unwrap(), b"old");
    }
    assert_eq!(fs::read(&path).unwrap(), b"new");
    assert_eq!(run(&mut t, 1, read(0, 3)), Err(Error::Changed));
}

#[test]
fn attribute_only_cancel_and_separate_budgets() {
    let (_temp, dir) = directory();
    fs::write(dir.join("file"), vec![42u8; 65537]).unwrap();
    let mut t = tree(&dir);
    run(&mut t, 1, open(&["file"], false)).unwrap();
    assert_eq!(run(&mut t, 1, read(0, 1)), Err(Error::Denied));
    run(&mut t, 2, open(&["file"], true)).unwrap();
    assert_eq!(t.operate(2, &read(0, 1), &|| false), Err(Error::Denied));
    assert_eq!(run(&mut t, 2, read(0, 65537)), Err(Error::Limit));
    t.bytes = BYTES;
    assert_eq!(run(&mut t, 2, read(0, 1)), Err(Error::Limit));
    run(&mut t, 3, open(&[], true)).unwrap();
    t.remaining = 0;
    assert_eq!(run(&mut t, 3, list(true, "*")), Err(Error::Limit));
    for id in 4..=HANDLES as u32 {
        run(&mut t, id, open(&[], false)).unwrap();
    }
    assert_eq!(run(&mut t, 129, open(&[], false)), Err(Error::Limit));
    let mut other = tree(&dir);
    assert_eq!(run(&mut other, 2, read(0, 1)), Err(Error::Changed));
    run(&mut other, 2, open(&["file"], true)).unwrap();
    assert_eq!(run(&mut other, 2, read(0, 1)).unwrap()["data"], "Kg==");
}
