//! Paths stop at this worker. Platform adapters own the version and the
//! clipboard, and never confer file access via text or a JS argument.
use super::super::{secret, storage};
use super::worker::{validate, Item, Platform, Result, CHANGED, CHUNK, FAILED};
use std::{
    collections::HashSet,
    ffi::CString,
    fs::{File, Metadata},
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{FileExt, MetadataExt},
    },
    path::{Path, PathBuf},
};
pub(in super::super) mod stage;
use stage::Stage;
#[cfg(test)]
#[path = "../tests/file_clipboard/unix.rs"]
mod tests;

const PREFIX: &str = ".ashell-rdp-clipboard-";

// Probe an existing private runtime directory without creating anything.
#[cfg(target_os = "linux")]
pub(super) fn private_parent() -> Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let path = PathBuf::from(format!("/run/user/{uid}"));
    let parent = Directory::open(&path)?;
    let meta = parent.file.metadata().map_err(|_| FAILED)?;
    if meta.uid() != uid || meta.mode() & 0o7777 != 0o700 {
        return Err(FAILED);
    }
    Ok(path)
}

#[cfg(target_os = "macos")]
pub(super) fn private_parent() -> Result<PathBuf> {
    let mut bytes = [0u8; libc::PATH_MAX as usize];
    // SAFETY: fixed buffer, confstr returns required length including NUL.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            bytes.as_mut_ptr().cast(),
            bytes.len(),
        )
    };
    if !(2..=bytes.len()).contains(&n) || bytes[n - 1] != 0 {
        return Err(FAILED);
    }
    let path =
        super::macos::temporary_root(std::str::from_utf8(&bytes[..n - 1]).map_err(|_| FAILED)?)?;
    let parent = Directory::open(&path)?;
    let m = parent.file.metadata().map_err(|_| FAILED)?;
    if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o7777 != 0o700 {
        return Err(FAILED);
    }
    parent.verify()?;
    Ok(path)
}

// Require version-bound publication (or a fresh, synchronous native Copy
// action), proof of ownership and a new version for subsequent checks.
// Drop must never clear a later clipboard. No best-effort publication.
pub(super) trait Board {
    fn check(&self) -> Result<()>;
    fn serve(&self, _verify: &dyn Fn() -> Result<()>) -> Result<()> {
        Ok(())
    }
    fn selection(&self) -> Result<Option<Vec<PathBuf>>>;
    fn verify_selection(&self) -> Result<()> {
        Ok(())
    }
    fn allow_items(&self, _items: &[Item]) -> Result<()> {
        Ok(())
    }
    fn private_parent(&self) -> Result<PathBuf> {
        Err(FAILED)
    }
    fn publish_copy(&mut self, _files: &[PathBuf], _guard: &dyn Fn() -> Result<()>) -> Result<()> {
        Err(FAILED)
    }
}

type Id = (u64, u64);
fn id(meta: &Metadata) -> Id {
    (meta.dev(), meta.ino())
}

fn local(file: &File) -> Result<()> {
    let mut fs = MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: pinned descriptor, writable native statfs.
    if unsafe { libc::fstatfs(file.as_raw_fd(), fs.as_mut_ptr()) } != 0 {
        return Err(FAILED);
    }
    let fs = unsafe { fs.assume_init() };
    #[cfg(target_os = "macos")]
    let valid = fs.f_flags & libc::MNT_LOCAL as u32 != 0
        && fs.f_flags & (libc::MNT_IGNORE_OWNERSHIP | libc::MNT_AUTOMOUNTED) as u32 == 0
        && fs
            .f_fstypename
            .starts_with(&[b'a' as _, b'p' as _, b'f' as _, b's' as _, 0]);
    // ext, btrfs, tmpfs, XFS. Allow overlay only for isolated fixtures.
    #[cfg(target_os = "linux")]
    let valid = matches!(
        fs.f_type as u32,
        0xef53 | 0x9123683e | 0x01021994 | 0x58465342
    ) || (cfg!(test) && fs.f_type as u32 == 0x794c7630);
    valid.then_some(()).ok_or(FAILED)
}

pub(super) fn component(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    storage::component(name)
        && !lower.starts_with(PREFIX)
        && !["ashell-rdp-", "ashell-helper-"].iter().any(|prefix| {
            lower
                .strip_prefix(*prefix)
                .is_some_and(|tail| tail.len() == 24)
        })
        && !matches!(
            lower.as_str(),
            "rdp-leases" | ".file" | "cloudstorage" | "mobile documents"
        )
}

