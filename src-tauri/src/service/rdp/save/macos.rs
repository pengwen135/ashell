//! macOS only. All named scratch entries live in the private lease. The
//! selected directory receives just one clone of an already anonymous file.
use super::super::{secret, SaveRead, CLEANUP, UNCONFIRMED};
use super::{inspect, Destination, SaveResult, Stage, CHANGED, IO, UNSAFE};
use std::{
    ffi::{CStr, CString},
    fs::File,
    io,
    mem::{size_of, MaybeUninit},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::MetadataExt,
    },
};

// sys/clonefile.h value in x/sys/unix/zerrors_darwin_{amd64,arm64}.go.
// Never request ACL copying. Do not mix copyfile(3) flags with clonefile(2).
const CLONE_NOOWNERCOPY: u32 = 0x2;

pub(in super::super) fn volume_supported(name: &[libc::c_char], flags: u32) -> bool {
    name.starts_with(&[b'a' as _, b'p' as _, b'f' as _, b's' as _, 0])
        && flags & libc::MNT_LOCAL as u32 != 0
        && flags & (libc::MNT_RDONLY | libc::MNT_IGNORE_OWNERSHIP) as u32 == 0
}

pub(super) fn local_apfs(file: &File) -> SaveResult<()> {
    let mut fs = MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: the live fd and the output buffer match fstatfs.
    if unsafe { libc::fstatfs(file.as_raw_fd(), fs.as_mut_ptr()) } != 0 {
        return Err(IO);
    }
    // SAFETY: fstatfs succeeded. Read only the fixed-size type tag and flags.
    let fs = unsafe { fs.assume_init() };
    if !volume_supported(&fs.f_fstypename, fs.f_flags) {
        return Err(UNSAFE);
    }
    // The type tag alone does not grant permission to attempt a clone.
    // Require an explicit, valid interface-capability bit for this mount.
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_CAPABILITIES,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    #[repr(C)]
    struct Volume {
        size: u32,
        caps: libc::vol_capabilities_attr_t,
    }
    let mut result = Volume {
        size: 0,
        caps: libc::vol_capabilities_attr_t {
            capabilities: [0; 4],
            valid: [0; 4],
        },
    };
    // SAFETY: the single fixed-width attribute follows the u32 size field.
    let rc = unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            std::ptr::from_mut(&mut attrs).cast(),
            std::ptr::from_mut(&mut result).cast(),
            size_of::<Volume>(),
            libc::FSOPT_REPORT_FULLSIZE,
        )
    };
    let i = libc::VOL_CAPABILITIES_INTERFACES;
    if rc != 0
        || result.size as usize != size_of::<Volume>()
        || result.caps.valid[i] & result.caps.capabilities[i] & libc::VOL_CAP_INT_CLONE == 0
    {
        return Err(UNSAFE);
    }
    Ok(())
}

pub(in super::super) fn same_volume(src: u64, dst: u64) -> SaveResult<()> {
    if src == dst {
        Ok(())
    } else {
        Err(UNSAFE)
    }
}

fn status(file: &File) -> SaveResult<libc::stat> {
    let mut stat = MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: only use the stat buffer on success.
    if unsafe { libc::fstat(file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(IO);
    }
    Ok(unsafe { stat.assume_init() })
}

// Directory metadata needs fsync, separate from the data file's sync_all.
fn sync_directory(dir: &File) -> SaveResult<()> {
    // SAFETY: the live directory fd is held for the whole call.
    if unsafe { libc::fsync(dir.as_raw_fd()) } != 0 {
        return Err(local_failure(
            io::Error::last_os_error().raw_os_error().unwrap_or(0),
        ));
    }
    Ok(())
}

// Request a single variable-length attribute. Accept only the fixed result
// (length + empty attrreference). Refuse ACL payloads, truncation and unknown
// layouts, without reading any ACL or copying one to the selected directory.
fn no_acl(file: &File) -> SaveResult<()> {
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_EXTENDED_SECURITY,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    #[repr(C)]
    struct ResultBuffer {
        size: u32,
        security: libc::attrreference_t,
    }
    let mut result = ResultBuffer {
        size: 0,
        security: libc::attrreference_t {
            attr_dataoffset: 0,
            attr_length: u32::MAX,
        },
    };
    let len = size_of::<ResultBuffer>();
    // SAFETY: both C buffers live through this synchronous metadata query.
    let rc = unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            std::ptr::from_mut(&mut attrs).cast(),
            std::ptr::from_mut(&mut result).cast(),
            len,
            libc::FSOPT_REPORT_FULLSIZE,
        )
    };
    if rc != 0 || result.size as usize != len || result.security.attr_length != 0 {
        return Err(UNSAFE);
    }
    Ok(())
}

