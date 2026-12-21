//! Pin the actual directory and re-walk without symlinks before committing.
//! No path provided by JS, no rename of a named staging file, no overwrite.
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::UNCONFIRMED;
use super::{storage, target_name, SaveResult, CHANGED, IO, UNSAFE};
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
pub(super) mod macos;
#[cfg(target_os = "linux")]
use std::os::fd::FromRawFd;
use std::{
    ffi::CString,
    fs::File,
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Component, Path, PathBuf},
};

// Only for the actual publication syscall. Earlier failures (including
// the private APFS capability check) cannot have created the selected file.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn publication_failure(errno: i32) -> &'static str {
    match errno {
        libc::EEXIST => CHANGED,
        #[cfg(target_os = "macos")]
        libc::ENOTSUP | libc::EXDEV | libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL => UNSAFE,
        #[cfg(target_os = "linux")]
        libc::EXDEV | libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL => IO,
        libc::EACCES
        | libc::EPERM
        | libc::EROFS
        | libc::ENOSPC
        | libc::EDQUOT
        | libc::EFBIG
        | libc::EMLINK
        | libc::EBADF
        | libc::ENOENT
        | libc::ENOTDIR
        | libc::EISDIR
        | libc::ELOOP
        | libc::ENAMETOOLONG => IO,
        // Includes EIO, EINTR, timeouts and unknown status. Never retry.
        _ => UNCONFIRMED,
    }
}

fn directory(path: &Path) -> SaveResult<File> {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(UNSAFE);
    }
    let mut dir = storage::open_dir(Path::new("/")).map_err(|_| IO)?;
    for item in parts {
        let Component::Normal(component) = item else {
            return Err(UNSAFE);
        };
        let name = component
            .to_str()
            .filter(|s| storage::component(s))
            .ok_or(UNSAFE)?;
        dir = storage::child_at(&dir, name, true, false).map_err(|_| UNSAFE)?;
    }
    Ok(dir)
}

fn inspect(dir: &File, name: &CString) -> SaveResult<Option<libc::stat>> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: single validated name, live directory, correct output type.
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            info.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } == 0
    {
        return Ok(Some(unsafe { info.assume_init() }));
    }
    if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
        Ok(None)
    } else {
        Err(IO)
    }
}

pub(super) struct Destination {
    path: PathBuf,
    dir: File,
    leaf: CString,
    mapped: bool,
}
impl Destination {
    pub(super) fn select(path: PathBuf) -> SaveResult<Self> {
        let name = target_name(&path)?;
        let leaf = CString::new(name).map_err(|_| UNSAFE)?;
        let path = path.parent().ok_or(UNSAFE)?.to_path_buf();
        let dir = directory(&path)?;
        let target = Self {
            dir,
            path,
            leaf,
            mapped: false,
        };
        target.vacant()?;
        #[cfg(target_os = "macos")]
        macos::local_apfs(&target.dir)?;
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return Err(UNSAFE);
        }
        Ok(target)
    }

    pub(super) fn mapped(parent: &File, path: &str, name: &str) -> SaveResult<Self> {
        let target = Self {
            dir: parent.try_clone().map_err(|_| IO)?,
            path: path.into(),
            leaf: CString::new(name).map_err(|_| UNSAFE)?,
            mapped: true,
        };
        target.validate()?;
        Ok(target)
    }

    fn vacant(&self) -> SaveResult<()> {
        if let Some(meta) = inspect(&self.dir, &self.leaf)? {
            if meta.st_mode & libc::S_IFMT != libc::S_IFREG || meta.st_nlink != 1 {
                return Err(UNSAFE);
            }
            return Err(CHANGED);
        }
        Ok(())
    }

    fn validate_parent(&self) -> SaveResult<()> {
        if self.mapped {
            return super::super::mapping::check_parent(&self.dir, &self.path)
                .then_some(())
                .ok_or(CHANGED);
        }
        let now = directory(&self.path)
            .map_err(|_| CHANGED)?
            .metadata()
            .map_err(|_| IO)?;
        let pinned = self.dir.metadata().map_err(|_| IO)?;
        if now.dev() != pinned.dev() || now.ino() != pinned.ino() {
            return Err(CHANGED);
        }
        Ok(())
    }

    pub(super) fn validate(&self) -> SaveResult<()> {
        self.validate_parent()?;
        self.vacant()
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn create(&self) -> SaveResult<Stage> {
        self.validate()?;
        anonymous(&self.dir).map(Stage)
    }
}

#[cfg(target_os = "linux")]
fn anonymous(dir: &File) -> SaveResult<File> {
    // O_EXCL with O_TMPFILE would prohibit the eventual link. The unnamed
    // inode is always new. Unsupported filesystems fail closed.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c".".as_ptr(),
            libc::O_TMPFILE | libc::O_CLOEXEC | libc::O_RDWR,
            0o600u32,
        )
    };
    if fd < 0 {
        return Err(IO);
    }
    // SAFETY: a successful openat returns an owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn anonymous(_: &File) -> SaveResult<File> {
    Err(UNSAFE)
}

pub(super) struct Stage(
    File,
    #[cfg(target_os = "macos")] u64,
    #[cfg(target_os = "macos")] macos::LeaseDir,
);
impl Stage {
    pub(super) fn file(&mut self) -> &mut File {
        &mut self.0
    }
    pub(super) fn discard(&mut self) -> SaveResult<()> {
        // Closing the only handle reclaims the unnamed inode, even on unwind.
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub(super) fn publish(
        &mut self,
        _: &Destination,
        _: impl FnOnce() -> SaveResult<()>,
    ) -> SaveResult<()> {
        Err(UNSAFE)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn publish(
        &mut self,
        dest: &Destination,
        commit: impl FnOnce() -> SaveResult<()>,
    ) -> SaveResult<()> {
        dest.validate()?;
        if self.0.metadata().map_err(|_| IO)?.nlink() != 0 {
            return Err(CHANGED);
        }
        {
            let fd = self.0.as_raw_fd();
            let dir = dest.dir.as_raw_fd();
            let name = dest.leaf.as_ptr();
            // The magic link addresses our own open file. It also works
            // without CAP_DAC_READ_SEARCH, unlike AT_EMPTY_PATH.
            let source = CString::new(format!("/proc/self/fd/{fd}")).map_err(|_| IO)?;
            commit()?;
            // SAFETY: descriptors remain live and both strings are terminated.
            // linkat follows only the source and never replaces an existing leaf.
            let result = unsafe {
                libc::linkat(
                    libc::AT_FDCWD,
                    source.as_ptr(),
                    dir,
                    name,
                    libc::AT_SYMLINK_FOLLOW,
                )
            };
            if result != 0 {
                return Err(publication_failure(
                    io::Error::last_os_error().raw_os_error().unwrap_or(0),
                ));
            }
        }
        // A successful link can outlive a move of the pinned parent.
        dest.validate_parent().map_err(|_| UNCONFIRMED)?;
        let held = self.0.metadata().map_err(|_| UNCONFIRMED)?;
        let linked = inspect(&dest.dir, &dest.leaf)
            .map_err(|_| UNCONFIRMED)?
            .ok_or(UNCONFIRMED)?;
        if linked.st_dev as u64 != held.dev()
            || linked.st_ino as u64 != held.ino()
            || linked.st_nlink != 1
        {
            return Err(UNCONFIRMED);
        }
        Ok(())
    }
}
