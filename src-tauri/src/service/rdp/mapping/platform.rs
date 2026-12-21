//! Only single names relative to pinned directories. No user-controlled
//! path reaches a pathname API after the native root has been selected.
use super::tree::{Error, Result};
#[cfg(target_os = "linux")]
use crate::service::rdp::upload::source::Node;
use std::fs::File;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd};

    fn descriptor(file: &File) -> String {
        format!("/proc/self/fd/{}", file.as_raw_fd())
    }

    fn pin(parent: &File, name: &str, below: bool) -> Result<File> {
        let c = std::ffi::CString::new(name).map_err(|_| Error::Denied)?;
        // SAFETY: zero is a valid starting value for all open_how fields.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = (libc::O_PATH | libc::O_CLOEXEC) as _;
        how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS;
        if below {
            // Also disallows bind mounts on the same filesystem.
            how.resolve |= libc::RESOLVE_NO_XDEV;
        }
        // SAFETY: parent, NUL-terminated component and sized how outlive syscall.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                parent.as_raw_fd(),
                c.as_ptr(),
                &how,
                std::mem::size_of_val(&how),
            )
        };
        if fd < 0 {
            return Err(match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ENOENT) => Error::NotFound,
                _ => Error::Denied,
            });
        }
        // SAFETY: own the new descriptor, including on all rejection paths.
        Ok(unsafe { File::from_raw_fd(fd as _) })
    }

    pub(super) fn available() -> bool {
        let Ok(root) = File::open("/") else {
            return false;
        };
        pin(&root, ".", true).is_ok_and(|f| {
            std::fs::read_link(descriptor(&f)).is_ok_and(|p| p == std::path::Path::new("/"))
        })
    }

    pub(in super::super) fn child(
        parent: &File,
        name: &str,
        below: bool,
        list: bool,
        read: bool,
    ) -> Result<File> {
        let pinned = pin(parent, name, below)?;
        let expected = Node::read(&pinned).map_err(|_| Error::Denied)?;
        if !list && !read {
            return Ok(pinned);
        }
        if expected.directory != list {
            return Err(Error::Changed);
        }
        // Reopen this exact fd, never race a regular file against a device/FIFO.
        let file = File::open(descriptor(&pinned)).map_err(|_| Error::Denied)?;
        if Node::read(&file).ok() != Some(expected) {
            return Err(Error::Changed);
        }
        Ok(file)
    }

    pub(in super::super) fn check(file: &File, path: &str) -> Result<()> {
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: live descriptor and writable statfs. No remote or pseudo FS.
        if unsafe { libc::fstatfs(file.as_raw_fd(), info.as_mut_ptr()) } != 0 {
            return Err(Error::Denied);
        }
        let magic = unsafe { info.assume_init() }.f_type as u32;
        if !(matches!(magic, 0xef53 | 0x9123683e | 0x01021994 | 0x58465342)
            || (cfg!(test) && magic == 0x794c7630))
        {
            return Err(Error::Denied);
        }
        if std::fs::read_link(descriptor(file))
            .ok()
            .as_deref()
            .and_then(|p| p.to_str())
            != Some(path)
        {
            return Err(Error::Changed);
        }
        Ok(())
    }
}
#[cfg(target_os = "linux")]
pub(super) use linux::{check, child};