fn clean(file: &File, total: u64) -> SaveResult<()> {
    let s = status(file)?;
    // SAFETY: geteuid has no arguments. A zero-length list query does not
    // dereference the null output pointer or copy attribute contents.
    let uid = unsafe { libc::geteuid() };
    if s.st_mode & libc::S_IFMT != libc::S_IFREG
        || s.st_mode & 0o7777 != 0o600
        || s.st_uid != uid
        || s.st_flags != 0
        || s.st_nlink != 0
        || s.st_size < 0
        || s.st_size as u64 != total
    {
        return Err(UNSAFE);
    }
    if unsafe {
        libc::flistxattr(
            file.as_raw_fd(),
            std::ptr::null_mut(),
            0,
            libc::XATTR_SHOWCOMPRESSION,
        )
    } != 0
    {
        return Err(UNSAFE);
    }
    no_acl(file)
}

// A private entry is always empty while it has a name. Keep the directory
// type separate from Destination so cleanup can never target a user's file.
pub(super) struct LeaseDir(File);
impl LeaseDir {
    fn open(reader: &SaveRead, dest: &Destination) -> SaveResult<Self> {
        Self::from_private(reader.private_dir()?, dest)
    }
    fn from_private(dir: File, dest: &Destination) -> SaveResult<Self> {
        let meta = dir.metadata().map_err(|_| IO)?;
        // SAFETY: geteuid has no arguments.
        if !meta.is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o7777 != 0o700
        {
            return Err(UNSAFE);
        }
        local_apfs(&dir)?;
        same_volume(meta.dev(), dest.dir.metadata().map_err(|_| IO)?.dev())?;
        no_acl(&dir)?;
        let lease = Self(dir);
        lease.check_destination(dest)?;
        Ok(lease)
    }

    // Nothing below this lease is a durable destination. Compare identities
    // rather than spelling: TMPDIR can be aliased and APFS can fold case.
    fn check_destination(&self, dest: &Destination) -> SaveResult<()> {
        let lease = self.0.metadata().map_err(|_| IO)?;
        let mut dir = dest.dir.try_clone().map_err(|_| IO)?;
        let mut current = dir.metadata().map_err(|_| IO)?;
        for _ in dest.path.components() {
            if (current.dev(), current.ino()) == (lease.dev(), lease.ino()) {
                return Err(UNSAFE);
            }
            // Only a fixed parent lookup on held directory fds, bounded by
            // the selected absolute path depth. No caller-supplied traversal.
            dir = super::storage::child_at(&dir, "..", true, false).map_err(|_| CHANGED)?;
            let parent = dir.metadata().map_err(|_| IO)?;
            if parent.dev() != current.dev() || parent.ino() == current.ino() {
                return Ok(());
            }
            current = parent;
        }
        Err(CHANGED)
    }

    fn empty(&self) -> SaveResult<(File, CString)> {
        let name = CString::new(format!(".ashell-save-{}", secret())).map_err(|_| IO)?;
        let flags =
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        // SAFETY: a single random component relative to the verified private
        // directory. mode_t is integer-promoted in the variadic openat call.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags,
                0o600 as libc::c_int,
            )
        };
        if fd < 0 {
            return Err(IO);
        }
        // SAFETY: transfer ownership of the new descriptor exactly once.
        Ok((unsafe { File::from_raw_fd(fd) }, name))
    }

    fn anonymize(&self, file: &File, name: &CString) -> SaveResult<()> {
        let held = status(file).map_err(|_| CLEANUP)?;
        let named = inspect(&self.0, name)
            .map_err(|_| CLEANUP)?
            .ok_or(CLEANUP)?;
        if held.st_dev != named.st_dev
            || held.st_ino != named.st_ino
            || held.st_nlink != 1
            || held.st_size != 0
            || held.st_mode & libc::S_IFMT != libc::S_IFREG
        {
            return Err(CLEANUP);
        }
        // SAFETY: only the private 0700 lease, before a byte of payload is
        // written. No path-based retry. The lease owns any cleanup failure.
        if unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) } != 0
            || status(file).map_err(|_| CLEANUP)?.st_nlink != 0
        {
            return Err(CLEANUP);
        }
        Ok(())
    }

    fn anonymous(&self) -> SaveResult<File> {
        let (file, name) = self.empty()?;
        self.anonymize(&file, &name)?;
        clean(&file, 0)?;
        // Require this volume to reject an occupied leaf for this exact
        // fd-based API. Only disposable, private, empty objects participate.
        let (occupied, name) = self.empty()?;
        let result = clone_into(&file, &self.0, &name);
        self.anonymize(&occupied, &name)?;
        match result {
            Err(libc::EEXIST) => {
                // Refuse volumes without directory sync before publishing.
                sync_directory(&self.0)?;
                Ok(file)
            }
            Err(errno) => Err(local_failure(errno)),
            Ok(()) => Err(UNSAFE),
        }
    }
}

