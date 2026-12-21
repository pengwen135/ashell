use super::{Access, Identity, Result, CHANGED, QUOTA, READ, UNSAFE};
use std::{
    ffi::{CStr, CString},
    fs::{File, Metadata},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd},
        unix::fs::MetadataExt,
    },
};

pub(super) fn split(text: &str) -> Result<(&str, &str)> {
    let rest = text.strip_prefix('/').ok_or(UNSAFE)?;
    #[cfg(target_os = "linux")]
    if matches!(rest.split('/').next(), Some("proc" | "sys" | "dev")) {
        return Err(UNSAFE);
    }
    Ok(("/", rest))
}

pub(super) fn root(_: &str) -> Result<File> {
    File::open("/").map_err(|_| READ)
}

pub(super) fn identity(_: &File, meta: &Metadata) -> Result<Identity> {
    if !meta.is_dir() && meta.nlink() != 1 {
        return Err(UNSAFE);
    }
    Ok(Identity {
        volume: meta.dev(),
        number: meta.ino(),
        change: (meta.ctime(), meta.ctime_nsec()),
    })
}

fn error() -> &'static str {
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR) => CHANGED,
        Some(libc::ELOOP) => UNSAFE,
        _ => READ,
    }
}

pub(super) fn child(parent: &File, name: &str, access: Access) -> Result<File> {
    let name = CString::new(name).map_err(|_| UNSAFE)?;
    let mut before = std::mem::MaybeUninit::<libc::stat>::uninit();
    let dir = parent.as_raw_fd();
    // SAFETY: one validated component, live parent and writable stat buffer.
    if unsafe {
        libc::fstatat(
            dir,
            name.as_ptr(),
            before.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(error());
    }
    // SAFETY: fstatat initialized the buffer on success.
    let before = unsafe { before.assume_init() };
    let ty = before.st_mode & libc::S_IFMT;
    if !(ty == libc::S_IFDIR || (ty == libc::S_IFREG && before.st_nlink == 1)) {
        return Err(UNSAFE);
    }
    let mut flags = libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NOCTTY | libc::O_NONBLOCK;
    if ty == libc::S_IFDIR {
        flags |= libc::O_DIRECTORY;
    }
    #[cfg(target_os = "linux")]
    if access == Access::Inspect {
        flags = libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    }
    if access == Access::Read && ty != libc::S_IFREG {
        return Err(CHANGED);
    }
    // SAFETY: no creation flags. Recheck the opened object before using it.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_RDONLY) };
    if fd < 0 {
        return Err(error());
    }
    // SAFETY: take ownership of the successful open exactly once.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata().map_err(|_| READ)?;
    #[cfg(target_os = "macos")]
    let dev = before.st_dev as u64;
    #[cfg(target_os = "linux")]
    let dev = before.st_dev;
    #[cfg(target_pointer_width = "32")]
    let ino = u64::from(before.st_ino);
    #[cfg(target_pointer_width = "64")]
    let ino = before.st_ino;
    if meta.dev() != dev || meta.ino() != ino || !(meta.is_dir() || meta.is_file()) {
        return Err(CHANGED);
    }
    Ok(file)
}

pub(super) fn names(dir: &File, max: usize) -> Result<Vec<String>> {
    names_checked(dir, max, &mut || true)
}

pub(super) fn names_checked(
    dir: &File,
    max: usize,
    allow: &mut dyn FnMut() -> bool,
) -> Result<Vec<String>> {
    struct Stream(*mut libc::DIR);
    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: this guard owns the stream including the duplicate fd.
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
    let fd = dir.try_clone().map_err(|_| READ)?.into_raw_fd();
    let mut names = Vec::new();
    // SAFETY: the stream consumes fd on success. Copy each name before
    // advancing it. Check errno to distinguish EOF from partial enumeration.
    unsafe {
        let raw = libc::fdopendir(fd);
        if raw.is_null() {
            libc::close(fd);
            return Err(READ);
        }
        let stream = Stream(raw);
        loop {
            #[cfg(target_os = "linux")]
            let errno = libc::__errno_location();
            #[cfg(target_os = "macos")]
            let errno = libc::__error();
            *errno = 0;
            let entry = libc::readdir(stream.0);
            if entry.is_null() {
                if *errno != 0 {
                    return Err(READ);
                }
                break;
            }
            let name = CStr::from_ptr((*entry).d_name.as_ptr())
                .to_str()
                .map_err(|_| UNSAFE)?;
            if matches!(name, "." | "..") {
                continue;
            }
            if names.len() >= max || !allow() {
                return Err(QUOTA);
            }
            names.push(name.to_owned());
        }
    }
    Ok(names)
}