fn inspect(parent: &File, name: &CString) -> Result<libc::stat> {
    let mut info = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: caller validated a single component and retains the parent.
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            info.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(CHANGED);
    }
    Ok(unsafe { info.assume_init() })
}
fn regular(stat: &libc::stat) -> bool {
    // Darwin SF_DATALESS. Never hydrate placeholders for clipboard reads.
    #[cfg(target_os = "macos")]
    if stat.st_flags & 0x4000_0000 != 0 {
        return false;
    }
    stat.st_mode & libc::S_IFMT == libc::S_IFREG && stat.st_nlink == 1
}
fn stat_id(stat: &libc::stat) -> Id {
    #[cfg(target_os = "macos")]
    let dev = stat.st_dev as u64;
    #[cfg(target_os = "linux")]
    let dev = stat.st_dev;
    #[cfg(target_pointer_width = "32")]
    let ino = u64::from(stat.st_ino);
    #[cfg(target_pointer_width = "64")]
    let ino = stat.st_ino;
    (dev, ino)
}

fn named(stat: &libc::stat, meta: &Metadata) -> bool {
    stat_id(stat) == id(meta)
}

// Keep the final directory open. Re-walk the complete chain as well, so a
// rename or a replacement above that directory cannot redirect a read.
struct Directory {
    path: PathBuf,
    file: File,
    chain: Vec<Id>,
}
impl Directory {
    fn open(path: &Path) -> Result<Self> {
        let text = path.to_str().filter(|s| s.len() <= 4096).ok_or(FAILED)?;
        let rest = text.strip_prefix('/').ok_or(FAILED)?;
        if matches!(
            rest.split('/').next(),
            Some("proc" | "sys" | "dev" | "net" | "Network")
        ) {
            return Err(FAILED);
        }
        let mut file = storage::open_dir(Path::new("/")).map_err(|_| FAILED)?;
        let mut chain = Vec::new();
        if !rest.is_empty() {
            for part in rest.split('/') {
                if chain.len() >= 128 || !component(part) {
                    return Err(FAILED);
                }
                file = storage::child_at(&file, part, true, false).map_err(|_| CHANGED)?;
                local(&file)?;
                chain.push(id(&file.metadata().map_err(|_| FAILED)?));
            }
        }
        Ok(Self {
            path: path.to_owned(),
            file,
            chain,
        })
    }