fn clone_into(file: &File, dir: &File, leaf: &CStr) -> Result<(), i32> {
    // SAFETY: both fds remain owned, leaf is a single terminated component.
    // APFS clonefile creates a new entry. No source path, replacement flag,
    // copy fallback or retry (including EINTR) is allowed.
    let result = unsafe {
        libc::fclonefileat(
            file.as_raw_fd(),
            dir.as_raw_fd(),
            leaf.as_ptr(),
            CLONE_NOOWNERCOPY,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}

// Private preflight and directory sync cannot publish a file themselves.
// The caller of post-clone sync handles the already published result.
pub(in super::super) fn local_failure(errno: i32) -> &'static str {
    match super::publication_failure(errno) {
        UNCONFIRMED => IO,
        code => code,
    }
}

impl Destination {
    pub(in super::super) fn mapped_stage(&self, private: &File) -> SaveResult<Stage> {
        self.validate()?;
        let lease = LeaseDir::from_private(private.try_clone().map_err(|_| IO)?, self)?;
        Ok(Stage(lease.anonymous()?, 0, lease))
    }
    pub(in super::super) fn create(&self, reader: &SaveRead, total: u64) -> SaveResult<Stage> {
        self.validate()?;
        let lease = LeaseDir::open(reader, self)?;
        Ok(Stage(lease.anonymous()?, total, lease))
    }
}

impl Stage {
    pub(in super::super) fn mapped_length(&mut self, total: u64) {
        self.1 = total
    }
    pub(in super::super) fn publish(
        &mut self,
        dest: &Destination,
        commit: impl FnOnce() -> SaveResult<()>,
    ) -> SaveResult<()> {
        self.publish_with_sync(dest, commit, sync_directory)
    }

    pub(in super::super) fn publish_with_sync(
        &mut self,
        dest: &Destination,
        commit: impl FnOnce() -> SaveResult<()>,
        sync: impl FnOnce(&File) -> SaveResult<()>,
    ) -> SaveResult<()> {
        clean(&self.0, self.1)?;
        local_apfs(&dest.dir)?;
        same_volume(
            self.0.metadata().map_err(|_| IO)?.dev(),
            dest.dir.metadata().map_err(|_| IO)?.dev(),
        )?;
        self.2.check_destination(dest)?;
        dest.validate()?;
        commit()?;
        clone_into(&self.0, &dest.dir, &dest.leaf).map_err(super::publication_failure)?;
        sync(&dest.dir)
            .and_then(|_| self.confirm_clone(dest))
            .map_err(|_| UNCONFIRMED)
    }

    fn confirm_clone(&self, dest: &Destination) -> SaveResult<()> {
        // After a successful syscall, uncertainty is not success. Do not
        // remove, reopen for writing or retry an entry someone may now own.
        dest.validate_parent()?;
        let result = inspect(&dest.dir, &dest.leaf)?.ok_or(IO)?;
        let source = status(&self.0)?;
        if result.st_mode & libc::S_IFMT != libc::S_IFREG
            || result.st_mode & 0o7777 != 0o600
            || result.st_uid != source.st_uid
            || result.st_dev != source.st_dev
            || result.st_ino == source.st_ino
            || result.st_nlink != 1
            || result.st_size < 0
            || result.st_size as u64 != self.1
        {
            return Err(IO);
        }
        Ok(())
    }
}
