//! All potentially destructive operations are handle-relative. Keep every
//! ancestor open without delete sharing. Existing destinations are never opened
//! for writing, even if the native save dialog offered to replace one.
use super::{secret, storage, target_name, SaveResult, CHANGED, CLEANUP, IO, UNCONFIRMED, UNSAFE};
use std::{
    ffi::c_void,
    fs::File,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle},
    path::{Component, Path, PathBuf, Prefix},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        HANDLE, STATUS_ACCESS_DENIED, STATUS_CANNOT_DELETE, STATUS_DELETE_PENDING,
        STATUS_DIRECTORY_NOT_EMPTY, STATUS_DISK_FULL, STATUS_DISK_QUOTA_EXCEEDED,
        STATUS_FILE_IS_A_DIRECTORY, STATUS_INFO_LENGTH_MISMATCH, STATUS_INVALID_DEVICE_REQUEST,
        STATUS_INVALID_HANDLE, STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER,
        STATUS_MEDIA_WRITE_PROTECTED, STATUS_NAME_TOO_LONG, STATUS_NOT_A_DIRECTORY,
        STATUS_NOT_SAME_DEVICE, STATUS_NOT_SUPPORTED, STATUS_OBJECT_NAME_COLLISION,
        STATUS_OBJECT_NAME_INVALID, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_INVALID,
        STATUS_OBJECT_PATH_NOT_FOUND, STATUS_QUOTA_EXCEEDED, STATUS_REPARSE_POINT_ENCOUNTERED,
        STATUS_SHARING_VIOLATION, UNICODE_STRING,
    },
    Storage::FileSystem::{
        FileDispositionInfo, GetFileInformationByHandle, SetFileInformationByHandle,
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_DISPOSITION_INFO, FILE_GENERIC_WRITE,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        SYNCHRONIZE,
    },
};

// The existing windows-sys features expose the Win32 types but not the WDK
// functions. NtCreateFile and NtSetInformationFile accept a directory handle.
#[repr(C)]
struct Attributes {
    length: u32,
    root: HANDLE,
    name: *const UNICODE_STRING,
    flags: u32,
    security: *const c_void,
    quality: *const c_void,
}
#[repr(C)]
struct Rename {
    replace: u32,
    root: HANDLE,
    bytes: u32,
    name: [u16; 256],
}
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        file: *mut HANDLE,
        access: u32,
        attributes: *const Attributes,
        status: *mut [usize; 2],
        allocation: *const i64,
        flags: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const c_void,
        ea_len: u32,
    ) -> i32;
    fn NtSetInformationFile(
        file: HANDLE,
        status: *mut [usize; 2],
        info: *const c_void,
        len: u32,
        class: u32,
    ) -> i32;
}

enum Open {
    Parent,
    Inspect,
    Create,
}

fn relative(dir: &File, leaf: &str, mode: Open) -> SaveResult<Option<File>> {
    let mut wide: Vec<_> = leaf.encode_utf16().collect();
    if wide.is_empty() || wide.len() > 255 {
        return Err(UNSAFE);
    }
    let bytes = (wide.len() * 2) as u16;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: wide.as_mut_ptr(),
    };
    let attrs = Attributes {
        length: size_of::<Attributes>() as u32,
        root: dir.as_raw_handle(),
        name: &name,
        flags: 0x40, // OBJ_CASE_INSENSITIVE
        security: null(),
        quality: null(),
    };
    let (access, share, disposition, kind) = match mode {
        Open::Parent => (FILE_TRAVERSE, FILE_SHARE_READ | FILE_SHARE_WRITE, 1, 1),
        Open::Inspect => (
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            1,
            0,
        ),
        // The kernel owns cleanup from creation through all staged writes,
        // even on process termination. No recovery scan of the destination.
        Open::Create => (FILE_GENERIC_WRITE | DELETE, 0, 2, 0x40 | 0x1000),
    };
    let mut handle = null_mut();
    let mut status = [0; 2];
    // SAFETY: name is a single component and all backing buffers live through
    // this synchronous call. FILE_OPEN_REPARSE_POINT prevents following links.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &attrs,
            &mut status,
            null(),
            0,
            share,
            disposition,
            kind | 0x20 | 0x00200000,
            null(),
            0,
        )
    };
    match result {
        0 => {
            // SAFETY: ownership of exactly one successfully opened handle.
            Ok(Some(unsafe { File::from_raw_handle(handle) }))
        }
        STATUS_OBJECT_NAME_NOT_FOUND if matches!(mode, Open::Inspect) => Ok(None),
        STATUS_OBJECT_NAME_COLLISION | STATUS_SHARING_VIOLATION => Err(CHANGED),
        STATUS_REPARSE_POINT_ENCOUNTERED => Err(UNSAFE),
        _ => Err(IO),
    }
}