pub(super) fn supported() -> bool {
    #[cfg(target_os = "linux")]
    return linux::available();
    #[cfg(not(target_os = "linux"))]
    cfg!(any(windows, target_os = "macos"))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn child(
    parent: &File,
    name: &str,
    _below: bool,
    list: bool,
    read: bool,
) -> Result<File> {
    use crate::service::rdp::upload;
    #[cfg(target_os = "macos")]
    {
        use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
        let leaf = std::ffi::CString::new(name).map_err(|_| Error::Denied)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: a single validated component relative to the held parent.
        // Reject dataless placeholders and volume crossings before open as
        // well as checking the resulting descriptor after open.
        if unsafe {
            libc::fstatat(
                parent.as_raw_fd(),
                leaf.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
                    Error::NotFound
                } else {
                    Error::Denied
                },
            );
        }
        // SAFETY: fstatat initialized the buffer on success.
        let stat = unsafe { stat.assume_init() };
        if stat.st_flags & 0x4000_0000 != 0
            || (_below && stat.st_dev as u64 != parent.metadata().map_err(|_| Error::Io)?.dev())
        {
            return Err(Error::Denied);
        }
    }
    upload::source::mapping_child(parent, name, list, read).map_err(|code| {
        if code == upload::CHANGED {
            Error::NotFound
        } else {
            Error::Denied
        }
    })
}

#[cfg(windows)]
pub(super) fn check(file: &File, path: &str) -> Result<()> {
    use std::{
        os::windows::{fs::MetadataExt, io::AsRawHandle},
        ptr::null_mut,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetFinalPathNameByHandleW, GetVolumeInformationByHandleW,
    };
    let flags = file.metadata().map_err(|_| Error::Io)?.file_attributes();
    // Device, reparse, offline or recall-on-access placeholders.
    if flags & (0x40 | 0x400 | 0x1000 | 0x40000 | 0x400000) != 0 {
        return Err(Error::Denied);
    }
    let mut fs = [0u16; 32];
    let mut full = vec![0u16; 8192];
    let handle = file.as_raw_handle();
    // SAFETY: both UTF-16 outputs are sized in code units. Request normalized
    // DOS spelling, rejecting 8.3, subst aliases and namespace changes.
    let n = unsafe {
        if GetVolumeInformationByHandleW(
            handle,
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            fs.as_mut_ptr(),
            fs.len() as _,
        ) == 0
        {
            return Err(Error::Denied);
        }
        GetFinalPathNameByHandleW(handle, full.as_mut_ptr(), full.len() as _, 0) as usize
    };
    if !fs.starts_with(&[78, 84, 70, 83, 0])
        || n == 0
        || n >= full.len()
        || !full[..n]
            .iter()
            .copied()
            .eq(r"\\?\".encode_utf16().chain(path.encode_utf16()))
    {
        return Err(Error::Denied);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn check(file: &File, path: &str) -> Result<()> {
    use std::os::fd::AsRawFd;
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    let mut actual = [0u8; libc::PATH_MAX as usize];
    let mut finder = [0u8; 32];
    let fd = file.as_raw_fd();
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: all output buffers have the documented sizes. Never resolve a
    // Finder alias, and require the exact spelling from the live descriptor.
    unsafe {
        if libc::fstat(fd, stat.as_mut_ptr()) != 0
            || stat.assume_init().st_flags & 0x4000_0000 != 0
            || libc::fstatfs(fd, fs.as_mut_ptr()) != 0
            || libc::fcntl(fd, libc::F_GETPATH, actual.as_mut_ptr()) != 0
            || actual.split(|&v| v == 0).next() != Some(path.as_bytes())
        {
            return Err(Error::Denied);
        }
        let fs = fs.assume_init();
        if fs.f_flags & libc::MNT_LOCAL as u32 == 0
            || fs.f_flags & (libc::MNT_AUTOMOUNTED | libc::MNT_IGNORE_OWNERSHIP) as u32 != 0
            || !fs.f_fstypename.starts_with(&[97, 112, 102, 115, 0])
        {
            return Err(Error::Denied);
        }
        let n = libc::fgetxattr(
            fd,
            c"com.apple.FinderInfo".as_ptr(),
            finder.as_mut_ptr().cast(),
            finder.len(),
            0,
            0,
        );
        if n == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOATTR) {
            return Ok(());
        }
        if n != 32 || &finder[..4] == b"alis" || finder[8] & 0x80 != 0 {
            return Err(Error::Denied);
        }
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn check(_: &File, _: &str) -> Result<()> {
    Err(Error::Denied)
}
