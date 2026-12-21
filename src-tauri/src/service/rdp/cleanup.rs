//! Only records in the application's lease directory authorize cleanup.
//! The helper profile and the redirected drive have independent lifetimes.
use super::storage::{open_dir, ordinary, stamp};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const MARK: &str = ".owner";
const DRIVE: &str = "ashell-rdp-";
const SCRATCH: &str = "ashell-helper-";

fn valid_name(name: &str) -> bool {
    [DRIVE, SCRATCH].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|s| s.len() == 24 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    })
}

pub(super) struct Lease {
    record: PathBuf,
    root: PathBuf,
    token: [u8; 32],
    _owner: File,
    _registry: File,
}

impl Lease {
    pub fn register(db: &Path, root: &Path) -> io::Result<Self> {
        let dir = db.with_file_name("rdp-leases");
        fs::create_dir_all(&dir)?;
        let registry = open_dir(&dir)?;
        let name = root
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_name(s))
            .ok_or(io::ErrorKind::InvalidInput)?;
        let record = dir.join(name);
        let token = super::secret();
        let mut create = OpenOptions::new();
        create.create_new(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            create.mode(0o600);
        }
        let _pin = open_dir(root)?;
        let mut marker = create.open(root.join(MARK))?;
        marker.write_all(token.as_bytes())?;
        let mut out = create.open(&record)?;
        if let Err(e) = lock(&out).and_then(|()| out.write_all(token.as_bytes())) {
            let _ = fs::remove_file(record);
            return Err(e);
        }
        Ok(Self {
            record,
            root: root.to_owned(),
            token: token.as_bytes().try_into().unwrap(),
            _owner: out,
            _registry: registry,
        })
    }
}

/// TempDir rolls back failed registration. Once published, even normal Drop
/// must verify the marker and wait for the child's guard to be released.
pub(super) struct LeasedDir(Lease);

impl LeasedDir {
    pub fn scratch(db: &Path) -> io::Result<Self> {
        Self::new(db, SCRATCH)
    }

    pub fn drive(db: &Path) -> io::Result<Self> {
        Self::new(db, DRIVE)
    }

    fn new(db: &Path, prefix: &str) -> io::Result<Self> {
        let temp = tempfile::Builder::new()
            .prefix(prefix)
            .rand_bytes(24)
            .tempdir()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700))?;
        }
        let lease = Lease::register(db, temp.path())?;
        let _ = temp.keep();
        Ok(Self(lease))
    }

    pub fn path(&self) -> &Path {
        &self.0.root
    }

    /// The child gets only a read-only marker handle, never the application's
    /// record or a handle to the directory containing the other leases.
    pub fn child_guard(&self) -> io::Result<File> {
        let mut guard = open_token(&self.path().join(MARK), true)?;
        if read_token(&mut guard)? != self.0.token {
            return Err(io::ErrorKind::InvalidData.into());
        }
        #[cfg(unix)]
        lock(&guard)?;
        Ok(guard)
    }
}

impl Drop for LeasedDir {
    fn drop(&mut self) {
        // A cancelled supervisor may drop before kill_on_drop finishes. In
        // that case keep the record and marker for the next recovery pass.
        let _ = clean(&self.0.record, self.path(), self.0.token);
    }
}

fn lock(file: &File) -> io::Result<()> {
    file.try_lock().map_err(Into::into)
}

fn open_token(path: &Path, child: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = child;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        };
        // A live child allows reads only. Cleanup needs delete sharing but
        // excludes existing readers, so it fails before touching any data.
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(if child {
                FILE_SHARE_READ
            } else {
                FILE_SHARE_DELETE
            });
    }
    let file = options.read(true).open(path)?;
    if stamp(&file.metadata()?)?.size != 32 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        // SAFETY: file owns the live handle and info is an output buffer.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(file)
}

fn read_token(file: &mut File) -> io::Result<[u8; 32]> {
    let mut data = [0; 32];
    file.read_exact(&mut data)?;
    if !data.iter().all(u8::is_ascii_hexdigit) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(data)
}