    fn verify(&self) -> Result<()> {
        if Self::open(&self.path)?.chain != self.chain {
            return Err(CHANGED);
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
struct Stamp {
    key: Id,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

fn stamp(file: &File) -> Result<Stamp> {
    let meta = file.metadata().map_err(|_| FAILED)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(CHANGED);
    }
    Ok(Stamp {
        key: id(&meta),
        size: meta.len(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        changed: (meta.ctime(), meta.ctime_nsec()),
    })
}

struct Source {
    dir: Directory,
    leaf: CString,
    file: File,
    expected: Stamp,
}
impl Source {
    fn open(path: &Path) -> Result<(Self, Item)> {
        let text = path.to_str().filter(|s| s.len() <= 4096).ok_or(FAILED)?;
        if text.contains("//") {
            return Err(FAILED);
        }
        let (_, name) = text.rsplit_once('/').ok_or(FAILED)?;
        if !component(name) || !text.starts_with('/') {
            return Err(FAILED);
        }
        // Split the original string, never normalize away dot components.
        let parent = &text[..text.len() - name.len()];
        let dir = Directory::open(Path::new(if parent == "/" {
            parent
        } else {
            &parent[..parent.len() - 1]
        }))?;
        let leaf = CString::new(name).map_err(|_| FAILED)?;
        let before = inspect(&dir.file, &leaf)?;
        if !regular(&before) {
            return Err(FAILED);
        }
        // SAFETY: one validated component, never follow a replaced link or
        // wait on a FIFO. Compare the descriptor with the inspected object.
        let fd = unsafe {
            libc::openat(
                dir.file.as_raw_fd(),
                leaf.as_ptr(),
                libc::O_RDONLY
                    | libc::O_CLOEXEC
                    | libc::O_NOFOLLOW
                    | libc::O_NOCTTY
                    | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return Err(FAILED);
        }
        let file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata().map_err(|_| FAILED)?;
        if !named(&before, &meta)
            || !meta.is_file()
            || meta.dev() != dir.file.metadata().map_err(|_| FAILED)?.dev()
        {
            return Err(CHANGED);
        }
        local(&file)?;
        let expected = stamp(&file)?;
        let item = Item {
            name: name.to_owned(),
            size: expected.size,
            kind: super::worker::ItemKind::File,
        };
        let source = Self {
            dir,
            leaf,
            file,
            expected,
        };
        source.verify()?;
        Ok((source, item))
    }

    fn verify(&self) -> Result<()> {
        self.dir.verify().map_err(|_| CHANGED)?;
        let stat = inspect(&self.dir.file, &self.leaf)?;
        #[cfg(target_os = "macos")]
        {
            let path = self.dir.path.join(self.leaf.to_str().map_err(|_| FAILED)?);
            super::macos::ordinary(&self.file, path.to_str().ok_or(FAILED)?)?;
        }
        if !regular(&stat)
            || !named(&stat, &self.file.metadata().map_err(|_| FAILED)?)
            || stamp(&self.file)? != self.expected
        {
            return Err(CHANGED);
        }
        Ok(())
    }
}

pub(super) struct Clipboard<B> {
    board: B,
    sources: Vec<Source>,
    stage: Option<Stage>,
}
impl<B: Board> Clipboard<B> {
    pub(super) fn new(board: B) -> Self {
        Self {
            board,
            sources: Vec::new(),
            stage: None,
        }
    }
}

impl<B: Board> Platform for Clipboard<B> {
    fn deferred_version(&self) -> bool {
        true
    }
    fn check(&self) -> Result<()> {
        self.board.check()?;
        if let Some(stage) = &self.stage {
            self.board.serve(&|| stage.verify())?;
        }
        Ok(())
    }

    fn select(&mut self, guard: &dyn Fn() -> Result<()>) -> Result<Option<Vec<Item>>> {
        if !self.sources.is_empty() || self.stage.is_some() {
            return Err(FAILED);
        }
        guard()?;
        self.check()?;
        let Some(paths) = self.board.selection()? else {
            self.check()?;
            return Ok(None);
        };
        if !(1..=64).contains(&paths.len()) {
            return Err(FAILED);
        }
        let mut sources = Vec::new();
        let mut items = Vec::new();
        let mut ids = HashSet::new();
        for path in paths {
            guard()?;
            self.check()?;
            let (source, item) = Source::open(&path)?;
            if !ids.insert(source.expected.key) {
                return Err(FAILED);
            }
            items.push(item);
            sources.push(source);
        }
        validate(&items)?;
        guard()?;
        self.check()?;
        self.sources = sources;
        self.verify_sources()?;
        Ok(Some(items))
    }
    fn verify_sources(&self) -> Result<()> {
        for source in &self.sources {
            source.verify()?;
        }
        // Finder receives file URLs. Keep checking the backing files on
        // the worker's existing periodic source check after publication.
        #[cfg(target_os = "macos")]
        if let Some(stage) = &self.stage {
            stage.verify()?;
        }
        self.check()
    }
    fn verify(&self) -> Result<()> {
        if !self.sources.is_empty() {
            self.board.verify_selection()?;
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(stage) = &self.stage {
            stage.verify()?;
        }
        self.verify_sources()
    }
    fn read(&self, index: usize, offset: u64, len: usize) -> Result<Vec<u8>> {
        let source = self.sources.get(index).ok_or(FAILED)?;
        if len == 0
            || len > CHUNK as usize
            || offset
                .checked_add(len as u64)
                .is_none_or(|n| n > source.expected.size)
        {
            return Err(FAILED);
        }
        source.verify()?;
        self.check()?;
        let mut data = vec![0; len];
        source
            .file
            .read_exact_at(&mut data, offset)
            .map_err(|_| FAILED)?;
        source.verify()?;
        self.check()?;
        Ok(data)
    }
    fn stage(&mut self, items: &[Item]) -> Result<()> {
        if !self.sources.is_empty() || self.stage.is_some() {
            return Err(FAILED);
        }
        self.check()?;
        self.board.allow_items(items)?;
        self.stage = Some(Stage::new(&self.board.private_parent()?, items)?);
        self.check()
    }
    fn write(&mut self, index: usize, offset: u64, bytes: &[u8]) -> Result<()> {
        self.check()?;
        self.stage
            .as_mut()
            .ok_or(FAILED)?
            .write(index, offset, bytes)?;
        self.check()
    }
    fn publish(&mut self, guard: &dyn Fn() -> Result<()>) -> Result<()> {
        let stage = self.stage.as_mut().ok_or(FAILED)?;
        let paths = stage.finish(guard)?;
        guard()?;
        self.board.check()?;
        // A native sheet can remain open after the digest pass. Keep the
        // pinned tree checked on this worker, never on the AppKit thread.
        #[cfg(target_os = "macos")]
        self.board.publish_copy(&paths, &|| {
            guard()?;
            stage.verify()
        })?;
        #[cfg(not(target_os = "macos"))]
        self.board.publish_copy(&paths, guard)?;
        self.board.check()?;
        guard()?;
        stage.verify()
    }
}
