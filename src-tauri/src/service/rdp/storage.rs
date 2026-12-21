//! Only the shared subtree is redirected. Staging and ownership remain private.
use super::{files::storage_error, invalid, secret};
use crate::errors::{AppError, AppResult};
use std::{
    fs::{self, File, Metadata},
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

const MAX_NAME: usize = 200;
const MAX_PATH: usize = 1024;
pub(super) const NAME_CONFLICT: &str = "RDP_FILE_NAME_CONFLICT";

fn name_conflict() -> AppError {
    AppError::Conflict(NAME_CONFLICT.into())
}

// Keep the random prefix intact. Shorten only the leaf, reserving space
// for its final extension when possible. Both limits are UTF-8 byte counts.
fn collision_name(name: &str, budget: usize) -> AppResult<String> {
    let prefix = format!("{}-", &secret()[..8]);
    let room = budget.checked_sub(prefix.len()).ok_or_else(name_conflict)?;
    let (stem, extension) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= room => name.split_at(i),
        _ => (name, ""),
    };
    let end = stem.floor_char_boundary(room - extension.len());
    let suffix = format!("{}{extension}", &stem[..end]);
    let suffix = suffix.trim_end_matches([' ', '.']);
    if suffix.is_empty() {
        return Err(name_conflict());
    }
    Ok(format!("{prefix}{suffix}"))
}

pub(super) fn component(s: &str) -> bool {
    if s.is_empty()
        || s.len() > MAX_NAME
        || s.ends_with([' ', '.'])
        || s.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{fffd}')
                || r#"<>:"/\|?*"#.contains(c)
        })
    {
        return false;
    }
    let base = s.split('.').next().unwrap().trim_end().to_ascii_uppercase();
    !matches!(
        base.as_str(),
        "COM¹"
            | "COM²"
            | "COM³"
            | "LPT¹"
            | "LPT²"
            | "LPT³"
            | "CON"
            | "NUL"
            | "PRN"
            | "AUX"
            | "CLOCK$"
            | "CONIN$"
            | "CONOUT$"
    ) && !(base.len() == 4
        && (base.starts_with("COM") || base.starts_with("LPT"))
        && base.as_bytes()[3].is_ascii_digit())
}

pub(super) fn relative(s: &str, name: &str) -> bool {
    s.len() <= MAX_PATH
        && s.split('/').count() <= 16
        && s.split('/').all(component)
        && s.rsplit('/').next() == Some(name)
}

pub(super) fn ordinary(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    inode: u64,
}

pub(super) fn stamp(meta: &Metadata) -> io::Result<Stamp> {
    if !ordinary(meta) || !meta.is_file() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    entry_stamp(meta, meta.len())
}

pub(super) fn entry_stamp(meta: &Metadata, size: u64) -> io::Result<Stamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Ok(Stamp {
        size,
        modified: meta.modified()?,
        #[cfg(unix)]
        inode: meta.ino(),
    })
}

pub(super) struct Storage {
    pub shared: PathBuf,
    _share_pin: File,
    // Pin the original direction directories; never follow a replacement.
    upload: File,
    pub(super) download: File,
    pub private: super::cleanup::LeasedDir,
}

impl Storage {
    pub fn new(db: &Path) -> io::Result<Self> {
        let private = super::cleanup::LeasedDir::drive(db)?;
        let shared = private.path().join("share");
        fs::create_dir(&shared)?;
        let make = |name: &str| {
            let path = shared.join(name);
            fs::create_dir(&path)?;
            open_dir(&path)
        };
        let share_pin = open_dir(&shared)?;
        let upload = make("上传")?;
        let download = make("下载")?;
        Ok(Self {
            private,
            shared,
            upload,
            download,
            _share_pin: share_pin,
        })
    }

    pub fn incoming(&self) -> PathBuf {
        self.shared.join("下载")
    }