fn clean(record: &Path, root: &Path, expected: [u8; 32]) -> io::Result<()> {
    if fs::symlink_metadata(root).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return fs::remove_file(record);
    }
    let pin = open_dir(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = pin.metadata()?;
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    let path = root.join(MARK);
    #[cfg(not(windows))]
    let mut marker = open_token(&path, false)?;
    #[cfg(windows)]
    let mut marker = open_token(&path, false).map_err(|e| {
        if e.raw_os_error() == Some(32) {
            // ERROR_SHARING_VIOLATION
            return io::ErrorKind::WouldBlock.into();
        }
        e
    })?;
    #[cfg(unix)]
    lock(&marker)?;
    if read_token(&mut marker)? != expected {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // Keep ownership evidence until all payloads are gone. Never traverse
    // links or mount-point reparse entries in place of a private subtree.
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name() == MARK {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        if !ordinary(&meta) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if meta.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    fs::remove_file(path)?;
    drop(marker);
    drop(pin);
    fs::remove_dir(root)?;
    fs::remove_file(record)
}

fn recover_one(dir: &Path, name: &str) -> io::Result<()> {
    let _registry = open_dir(dir)?;
    let record = dir.join(name);
    let mut owner = open_token(&record, false)?;
    // A different host still owns this session. Never wait for its lock.
    if lock(&owner).is_err() {
        return Ok(());
    }
    let token = read_token(&mut owner)?;
    clean(&record, &std::env::temp_dir().join(name), token)
}

pub fn recover(db: &Path) {
    let dir = db.with_file_name("rdp-leases");
    #[cfg(all(
        feature = "desktop",
        not(test),
        any(target_os = "linux", target_os = "macos")
    ))]
    super::file_clipboard::unix::stage::register(&dir);
    let Ok(_registry) = open_dir(&dir) else {
        return;
    };
    let Ok(records) = fs::read_dir(&dir) else {
        return;
    };
    let mut pending = Vec::new();
    for record in records.flatten() {
        let Ok(name) = record.file_name().into_string() else {
            continue;
        };
        #[cfg(all(
            feature = "desktop",
            not(test),
            any(target_os = "linux", target_os = "macos")
        ))]
        super::file_clipboard::unix::stage::recover(&_registry, &name);
        if valid_name(&name)
            && recover_one(&dir, &name).is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
        {
            pending.push(name);
        }
    }
    if !pending.is_empty() {
        // The old host has exited, but the helper may still be handling EOF.
        // Retry only those records, off the startup path, rechecking all guards.
        let _ = std::thread::Builder::new()
            .name("rdp-cleanup".into())
            .spawn(move || {
                for delay in [50, 150, 400, 1000, 2000] {
                    std::thread::sleep(Duration::from_millis(delay));
                    pending.retain(|name| {
                        recover_one(&dir, name)
                            .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
                    });
                    if pending.is_empty() {
                        break;
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_without_drive_is_private_locked_and_idempotent() {
        let app = tempfile::tempdir().unwrap();
        let db = app.path().join("test.db");
        let scratch = LeasedDir::scratch(&db).unwrap();
        let root = scratch.path().to_owned();
        let record = scratch.0.record.clone();
        let name = root.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(SCRATCH) && valid_name(name));
        assert_eq!(record, app.path().join("rdp-leases").join(name));
        let cache = root.join("profile");
        fs::create_dir(&cache).unwrap();
        fs::write(cache.join("data"), b"sample").unwrap();
        recover(&db);
        assert!(record.is_file() && cache.join("data").is_file());
        assert_eq!(fs::read_dir(record.parent().unwrap()).unwrap().count(), 1);
        drop(scratch);
        recover(&db);
        recover(&db);
        assert!(!root.exists() && !record.exists());
    }

    #[test]
    fn scratch_recovery_rejects_mismatched_or_linked_evidence() {
        let app = tempfile::tempdir().unwrap();
        let db = app.path().join("test.db");
        let scratch = LeasedDir::scratch(&db).unwrap();
        let root = scratch.path().to_owned();
        let record = scratch.0.record.clone();
        let marker = root.join(MARK);
        let token = fs::read(&marker).unwrap();
        let data = root.join("keep");
        fs::write(&data, b"sample").unwrap();
        fs::write(&marker, crate::service::rdp::secret()).unwrap();
        drop(scratch);
        recover(&db);
        assert!(data.exists() && record.exists());
        fs::write(&marker, token).unwrap();
        let alias = app.path().join("alias");
        for file in [&marker, &record] {
            fs::hard_link(file, &alias).unwrap();
            recover(&db);
            assert!(data.exists() && file.exists() && alias.exists());
            fs::remove_file(&alias).unwrap();
        }
        fs::rename(&record, &alias).unwrap();
        recover(&db);
        assert!(data.exists());
        fs::rename(&alias, &record).unwrap();
        recover(&db);
        assert!(!root.exists() && !record.exists());
    }

    #[test]
    fn scratch_recovery_never_follows_a_replaced_root_or_registry() {
        let app = tempfile::tempdir().unwrap();
        let db = app.path().join("test.db");
        let root = tempfile::Builder::new()
            .prefix(SCRATCH)
            .rand_bytes(24)
            .tempdir()
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let lease = Lease::register(&db, root.path()).unwrap();
        let record = lease.record.clone();
        drop(lease);
        let registry = db.with_file_name("rdp-leases");
        let outside = app.path().join("other");
        for path in [root.path(), &registry] {
            fs::rename(path, &outside).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&outside, path).unwrap();
            #[cfg(windows)]
            assert!(std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command",
                    "New-Item -ItemType Junction -Path $env:LINK -Target $env:DEST -ErrorAction Stop | Out-Null"])
                .env("LINK", path).env("DEST", &outside).status().unwrap().success());
            recover(&db);
            assert!(root.path().join(MARK).is_file() && record.is_file());
            if path == registry {
                assert!(LeasedDir::scratch(&db).is_err());
            }
            #[cfg(unix)]
            fs::remove_file(path).unwrap();
            #[cfg(windows)]
            fs::remove_dir(path).unwrap();
            fs::rename(&outside, path).unwrap();
        }
        recover(&db);
        assert!(!root.path().exists() && !record.exists());
    }

    #[test]
    fn invalid_or_missing_roots_do_not_authorize_prefix_cleanup() {
        let app = tempfile::tempdir().unwrap();
        let db = app.path().join("test.db");
        let registry = db.with_file_name("rdp-leases");
        fs::create_dir(&registry).unwrap();
        for name in [
            "ashell-helper-abc123",
            "ashell-helper-01234567890123456789012_",
            "other-012345678901234567890123",
        ] {
            fs::write(registry.join(name), crate::service::rdp::secret()).unwrap();
            recover(&db);
            assert!(registry.join(name).is_file());
        }
        let missing = registry.join(format!("{SCRATCH}{}", &crate::service::rdp::secret()[..24]));
        fs::write(&missing, crate::service::rdp::secret()).unwrap();
        recover(&db);
        assert!(!missing.exists());
    }
}
