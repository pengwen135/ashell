//! Worker fixtures use only a private real directory and an in-memory board.
//! Simulated conditional publication does not establish Finder support.
use super::*;
use std::{
    cell::Cell,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    rc::Rc,
};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        // Resolve only the directory we created (Darwin TMPDIR may use /var).
        let root = temp.path().canonicalize().unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        Self { _temp: temp, root }
    }
    fn board(&self, paths: Vec<PathBuf>) -> Mock {
        Mock {
            parent: self.root.clone(),
            paths,
            version: Rc::new(Cell::new(1)),
            expected: 1,
            reads: Cell::new(0),
            published: Vec::new(),
            lose_after: false,
        }
    }
}
struct Mock {
    parent: PathBuf,
    paths: Vec<PathBuf>,
    version: Rc<Cell<usize>>,
    expected: usize,
    reads: Cell<usize>,
    published: Vec<PathBuf>,
    lose_after: bool,
}
impl Board for Mock {
    fn check(&self) -> Result<()> {
        (self.version.get() == self.expected)
            .then_some(())
            .ok_or(CHANGED)
    }
    fn selection(&self) -> Result<Option<Vec<PathBuf>>> {
        self.reads.set(self.reads.get() + 1);
        Ok(Some(self.paths.clone()))
    }
    fn private_parent(&self) -> Result<PathBuf> {
        Ok(self.parent.clone())
    }
    fn publish_copy(&mut self, files: &[PathBuf], guard: &dyn Fn() -> Result<()>) -> Result<()> {
        guard()?;
        self.check()?;
        self.published = files.to_vec();
        self.expected += 1;
        self.version
            .set(self.expected + usize::from(self.lose_after));
        Ok(())
    }
}
fn items() -> Vec<Item> {
    vec![
        Item {
            name: "空.txt".into(),
            size: 0,
            kind: super::super::worker::ItemKind::File,
        },
        Item {
            name: "x".into(),
            size: 3,
            kind: super::super::worker::ItemKind::File,
        },
    ]
}

#[test]
fn no_selection_before_authorization_and_no_read_after_replacement() {
    let f = Fixture::new();
    let a = f.root.join("空.txt");
    let b = f.root.join("x");
    fs::write(&a, []).unwrap();
    fs::write(&b, [1, 2, 3]).unwrap();
    let mut cb = Clipboard::new(f.board(vec![a, b.clone()]));
    assert_eq!(cb.select(&|| Err(CHANGED)), Err(CHANGED));
    assert_eq!(cb.board.reads.get(), 0);
    assert_eq!(cb.select(&|| Ok(())).unwrap(), Some(items()));
    assert_eq!(cb.read(1, 1, 2), Ok(vec![2, 3]));
    assert!(cb.read(1, u64::MAX, 1).is_err());
    assert!(cb.read(1, 1, 3).is_err());
    assert!(cb.read(0, 0, 1).is_err());
    assert!(cb.stage(&items()).is_err());
    fs::rename(&b, f.root.join("old")).unwrap();
    fs::write(&b, [9, 8, 7]).unwrap();
    assert_eq!(cb.read(1, 0, 3), Err(CHANGED));
    assert_eq!(cb.verify_sources(), Err(CHANGED));
}

#[test]
fn whole_batch_rejects_repeated_objects_links_and_special_entries() {
    let f = Fixture::new();
    let path = f.root.join("x");
    let link = f.root.join("link");
    let fifo = f.root.join("fifo");
    fs::write(&path, [1]).unwrap();
    symlink(&path, &link).unwrap();
    let raw = CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
    for other in [
        link,
        fifo,
        f.root.clone(),
        path.clone(),
        f.root.join("./x"),
        f.root.join("missing"),
    ] {
        let mut cb = Clipboard::new(f.board(vec![path.clone(), other]));
        assert!(cb.select(&|| Ok(())).is_err());
        assert!(cb.sources.is_empty());
    }
    let dir = f.root.join("sub");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("x"), [2]).unwrap();
    let mut cb = Clipboard::new(f.board(vec![path.clone(), dir.join("x")]));
    assert!(cb.select(&|| Ok(())).is_err());
    fs::hard_link(&path, f.root.join("other")).unwrap();
    assert!(Source::open(&path).is_err());
}

