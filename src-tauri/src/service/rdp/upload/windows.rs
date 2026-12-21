//! Walk and enumerate relative to held handles, including during rechecks.
//! Never compose a path for Win32 to re-resolve after validation.
use super::{Access, Identity, Result, CHANGED, QUOTA, READ, UNSAFE};
use std::{
    ffi::c_void,
    fs::{File, Metadata},
    io,
    mem::{offset_of, size_of},
    os::windows::io::{AsRawHandle, FromRawHandle},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_NO_MORE_FILES, HANDLE, STATUS_DELETE_PENDING, STATUS_FILE_IS_A_DIRECTORY,
        STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
        STATUS_REPARSE_POINT_ENCOUNTERED, STATUS_SHARING_VIOLATION, UNICODE_STRING,
    },
    Storage::FileSystem::{
        FileBasicInfo, FileFullDirectoryInfo, GetDriveTypeW, GetFileInformationByHandle,
        GetFileInformationByHandleEx, GetFileType, BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO,
        FILE_FULL_DIR_INFO, FILE_GENERIC_READ, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_TYPE_DISK, SYNCHRONIZE,
    },
};

pub(super) fn split(text: &str) -> Result<(&str, &str)> {
    let path = text.strip_prefix(r"\\?\").unwrap_or(text);
    let bytes = path.as_bytes();
    if bytes.len() <= 3 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" {
        return Err(UNSAFE);
    }
    Ok(path.split_at(3))
}

pub(super) fn root(path: &str) -> Result<File> {
    let wide: Vec<_> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: NUL-terminated drive root. Reject remote and unknown drives.
    if !matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, 2 | 3 | 5 | 6) {
        return Err(UNSAFE);
    }
    super::storage::open_dir(path.as_ref()).map_err(|_| READ)
}

#[repr(C)]
struct Attributes {
    length: u32,
    root: HANDLE,
    name: *const UNICODE_STRING,
    flags: u32,
    security: *const c_void,
    quality: *const c_void,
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
}

pub(super) fn child(parent: &File, leaf: &str, access: Access) -> Result<File> {
    let mut wide: Vec<_> = leaf.encode_utf16().collect();
    let bytes = (wide.len() * 2) as u16;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: wide.as_mut_ptr(),
    };
    let attrs = Attributes {
        length: size_of::<Attributes>() as u32,
        root: parent.as_raw_handle(),
        name: &name,
        flags: 0x40,
        security: null(),
        quality: null(),
    };
    let (rights, share, kind) = match access {
        // Attribute-only opens do not participate in Windows share checks.
        // Keep a data/list pin that allows local edits but denies DELETE.
        Access::Pin => (
            FILE_READ_ATTRIBUTES | 1,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            0,
        ),
        Access::Inspect => (FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE, 0),
        Access::List => (FILE_GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, 1),
        Access::Read => (FILE_GENERIC_READ, FILE_SHARE_READ, 0x40),
    };
    let mut handle = null_mut();
    let mut iosb = [0; 2];
    // SAFETY: single validated component. FILE_OPEN with synchronous I/O,
    // FILE_OPEN_REPARSE_POINT, no delete sharing, no write access. Buffers and
    // parent remain alive through this call. Never follow a reparse point.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            rights | SYNCHRONIZE,
            &attrs,
            &mut iosb,
            null(),
            0,
            share,
            1,
            kind | 0x20 | 0x00200000,
            null(),
            0,
        )
    };
    match result {
        // SAFETY: transfer the one handle returned by a successful open.
        0 => Ok(unsafe { File::from_raw_handle(handle) }),
        STATUS_REPARSE_POINT_ENCOUNTERED => Err(UNSAFE),
        STATUS_FILE_IS_A_DIRECTORY
        | STATUS_NOT_A_DIRECTORY
        | STATUS_DELETE_PENDING
        | STATUS_SHARING_VIOLATION
        | STATUS_OBJECT_NAME_NOT_FOUND
        | STATUS_OBJECT_PATH_NOT_FOUND => Err(CHANGED),
        _ => Err(READ),
    }
}

pub(super) fn identity(file: &File, meta: &Metadata) -> Result<Identity> {
    let handle = file.as_raw_handle();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut basic = FILE_BASIC_INFO::default();
    // SAFETY: live handle, writable buffers with matching types and lengths.
    unsafe {
        if GetFileType(handle) != FILE_TYPE_DISK {
            return Err(UNSAFE);
        }
        if GetFileInformationByHandle(handle, &mut info) == 0
            || GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            ) == 0
        {
            return Err(READ);
        }
    }
    if basic.FileAttributes & 0x400 != 0 || (!meta.is_dir() && info.nNumberOfLinks != 1) {
        return Err(UNSAFE);
    }
    Ok(Identity {
        volume: info.dwVolumeSerialNumber as u64,
        number: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
        change: (basic.ChangeTime, basic.CreationTime),
    })
}

pub(super) fn names(dir: &File, max: usize) -> Result<Vec<String>> {
    names_checked(dir, max, &mut || true)
}

pub(super) fn names_checked(
    dir: &File,
    max: usize,
    allow: &mut dyn FnMut() -> bool,
) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut storage = vec![0u64; 8192];
    loop {
        storage.fill(0);
        let len = std::mem::size_of_val(storage.as_slice());
        // SAFETY: aligned output buffer, pinned directory, matching class.
        if unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                FileFullDirectoryInfo,
                storage.as_mut_ptr().cast(),
                len as u32,
            )
        } == 0
        {
            if io::Error::last_os_error().raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                return Ok(names);
            }
            return Err(READ);
        }
        // SAFETY: initialized byte representation of the entire owned buffer.
        let mut data = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), len) };
        let start = offset_of!(FILE_FULL_DIR_INFO, FileName);
        loop {
            if data.len() < start {
                return Err(READ);
            }
            let number = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap()) as usize;
            let next = number(0);
            let bytes = number(offset_of!(FILE_FULL_DIR_INFO, FileNameLength));
            if bytes == 0 || bytes % 2 != 0 || bytes > 510 || start + bytes > data.len() {
                return Err(UNSAFE);
            }
            let wide: Vec<_> = data[start..start + bytes]
                .chunks_exact(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            let name = String::from_utf16(&wide).map_err(|_| UNSAFE)?;
            if !matches!(name.as_str(), "." | "..") {
                if names.len() >= max || !allow() {
                    return Err(QUOTA);
                }
                names.push(name);
            }
            if next == 0 {
                break;
            }
            if next < start + bytes || next >= data.len() {
                return Err(READ);
            }
            data = &data[next..];
        }
    }
}