    pub fn check_roots(&self) -> AppResult<()> {
        let meta = fs::symlink_metadata(&self.shared).map_err(storage_error)?;
        if !ordinary(&meta) || !meta.is_dir() {
            return Err(invalid());
        }
        for (dir, pinned) in [
            (self.shared.clone(), &self._share_pin),
            (self.shared.join("上传"), &self.upload),
            (self.shared.join("下载"), &self.download),
        ] {
            let at_path = fs::symlink_metadata(&dir).map_err(storage_error)?;
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                use windows_sys::Win32::Storage::FileSystem::{
                    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
                };
                fn identity(file: &File) -> AppResult<(u32, u32, u32)> {
                    // SAFETY: this Win32 output structure is plain integer fields.
                    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
                    // SAFETY: the live directory handle owns this identity.
                    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                        return Err(invalid());
                    }
                    Ok((
                        info.dwVolumeSerialNumber,
                        info.nFileIndexHigh,
                        info.nFileIndexLow,
                    ))
                }
                if identity(&open_dir(&dir).map_err(storage_error)?)? != identity(pinned)? {
                    return Err(invalid());
                }
            }
            let original = pinned.metadata().map_err(storage_error)?;
            if !original.is_dir() || !at_path.is_dir() || !ordinary(&at_path) {
                return Err(invalid());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if original.dev() != at_path.dev() || original.ino() != at_path.ino() {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }

    pub fn open(&self, name: &str) -> AppResult<(File, Stamp)> {
        if !component(name) {
            return Err(invalid());
        }
        #[cfg(unix)]
        let file = open_at(&self.download, name, false).map_err(storage_error)?;
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            // Do not share write or delete. A still-open remote writer prevents download.
            fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .custom_flags(0x00200000)
                .open(self.incoming().join(name))
                .map_err(storage_error)?
        };
        let meta = file.metadata().map_err(storage_error)?;
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            };
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: file owns the handle for the duration of this call.
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
                || info.nNumberOfLinks != 1
            {
                return Err(invalid());
            }
        }
        let actual = stamp(&meta).map_err(storage_error)?;
        Ok((file, actual))
    }

    pub fn publish(&self, source: &Path, path: &str) -> AppResult<String> {
        self.check_roots()?;
        let mut pieces = path.split('/');
        let name = pieces.next_back().ok_or_else(invalid)?;
        if !relative(path, name) {
            return Err(invalid());
        }
        #[cfg(unix)]
        let mut dir = self.upload.try_clone().map_err(storage_error)?;
        #[cfg(windows)]
        let (mut dir, mut pins) = (self.shared.join("上传"), Vec::new());
        for part in pieces {
            #[cfg(unix)]
            {
                dir = open_at(&dir, part, true).map_err(storage_error)?;
            }
            #[cfg(windows)]
            {
                dir.push(part);
                if let Err(e) = fs::create_dir(&dir) {
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(storage_error(e));
                    }
                }
                pins.push(open_dir(&dir).map_err(storage_error)?);
            }
        }
        // This is the validated upload-relative prefix, including its final
        // slash. Never derive a response from a local filesystem path.
        let parent = &path[..path.len() - name.len()];
        let budget = MAX_NAME.min(MAX_PATH - parent.len());
        for i in 0..8 {
            let candidate = if i == 0 {
                name.to_owned()
            } else {
                collision_name(name, budget)?
            };
            let placed = format!("{parent}{candidate}");
            if !relative(&placed, &candidate) {
                return Err(name_conflict());
            }
            #[cfg(unix)]
            let result = link_at(source, &dir, &candidate);
            #[cfg(windows)]
            let result = fs::hard_link(source, dir.join(&candidate));
            match result {
                Ok(()) => return Ok(placed),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(storage_error(e)),
            }
        }
        Err(name_conflict())
    }
}

pub(super) fn open_dir(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(3).custom_flags(0x02000000 | 0x00200000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
    }
    let file = options.read(true).open(path)?;
    let meta = file.metadata()?;
    if !ordinary(&meta) || !meta.is_dir() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

#[cfg(unix)]
fn open_at(parent: &File, name: &str, directory: bool) -> io::Result<File> {
    child_at(parent, name, directory, directory)
}

#[cfg(unix)]
pub(super) fn child_at(
    parent: &File,
    name: &str,
    directory: bool,
    create: bool,
) -> io::Result<File> {
    use std::{
        ffi::CString,
        os::fd::{AsRawFd, FromRawFd},
    };
    let name = CString::new(name)?;
    let flags = libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_RDONLY;
    // SAFETY: name is a single validated component. The parent stays open.
    unsafe {
        if create && libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
        }
        let fd = libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | if directory { libc::O_DIRECTORY } else { 0 },
        );
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_fd(fd))
    }
}

#[cfg(unix)]
fn link_at(source: &Path, dest: &File, name: &str) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::{fd::AsRawFd, unix::ffi::OsStrExt},
    };
    let source = CString::new(source.as_os_str().as_bytes())?;
    let name = CString::new(name)?;
    // SAFETY: source is private, destination is a pinned directory and a single component.
    if unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            source.as_ptr(),
            dest.as_raw_fd(),
            name.as_ptr(),
            0,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
