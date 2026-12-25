//! A different, private tree per confirmation. Nothing is redirected to
//! RDPDR. Every object is created relative to a pinned directory, with a
//! protected current-user DACL and kernel delete-on-close, never by name
//! during cleanup. Do not accept volumes without persistent ACLs.
use super::{Item, Result, CHANGED, FAILED};
use crate::service::rdp::{secret, storage, upload::source::clipboard_parent};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::c_void,
    fs::{File, OpenOptions},
    io::Write,
    mem::size_of,
    os::windows::{
        fs::{FileExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, UNICODE_STRING},
    Security::{
        AddAccessAllowedAceEx, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor,
        MakeSelfRelativeSD, SetSecurityDescriptorControl, SetSecurityDescriptorDacl, TokenUser,
        ACL_REVISION, SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{
        GetFileInformationByHandle, GetVolumeInformationByHandleW, BY_HANDLE_FILE_INFORMATION,
        DELETE, FILE_ALL_ACCESS, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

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

fn private_descriptor() -> Result<[u64; 128]> {
    let mut token = null_mut();
    let mut user = [0u64; 128];
    let mut len = 0;
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let sd = std::ptr::from_mut(&mut descriptor).cast();
    let mut acl = [0u64; 64];
    let mut relative = [0u64; 128];
    // SAFETY: aligned buffers outlive the absolute descriptor. The returned
    // self-relative copy includes the SID and ACL, with no stack pointers.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(FAILED);
        }
        let ok = GetTokenInformation(token, TokenUser, user.as_mut_ptr().cast(), 1024, &mut len);
        CloseHandle(token);
        if ok == 0 {
            return Err(FAILED);
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let dacl = acl.as_mut_ptr().cast();
        len = 1024;
        if InitializeAcl(dacl, 512, ACL_REVISION) == 0
            || AddAccessAllowedAceEx(dacl, ACL_REVISION, 0, FILE_ALL_ACCESS, sid) == 0
            || InitializeSecurityDescriptor(sd, 1) == 0
            || SetSecurityDescriptorDacl(sd, 1, dacl, 0) == 0
            || SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
            || MakeSelfRelativeSD(sd, relative.as_mut_ptr().cast(), &mut len) == 0
        {
            return Err(FAILED);
        }
    }
    Ok(relative)
}

fn create(parent: &File, name: &str, dir: bool, security: &[u64; 128]) -> Result<File> {
    if !storage::component(name) {
        return Err(FAILED);
    }
    let mut wide: Vec<_> = name.encode_utf16().collect();
    let size = (wide.len() * 2) as u16;
    let leaf = UNICODE_STRING {
        Length: size,
        MaximumLength: size,
        Buffer: wide.as_mut_ptr(),
    };
    let attrs = Attributes {
        length: size_of::<Attributes>() as u32,
        root: parent.as_raw_handle(),
        name: &leaf,
        flags: 0x40,
        security: security.as_ptr().cast(),
        quality: null(),
    };
    let mut handle = null_mut();
    let mut status = [0; 2];
    let (access, kind) = if dir {
        (FILE_TRAVERSE | FILE_READ_ATTRIBUTES, 1)
    } else {
        (FILE_GENERIC_READ | FILE_GENERIC_WRITE, 0x40)
    };
    // SAFETY: one validated leaf, FILE_CREATE only. Synchronous,
    // FILE_OPEN_REPARSE_POINT, FILE_DELETE_ON_CLOSE, deny write/delete sharing.
    let code = unsafe {
        NtCreateFile(
            &mut handle,
            access | DELETE | SYNCHRONIZE,
            &attrs,
            &mut status,
            null(),
            0,
            FILE_SHARE_READ,
            2,
            kind | 0x20 | 0x00200000 | 0x1000,
            null(),
            0,
        )
    };
    if code != 0 {
        return Err(FAILED);
    }
    // SAFETY: success transferred the sole owned handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn identity(file: &File) -> Result<(u32, u32, u32)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: owned handle and correctly sized writable output.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(FAILED);
    }
    let meta = file.metadata().map_err(|_| FAILED)?;
    if !storage::ordinary(&meta) || (meta.is_file() && info.nNumberOfLinks != 1) {
        return Err(CHANGED);
    }
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

fn verify_path(path: &Path, file: &File) -> Result<()> {
    let found = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|_| CHANGED)?;
    if identity(&found)? != identity(file)? {
        return Err(CHANGED);
    }
    Ok(())
}

struct Entry {
    path: PathBuf,
    file: File,
    size: u64,
    done: u64,
    complete: bool,
    digest: Sha256,
    directory: bool,
}

pub(super) struct Stage {
    // Field order closes child handles before deleting the directory.
    entries: Vec<Entry>,
    dirs: HashMap<String, File>,
    dir: File,
    path: PathBuf,
    _pins: Vec<File>,
}

fn item_path(root: &Path, name: &str) -> Result<PathBuf> {
    let mut path = root.to_owned();
    for part in name.split('\\') {
        if !storage::component(part) {
            return Err(FAILED);
        }
        path.push(part);
    }
    if path.to_str().ok_or(FAILED)?.encode_utf16().count() >= 260 {
        return Err(FAILED);
    }
    Ok(path)
}

impl Stage {
    pub(super) fn new(parent: &Path, items: &[Item]) -> Result<Self> {
        super::super::worker::validate(items)?;
        let pins = clipboard_parent(parent).map_err(|_| FAILED)?;
        let root = pins.last().ok_or(FAILED)?;
        let mut flags = 0;
        // SAFETY: all optional buffers omitted, only volume flags requested.
        if unsafe {
            GetVolumeInformationByHandleW(
                root.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                null_mut(),
                0,
            )
        } == 0
            || flags & 8 == 0
        {
            return Err(FAILED);
        }
        let security = private_descriptor()?;
        // The upload source walker already excludes this reserved namespace.
        let name = format!("ashell-helper-{}", &secret()[..24]);
        let dir = create(root, &name, true, &security)?;
        let path = parent.join(name);
        let mut stage = Self {
            entries: Vec::new(),
            dirs: HashMap::new(),
            dir,
            path,
            _pins: pins,
        };
        verify_path(&stage.path, &stage.dir)?;
        for item in items {
            let parts: Vec<_> = item.name.split('\\').collect();
            let mut parent = stage.dir.try_clone().map_err(|_| FAILED)?;
            let mut parent_path = stage.path.clone();
            let mut prefix = String::new();
            for (i, part) in parts.iter().enumerate() {
                if !prefix.is_empty() {
                    prefix.push('\\');
                }
                prefix.push_str(part);
                let last = i + 1 == parts.len();
                let is_dir = !last || item.kind == super::super::worker::ItemKind::Directory;
                let path = item_path(&parent_path, part)?;
                let file = if is_dir {
                    if let Some(existing) = stage.dirs.get(&prefix) {
                        existing.try_clone().map_err(|_| FAILED)?
                    } else {
                        let created = create(&parent, part, true, &security)?;
                        verify_path(&path, &created)?;
                        stage
                            .dirs
                            .insert(prefix.clone(), created.try_clone().map_err(|_| FAILED)?);
                        created
                    }
                } else {
                    create(&parent, part, false, &security)?
                };
                verify_path(&path, &file)?;
                if last {
                    stage.entries.push(Entry {
                        path,
                        file,
                        size: item.size,
                        done: 0,
                        complete: is_dir,
                        digest: Sha256::new(),
                        directory: is_dir,
                    });
                } else {
                    parent = file;
                    parent_path = path;
                }
            }
        }
        Ok(stage)
    }

    pub(super) fn write(&mut self, index: usize, offset: u64, bytes: &[u8]) -> Result<()> {
        let e = self.entries.get_mut(index).ok_or(FAILED)?;
        if e.directory {
            return if bytes.is_empty() && offset == 0 {
                Ok(())
            } else {
                Err(FAILED)
            };
        }
        if e.complete
            || offset != e.done
            || bytes.len() > 65536
            || (bytes.is_empty() && e.size != 0)
            || bytes.len() as u64 > e.size - e.done
        {
            return Err(FAILED);
        }
        verify_path(&e.path, &e.file)?;
        e.file.write_all(bytes).map_err(|_| FAILED)?;
        e.digest.update(bytes);
        e.done += bytes.len() as u64;
        if e.done == e.size {
            e.file.sync_all().map_err(|_| FAILED)?;
            e.complete = true;
        }
        if e.file.metadata().map_err(|_| FAILED)?.len() != e.done {
            return Err(CHANGED);
        }
        verify_path(&e.path, &e.file)
    }

    // Validate exactly what was received over the private pipe. This is
    // local readback, not a claim about remote durability or policy.
    pub(super) fn readback(&self, guard: &dyn Fn() -> Result<()>) -> Result<()> {
        let mut block = vec![0; 65536];
        for entry in &self.entries {
            guard()?;
            if !entry.complete {
                if entry.directory {
                    continue;
                }
                return Err(FAILED);
            }
            if entry.directory {
                continue;
            }
            let mut digest = Sha256::new();
            let mut pos = 0;
            while pos < entry.size {
                guard()?;
                let n = entry.file.seek_read(&mut block, pos).map_err(|_| FAILED)?;
                if n == 0 || n as u64 > entry.size - pos {
                    return Err(CHANGED);
                }
                digest.update(&block[..n]);
                block[..n].fill(0);
                pos += n as u64;
            }
            if digest.finalize() != entry.digest.clone().finalize() {
                return Err(CHANGED);
            }
        }
        guard()
    }

    pub(super) fn paths(&self) -> Result<Vec<&Path>> {
        verify_path(&self.path, &self.dir)?;
        self.entries
            .iter()
            .map(|e| {
                verify_path(&e.path, &e.file)?;
                if !e.complete
                    || (!e.directory && e.file.metadata().map_err(|_| FAILED)?.len() != e.size)
                {
                    return Err(CHANGED);
                }
                Ok(e.path.as_path())
            })
            .collect()
    }

    pub(super) fn image(&self) -> Result<Option<Vec<u8>>> {
        if self.entries.len() != 1
            || self.entries[0].directory
            || self.entries[0].path.file_name().and_then(|s| s.to_str()) != Some("clipboard.dib")
        {
            return Ok(None);
        }
        let e = &self.entries[0];
        if !e.complete || e.size > 16 * 1024 * 1024 {
            return Err(FAILED);
        }
        let mut bytes = vec![0; e.size as usize];
        let mut pos = 0;
        while pos < bytes.len() {
            let n = e
                .file
                .seek_read(&mut bytes[pos..], pos as u64)
                .map_err(|_| FAILED)?;
            if n == 0 {
                return Err(FAILED);
            }
            pos += n;
        }
        Ok(Some(bytes))
    }
}