fn info(file: &File) -> SaveResult<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: owned handle and matching output structure.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(IO);
    }
    Ok(info)
}

fn identity(file: &File) -> SaveResult<(u32, u32, u32)> {
    let info = info(file)?;
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

fn parents(path: &Path) -> SaveResult<Vec<File>> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(UNSAFE);
    };
    let (Prefix::Disk(disk) | Prefix::VerbatimDisk(disk)) = prefix.kind() else {
        return Err(UNSAFE);
    };
    if !disk.is_ascii_alphabetic() || parts.next() != Some(Component::RootDir) {
        return Err(UNSAFE);
    }
    let root = storage::open_dir(Path::new(&format!("{}:\\", disk as char))).map_err(|_| UNSAFE)?;
    let mut pins = vec![root];
    for part in parts {
        let Component::Normal(value) = part else {
            return Err(UNSAFE);
        };
        let name = value
            .to_str()
            .filter(|s| storage::component(s))
            .ok_or(UNSAFE)?;
        let file = relative(pins.last().unwrap(), name, Open::Parent)?.ok_or(UNSAFE)?;
        let meta = file.metadata().map_err(|_| IO)?;
        if !meta.is_dir() || !storage::ordinary(&meta) {
            return Err(UNSAFE);
        }
        pins.push(file);
    }
    Ok(pins)
}

pub(super) struct Destination {
    path: PathBuf,
    pins: Vec<File>,
    leaf: String,
    mapped: bool,
}
impl Destination {
    pub(super) fn select(path: PathBuf) -> SaveResult<Self> {
        let leaf = target_name(&path)?.to_owned();
        let path = path.parent().ok_or(UNSAFE)?.to_path_buf();
        let pins = parents(&path)?;
        let target = Self {
            path,
            pins,
            leaf,
            mapped: false,
        };
        target.vacant()?;
        Ok(target)
    }

    pub(super) fn mapped(parent: &File, path: &str, name: &str) -> SaveResult<Self> {
        let target = Self {
            pins: vec![parent.try_clone().map_err(|_| IO)?],
            path: path.into(),
            leaf: name.into(),
            mapped: true,
        };
        target.validate()?;
        Ok(target)
    }
    fn dir(&self) -> &File {
        self.pins.last().unwrap()
    }

    fn vacant(&self) -> SaveResult<()> {
        if let Some(file) = relative(self.dir(), &self.leaf, Open::Inspect)? {
            let meta = file.metadata().map_err(|_| IO)?;
            if !storage::ordinary(&meta) || !meta.is_file() || info(&file)?.nNumberOfLinks != 1 {
                return Err(UNSAFE);
            }
            return Err(CHANGED);
        }
        Ok(())
    }

    pub(super) fn validate(&self) -> SaveResult<()> {
        if self.mapped {
            if !super::super::mapping::check_parent(self.dir(), &self.path) {
                return Err(CHANGED);
            }
            return self.vacant();
        }
        let now = parents(&self.path).map_err(|_| CHANGED)?;
        if self.pins.len() != now.len() {
            return Err(CHANGED);
        }
        for (old, new) in self.pins.iter().zip(now.iter()) {
            if identity(old)? != identity(new)? {
                return Err(CHANGED);
            }
        }
        self.vacant()
    }

    pub(super) fn create(&self) -> SaveResult<Stage> {
        self.validate()?;
        let temp = format!(".ashell-{}.tmp", secret());
        if self.leaf.eq_ignore_ascii_case(&temp) {
            return Err(UNSAFE);
        }
        let file = relative(self.dir(), &temp, Open::Create)?.ok_or(IO)?;
        Ok(Stage {
            file,
            owned: true,
            armed: true,
        })
    }
}

pub(super) struct Stage {
    file: File,
    owned: bool,
    armed: bool,
}