#[test]
fn changing_board_or_ancestor_interrupts_live_offer() {
    let f = Fixture::new();
    let dir = f.root.join("sub");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("file");
    fs::write(&path, [1]).unwrap();
    let mut cb = Clipboard::new(f.board(vec![path.clone()]));
    cb.select(&|| Ok(())).unwrap();
    cb.board.version.set(2);
    assert_eq!(cb.read(0, 0, 1), Err(CHANGED));
    let mut cb = Clipboard::new(f.board(vec![path]));
    cb.select(&|| Ok(())).unwrap();
    let other = f.root.join("other");
    fs::rename(&dir, &other).unwrap();
    symlink(other, dir).unwrap();
    assert_eq!(cb.read(0, 0, 1), Err(CHANGED));
}

#[test]
fn copy_only_after_zero_probe_and_verified_chunks_no_loop_or_late_clear() {
    let f = Fixture::new();
    let mut cb = Clipboard::new(f.board(vec![]));
    cb.stage(&items()).unwrap();
    assert!(cb.write(1, 0, &[1]).is_err());
    cb.write(0, 0, &[]).unwrap();
    cb.write(1, 0, &[1]).unwrap();
    assert!(cb.write(1, 0, &[2]).is_err());
    assert!(cb.write(1, 1, &[2, 3, 4]).is_err());
    assert!(cb.publish(&|| Ok(())).is_err());
    assert!(cb.board.published.is_empty());
    cb.write(1, 1, &[2, 3]).unwrap();
    cb.publish(&|| Ok(())).unwrap();
    assert!(cb.publish(&|| Ok(())).is_err());
    let published = cb.board.published.clone();
    assert_eq!(fs::read(&published[0]).unwrap(), Vec::<u8>::new());
    assert_eq!(fs::read(&published[1]).unwrap(), [1, 2, 3]);
    assert!(Source::open(&published[1]).is_err());
    let version = cb.board.version.clone();
    version.set(99);
    assert_eq!(cb.check(), Err(CHANGED));
    drop(cb);
    assert_eq!(version.get(), 99);
    assert!(!published[0].parent().unwrap().exists());
}

#[test]
fn expired_or_replaced_after_readback_cannot_claim_ownership() {
    let f = Fixture::new();
    for mode in 0..3 {
        let mut cb = Clipboard::new(f.board(vec![]));
        cb.stage(&items()).unwrap();
        cb.write(0, 0, &[]).unwrap();
        cb.write(1, 0, &[1, 2, 3]).unwrap();
        let version = cb.board.version.clone();
        cb.board.lose_after = mode == 2;
        let n = Cell::new(0);
        let result = cb.publish(&|| {
            n.set(n.get() + 1);
            if n.get() == 3 {
                if mode == 0 {
                    return Err("expired");
                }
                if mode == 1 {
                    version.set(5);
                }
            }
            Ok(())
        });
        assert!(result.is_err());
        if mode != 2 {
            assert!(cb.board.published.is_empty());
        }
        drop(cb);
        assert_eq!(fs::read_dir(&f.root).unwrap().count(), 0);
    }
}

#[test]
fn cleanup_never_follows_a_replacement_or_recurses_into_unknown_entries() {
    let f = Fixture::new();
    let mut cb = Clipboard::new(f.board(vec![]));
    cb.stage(&items()).unwrap();
    cb.write(0, 0, &[]).unwrap();
    cb.write(1, 0, &[1, 2, 3]).unwrap();
    let folder = fs::read_dir(&f.root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let foreign = folder.join("foreign");
    fs::create_dir(&foreign).unwrap();
    fs::write(foreign.join("leave"), [4]).unwrap();
    fs::remove_file(folder.join("x")).unwrap();
    fs::write(folder.join("x"), [4, 5, 6]).unwrap();
    assert!(cb.publish(&|| Ok(())).is_err());
    drop(cb);
    assert_eq!(fs::read(folder.join("x")).unwrap(), [4, 5, 6]);
    assert_eq!(fs::read(foreign.join("leave")).unwrap(), [4]);
    assert!(!folder.join("空.txt").exists());
}

#[test]
fn partial_or_modified_staging_is_not_publishable() {
    let f = Fixture::new();
    let mut cb = Clipboard::new(f.board(vec![]));
    let excessive = [Item {
        name: "large".into(),
        size: (256 << 20) + 1,
        kind: super::super::worker::ItemKind::File,
    }];
    assert!(cb.stage(&excessive).is_err());
    cb.stage(&items()).unwrap();
    cb.write(0, 0, &[]).unwrap();
    cb.write(1, 0, &[1, 2, 3]).unwrap();
    let folder = fs::read_dir(&f.root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(folder.join("x"), [3, 2, 1]).unwrap();
    assert!(cb.publish(&|| Ok(())).is_err());
    assert!(cb.board.published.is_empty());
    drop(cb);
    assert!(!folder.exists());
}
