//! The board supplies an app-private, already resolved local parent, never
//! the RDP drive. Only the worker gets paths and handles for this offer.
use super::*;
use sha2::{Digest, Sha256};

struct Entry {
    item: Item,
    leaf: CString,
    file: File,
    key: Id,
    bytes: u64,
    hash: Sha256,
    finished: Option<Stamp>,
}

fn private(file: &File) -> Result<Metadata> {
    let m = file.metadata().map_err(|_| FAILED)?;
    if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err(FAILED);
    }
    Ok(m)
}

impl Entry {
    fn verify(&self, dir: &File) -> Result<()> {
        let stat = inspect(dir, &self.leaf)?;
        let meta = private(&self.file)?;
        if !regular(&stat)
            || !named(&stat, &meta)
            || id(&meta) != self.key
            || meta.len() != self.bytes
            || self.bytes > self.item.size
            || meta.mode() & 0o7111 != 0
        {
            return Err(CHANGED);
        }
        if let Some(expected) = self.finished {
            if stamp(&self.file)? != expected {
                return Err(CHANGED);
            }
        }
        Ok(())
    }
}

pub(super) struct Stage {
    parent: Directory,
    name: CString,
    dir: File,
    files: Vec<Entry>,
    next: usize,
    sealed: bool,
    lease: Option<Lease>,
}
impl Stage {
    pub(super) fn new(parent: &Path, items: &[Item]) -> Result<Self> {
        validate(items)?;
        let parent = Directory::open(parent)?;
        private(&parent.file)?;
        local(&parent.file)?;
        let folder = format!("{PREFIX}{}", secret());
        let name = CString::new(folder.as_str()).map_err(|_| FAILED)?;
        // SAFETY: fresh single component under a private pinned directory.
        // Never adopt an existing entry, even on random name collision.
        if unsafe { libc::mkdirat(parent.file.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(FAILED);
        }
        let dir = storage::child_at(&parent.file, &folder, true, false).map_err(|_| FAILED)?;
        let mut stage = Self {
            parent,
            name,
            dir,
            files: Vec::new(),
            next: 0,
            sealed: false,
            lease: None,
        };
        stage.bound()?;
        for item in items {
            let leaf = CString::new(item.name.as_str()).map_err(|_| FAILED)?;
            // SAFETY: O_EXCL, no truncation or link following. mode is
            // promoted to int for openat's variadic fourth argument.
            let fd = unsafe {
                libc::openat(
                    stage.dir.as_raw_fd(),
                    leaf.as_ptr(),
                    libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC
                        | libc::O_RDWR,
                    0o600 as libc::c_int,
                )
            };
            if fd < 0 {
                return Err(FAILED);
            }
            let file = unsafe { File::from_raw_fd(fd) };
            let key = id(&private(&file)?);
            stage.files.push(Entry {
                item: item.clone(),
                leaf,
                file,
                key,
                bytes: 0,
                hash: Sha256::new(),
                finished: None,
            });
            stage.files.last().ok_or(FAILED)?.verify(&stage.dir)?;
        }
        stage.bound()?;
        // Persist ownership before accepting the first byte from the peer.
        #[cfg(not(test))]
        {
            let path = REGISTRY.get().ok_or(FAILED)?;
            std::fs::create_dir_all(path).map_err(|_| FAILED)?;
            stage.lease = Some(Lease::new(
                storage::open_dir(path).map_err(|_| FAILED)?,
                &stage,
            )?);
        }
        Ok(stage)
    }
    fn bound(&self) -> Result<()> {
        self.parent.verify()?;
        let meta = private(&self.dir)?;
        let stat = inspect(&self.parent.file, &self.name)?;
        if !meta.is_dir() || !named(&stat, &meta) || meta.dev() != private(&self.parent.file)?.dev()
        {
            return Err(CHANGED);
        }
        Ok(())
    }

    pub(super) fn write(&mut self, index: usize, offset: u64, bytes: &[u8]) -> Result<()> {
        if self.sealed || index != self.next || bytes.len() > CHUNK as usize {
            return Err(FAILED);
        }
        self.bound()?;
        let entry = self.files.get_mut(index).ok_or(FAILED)?;
        entry.verify(&self.dir)?;
        let end = offset.checked_add(bytes.len() as u64).ok_or(FAILED)?;
        if offset != entry.bytes
            || end > entry.item.size
            || (bytes.is_empty() && entry.item.size != 0)
        {
            return Err(FAILED);
        }
        entry.file.write_all_at(bytes, offset).map_err(|_| FAILED)?;
        entry.bytes = end;
        entry.hash.update(bytes);
        if end == entry.item.size {
            entry.file.sync_all().map_err(|_| FAILED)?;
            entry.finished = Some(stamp(&entry.file)?);
            self.next += 1;
        }
        entry.verify(&self.dir)
    }

    pub(super) fn verify(&self) -> Result<()> {
        self.bound()?;
        for e in &self.files {
            e.verify(&self.dir)?;
            #[cfg(target_os = "macos")]
            if self.sealed {
                let path = self
                    .parent
                    .path
                    .join(self.name.to_str().map_err(|_| FAILED)?)
                    .join(&e.item.name);
                super::super::macos::ordinary(&e.file, path.to_str().ok_or(FAILED)?)?;
            }
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, guard: &dyn Fn() -> Result<()>) -> Result<Vec<PathBuf>> {
        if self.sealed || self.next != self.files.len() {
            return Err(FAILED);
        }
        self.sealed = true;
        guard()?;
        self.verify()?;
        let folder = self
            .parent
            .path
            .join(self.name.to_str().map_err(|_| FAILED)?);
        let mut paths = Vec::new();
        let mut scratch = vec![0; CHUNK as usize];
        for e in &self.files {
            guard()?;
            let mut actual = Sha256::new();
            let mut offset = 0;
            while offset < e.item.size {
                guard()?;
                let n = (e.item.size - offset).min(CHUNK as u64) as usize;
                e.file
                    .read_exact_at(&mut scratch[..n], offset)
                    .map_err(|_| FAILED)?;
                actual.update(&scratch[..n]);
                scratch[..n].fill(0);
                offset += n as u64;
            }
            if actual.finalize() != e.hash.clone().finalize() {
                return Err(CHANGED);
            }
            paths.push(folder.join(&e.item.name));
        }
        self.dir.sync_all().map_err(|_| FAILED)?;
        self.verify()?;
        guard()?;
        Ok(paths)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let lease = self.lease.take();
        // Never enumerate or recursively remove a tree. Stay relative to
        // the pinned private directory even if an ancestor was renamed.
        for e in &self.files {
            if let (Ok(stat), Ok(m)) = (inspect(&self.dir, &e.leaf), e.file.metadata()) {
                if regular(&stat) && named(&stat, &m) && id(&m) == e.key {
                    unsafe {
                        libc::unlinkat(self.dir.as_raw_fd(), e.leaf.as_ptr(), 0);
                    }
                }
            }
        }
        if let (Ok(stat), Ok(m)) = (inspect(&self.parent.file, &self.name), self.dir.metadata()) {
            if named(&stat, &m) && m.is_dir() {
                // A foreign entry leaves the directory nonempty and intact.
                unsafe {
                    if libc::unlinkat(
                        self.parent.file.as_raw_fd(),
                        self.name.as_ptr(),
                        libc::AT_REMOVEDIR,
                    ) == 0
                    {
                        if let Some(record) = lease {
                            record.remove(&self.name);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(not(test))]
static REGISTRY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(not(test))]
pub(in super::super::super) fn register(dir: &Path) {
    let _ = REGISTRY.set(dir.to_owned());
}

// The application registry records no user paths, file names or contents.
// Lock ownership lasts through publication and clipboard retention.
type Receipt = (Id, Id, Vec<(Id, [u8; 32])>);
struct Lease {
    registry: File,
    record: File,
}

impl Lease {
    fn new(registry: File, stage: &Stage) -> Result<Self> {
        use std::io::Write;
        let receipt: Receipt = (
            id(&private(&stage.parent.file)?),
            id(&private(&stage.dir)?),
            stage
                .files
                .iter()
                .map(|e| (e.key, Sha256::digest(e.leaf.as_bytes()).into()))
                .collect(),
        );
        let bytes = serde_json::to_vec(&receipt).map_err(|_| FAILED)?;
        // SAFETY: fresh random single component under the pinned registry.
        let fd = unsafe {
            libc::openat(
                registry.as_raw_fd(),
                stage.name.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_RDWR,
                0o600 as libc::c_int,
            )
        };
        if fd < 0 {
            return Err(FAILED);
        }
        let mut record = unsafe { File::from_raw_fd(fd) };
        record.try_lock().map_err(|_| FAILED)?;
        record
            .write_all(&bytes)
            .and_then(|_| record.sync_all())
            .map_err(|_| FAILED)?;
        Ok(Self { registry, record })
    }
    fn remove(&self, name: &CString) {
        if let (Ok(stat), Ok(m)) = (inspect(&self.registry, name), private(&self.record)) {
            if regular(&stat) && named(&stat, &m) {
                unsafe {
                    libc::unlinkat(self.registry.as_raw_fd(), name.as_ptr(), 0);
                }
            }
        }
    }
}

#[cfg(not(test))]
pub(in super::super::super) fn recover(registry: &File, folder: &str) {
    if folder.starts_with(PREFIX) {
        if let Ok(path) = private_parent() {
            let _ = recover_one(registry, &path, folder);
        }
    }
}

fn recover_one(registry: &File, path: &Path, folder: &str) -> Result<()> {
    use std::{ffi::CStr, io::Read, os::fd::IntoRawFd};
    if !folder
        .strip_prefix(PREFIX)
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(FAILED);
    }
    let name = CString::new(folder).map_err(|_| FAILED)?;
    if !regular(&inspect(registry, &name)?) {
        return Err(FAILED);
    }
    let mut record = storage::child_at(registry, folder, false, false).map_err(|_| FAILED)?;
    record.try_lock().map_err(|_| FAILED)?;
    let m = private(&record)?;
    if m.len() > 131072 || !named(&inspect(registry, &name)?, &m) {
        return Err(FAILED);
    }
    let mut data = Vec::new();
    (&mut record)
        .take(131073)
        .read_to_end(&mut data)
        .map_err(|_| FAILED)?;
    let (parent_key, key, items): Receipt = serde_json::from_slice(&data).map_err(|_| FAILED)?;
    if !(1..=64).contains(&items.len()) {
        return Err(FAILED);
    }
    let parent = Directory::open(path)?;
    if id(&private(&parent.file)?) != parent_key {
        return Err(CHANGED);
    }
    let dir = storage::child_at(&parent.file, folder, true, false).map_err(|_| FAILED)?;
    let meta = private(&dir)?;
    if id(&meta) != key
        || meta.dev() != parent_key.0
        || !named(&inspect(&parent.file, &name)?, &meta)
    {
        return Err(CHANGED);
    }
    // Enumerate only the recorded private inode. Never walk its parent,
    // a mapped directory, a path taken from disk, or any nested directory.
    let fd = dir.try_clone().map_err(|_| FAILED)?.into_raw_fd();
    unsafe {
        let it = libc::fdopendir(fd);
        if it.is_null() {
            libc::close(fd);
            return Err(FAILED);
        }
        for _ in 0..items.len() + 3 {
            let ent = libc::readdir(it);
            if ent.is_null() {
                break;
            }
            let leaf = CStr::from_ptr((*ent).d_name.as_ptr()).to_owned();
            let hash: [u8; 32] = Sha256::digest(leaf.as_bytes()).into();
            let Ok(stat) = inspect(&dir, &leaf) else {
                continue;
            };
            if !regular(&stat) || !items.contains(&(stat_id(&stat), hash)) {
                continue;
            }
            let Ok(text) = leaf.to_str() else { continue };
            let Ok(file) = storage::child_at(&dir, text, false, false) else {
                continue;
            };
            let Ok(m) = private(&file) else { continue };
            if named(&stat, &m) && inspect(&dir, &leaf).is_ok_and(|s| regular(&s) && named(&s, &m))
            {
                libc::unlinkat(dir.as_raw_fd(), leaf.as_ptr(), 0);
            }
        }
        libc::closedir(it);
    }
    if !named(&inspect(&parent.file, &name)?, &meta)
        || unsafe { libc::unlinkat(parent.file.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) }
            != 0
    {
        return Err(CHANGED);
    }
    Lease {
        registry: registry.try_clone().map_err(|_| FAILED)?,
        record,
    }
    .remove(&name);
    Ok(())
}

#[cfg(test)]
#[test]
fn abandoned_stage_requires_receipt_and_never_removes_foreign_entries() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().canonicalize().unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let registry =
        storage::child_at(&storage::open_dir(&path).unwrap(), "leases", true, true).unwrap();
    let mut stage = Stage::new(
        &path,
        &[Item {
            name: "x".into(),
            size: 3,
            kind: super::super::worker::ItemKind::File,
        }],
    )
    .unwrap();
    let folder = stage.name.to_str().unwrap().to_owned();
    let lease = Lease::new(registry.try_clone().unwrap(), &stage).unwrap();
    stage.write(0, 0, b"abc").unwrap();
    let root = path.join(&folder);
    assert!(recover_one(&registry, &path, &folder).is_err());
    assert_eq!(fs::read(root.join("x")).unwrap(), b"abc");
    fs::write(root.join("foreign"), b"keep").unwrap();
    drop(lease);
    assert!(recover_one(&registry, &path, &folder).is_err());
    assert!(!root.join("x").exists());
    assert_eq!(fs::read(root.join("foreign")).unwrap(), b"keep");
    fs::remove_file(root.join("foreign")).unwrap();
    recover_one(&registry, &path, &folder).unwrap();
    assert!(!root.exists());
}