// Only a definite rejection leaves an owned staging file safe to delete.
// In particular, a lost I/O reply can leave this handle naming the final file.
pub(super) fn rename_result(status: i32) -> SaveResult<()> {
    match status {
        0 => Ok(()),
        STATUS_OBJECT_NAME_COLLISION | STATUS_SHARING_VIOLATION => Err(CHANGED),
        STATUS_ACCESS_DENIED
        | STATUS_CANNOT_DELETE
        | STATUS_DELETE_PENDING
        | STATUS_DIRECTORY_NOT_EMPTY
        | STATUS_DISK_FULL
        | STATUS_DISK_QUOTA_EXCEEDED
        | STATUS_FILE_IS_A_DIRECTORY
        | STATUS_INFO_LENGTH_MISMATCH
        | STATUS_INVALID_DEVICE_REQUEST
        | STATUS_INVALID_HANDLE
        | STATUS_INVALID_INFO_CLASS
        | STATUS_INVALID_PARAMETER
        | STATUS_MEDIA_WRITE_PROTECTED
        | STATUS_NAME_TOO_LONG
        | STATUS_NOT_A_DIRECTORY
        | STATUS_NOT_SAME_DEVICE
        | STATUS_NOT_SUPPORTED
        | STATUS_OBJECT_NAME_INVALID
        | STATUS_OBJECT_NAME_NOT_FOUND
        | STATUS_OBJECT_PATH_INVALID
        | STATUS_OBJECT_PATH_NOT_FOUND
        | STATUS_QUOTA_EXCEEDED
        | STATUS_REPARSE_POINT_ENCOUNTERED => Err(IO),
        _ => Err(UNCONFIRMED),
    }
}

impl Stage {
    pub(super) fn file(&mut self) -> &mut File {
        &mut self.file
    }

    pub(super) fn publish(
        &mut self,
        dest: &Destination,
        commit: impl FnOnce() -> SaveResult<()>,
    ) -> SaveResult<()> {
        dest.validate()?;
        if info(&self.file)?.nNumberOfLinks != 1 {
            return Err(CHANGED);
        }
        let mut rename = Rename {
            replace: 0,
            root: dest.dir().as_raw_handle(),
            bytes: 0,
            name: [0; 256],
        };
        for (i, c) in dest.leaf.encode_utf16().enumerate() {
            rename.name[i] = c;
            rename.bytes += 2;
        }
        let mut status = [0; 2];
        commit()?;
        // FileDispositionInformationEx, FILE_DISPOSITION_ON_CLOSE without
        // DELETE clears this handle's FILE_DELETE_ON_CLOSE. Fail closed if
        // the volume cannot disarm it. Never risk deleting a published file.
        let flags = 0x8u32;
        // SAFETY: class 64 takes one ULONG and the same owned handle.
        if unsafe {
            NtSetInformationFile(
                self.file.as_raw_handle(),
                &mut status,
                (&flags as *const u32).cast(),
                size_of::<u32>() as u32,
                64,
            )
        } != 0
        {
            return Err(IO);
        }
        self.armed = false;
        // Disarm Drop before crossing the publication boundary.
        self.owned = false;
        // SAFETY: FILE_RENAME_INFORMATION, class 10. Only the exact open
        // staging file can move. ReplaceIfExists stays FALSE through commit.
        let result = unsafe {
            NtSetInformationFile(
                self.file.as_raw_handle(),
                &mut status,
                (&rename as *const Rename).cast(),
                size_of::<Rename>() as u32,
                10,
            )
        };
        let outcome = rename_result(result);
        self.owned = matches!(outcome, Err(CHANGED | IO));
        outcome
    }

    pub(super) fn discard(&mut self) -> SaveResult<()> {
        if self.owned && !self.armed {
            let info = FILE_DISPOSITION_INFO { DeleteFile: true };
            // SAFETY: mark only this exclusive handle for deletion on close.
            if unsafe {
                SetFileInformationByHandle(
                    self.file.as_raw_handle(),
                    FileDispositionInfo,
                    (&info as *const FILE_DISPOSITION_INFO).cast(),
                    size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            } == 0
            {
                return Err(CLEANUP);
            }
            self.owned = false;
        }
        Ok(())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = self.discard();
    }
}
