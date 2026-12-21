//! Directory downloads are explicit snapshots. A listing is a manifest, not
//! evidence that the remote copy finished. Never publish a partial archive.
use super::{conflict, denied, quota, storage, storage_error, Drive, Running, Stamp, Task, LIMITS};
use crate::errors::{AppError, AppResult};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Arc,
};
use tokio::sync::watch;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

pub(super) fn changed() -> AppError {
    AppError::Conflict("RDP_SNAPSHOT_CHANGED".into())
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Node {
    directory: bool,
    stamp: Stamp,
    // Device, file id and change time also catch same-size replacements.
    identity: (u64, u64, i64, i64),
}

impl Node {
    pub(super) fn read(file: &File) -> AppResult<Self> {
        let meta = file.metadata().map_err(|_| changed())?;
        if !storage::ordinary(&meta) {
            return Err(denied());
        }
        let directory = meta.is_dir();
        let stamp = if directory {
            storage::entry_stamp(&meta, 0)
        } else {
            storage::stamp(&meta)
        }
        .map_err(|_| denied())?;
        if stamp.size > LIMITS.file {
            return Err(quota());
        }
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        };
        #[cfg(windows)]
        let identity = {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
                BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO,
            };
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            let mut basic = FILE_BASIC_INFO::default();
            // SAFETY: both buffers match the requested information classes and
            // the parent chain and file handle stay open throughout the walk.
            unsafe {
                if GetFileInformationByHandle(file.as_raw_handle(), &mut info) == 0
                    || GetFileInformationByHandleEx(
                        file.as_raw_handle(),
                        FileBasicInfo,
                        (&mut basic as *mut FILE_BASIC_INFO).cast(),
                        std::mem::size_of_val(&basic) as u32,
                    ) == 0
                {
                    return Err(changed());
                }
            }
            if !directory && info.nNumberOfLinks != 1 {
                return Err(denied());
            }
            (
                info.dwVolumeSerialNumber as u64,
                (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64,
                basic.ChangeTime,
                0,
            )
        };
        Ok(Self {
            directory,
            stamp,
            identity,
        })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Tree {
    pub(super) stamp: Stamp,
    pub(super) busy: bool,
    entries: BTreeMap<String, Node>,
}

impl Tree {
    pub(super) fn inspect(
        store: &storage::Storage,
        root: &str,
        count: &mut usize,
    ) -> AppResult<Self> {
        Self::walk(store, root, count, true, |_, _, _| Ok(()))
    }

    fn walk(
        store: &storage::Storage,
        root: &str,
        count: &mut usize,
        _listing: bool,
        mut visit: impl FnMut(&str, &Node, &mut File) -> AppResult<()>,
    ) -> AppResult<Self> {
        store.check_roots()?;
        let mut walker = Walker {
            base: &store.incoming(),
            count,
            total: 0,
            #[cfg(windows)]
            listing: _listing,
            busy: false,
            entries: BTreeMap::new(),
            visit: &mut visit,
        };
        walker.child(&store.download, "", root)?;
        let mut stamp = walker.entries[root].stamp;
        stamp.size = walker.total;
        store.check_roots()?;
        Ok(Self {
            stamp,
            entries: walker.entries,
            busy: walker.busy,
        })
    }

    pub(super) fn budget(&self) -> u64 {
        // Both ZIP headers contain the path. Stored entries never expand.
        self.stamp.size
            + 128
            + self
                .entries
                .keys()
                .map(|p| 256 + 2 * p.len() as u64)
                .sum::<u64>()
    }
}

struct Walker<'a, F> {
    base: &'a Path,
    count: &'a mut usize,
    total: u64,
    #[cfg(windows)]
    listing: bool,
    busy: bool,
    entries: BTreeMap<String, Node>,
    visit: &'a mut F,
}

impl<F: FnMut(&str, &Node, &mut File) -> AppResult<()>> Walker<'_, F> {
    fn child(&mut self, parent: &File, prefix: &str, name: &str) -> AppResult<()> {
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        if !storage::relative(&path, name) {
            return Err(denied());
        }
        *self.count += 1;
        if *self.count > LIMITS.count {
            return Err(quota());
        }
        let full = self.base.join(&path);
        #[cfg(unix)]
        let mut file =
            storage::child_at(parent, name, prefix.is_empty(), false).map_err(|_| changed())?;
        #[cfg(windows)]
        let mut file = {
            use std::os::windows::fs::OpenOptionsExt;
            let _pin = parent;
            // OPEN_REPARSE_POINT deliberately opens the link itself. Denying
            // delete sharing pins every ancestor, denying write sharing also
            // excludes active writers on regular files.
            let meta = std::fs::symlink_metadata(&full).map_err(|_| changed())?;
            if !storage::ordinary(&meta) {
                return Err(denied());
            }
            if meta.is_dir() {
                storage::open_dir(&full)
            } else {
                File::options()
                    .read(true)
                    .share_mode(1)
                    .custom_flags(0x00200000)
                    .open(&full)
                    .or_else(|err| {
                        // A remote writer may deny read access. Metadata-only
                        // access keeps the pending folder visible without ever
                        // reading bytes from an open writer into an archive.
                        if !self.listing || err.raw_os_error() != Some(32) {
                            return Err(err);
                        }
                        self.busy = true;
                        File::options()
                            .access_mode(0x80)
                            .share_mode(3)
                            .custom_flags(0x00200000)
                            .open(&full)
                    })
            }
            .map_err(|_| changed())?
        };
        let node = Node::read(&file)?;
        if prefix.is_empty() && !node.directory {
            return Err(changed());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if node.identity.0 != parent.metadata().map_err(|_| changed())?.dev() {
                return Err(denied());
            }
        }
        self.total += node.stamp.size;
        if self.total > LIMITS.session {
            return Err(quota());
        }
        (self.visit)(&path, &node, &mut file)?;
        if node.directory {
            let mut seen = HashSet::new();
            for child in names(&file, &full, LIMITS.count - *self.count)? {
                if !seen.insert(child.to_lowercase()) {
                    return Err(denied());
                }
                self.child(&file, &path, &child)?;
            }
        }
        if Node::read(&file)? != node {
            return Err(changed());
        }
        self.entries.insert(path, node);
        Ok(())
    }
}

#[cfg(windows)]
fn names(_dir: &File, path: &Path, max: usize) -> AppResult<Vec<String>> {
    let mut result = Vec::new();
    for entry in std::fs::read_dir(path).map_err(|_| changed())? {
        if result.len() >= max {
            return Err(quota());
        }
        result.push(
            entry
                .map_err(|_| changed())?
                .file_name()
                .into_string()
                .map_err(|_| denied())?,
        );
    }
    Ok(result)
}

// Enumerate the pinned directory, never a potentially replaced pathname.
#[cfg(unix)]
fn names(dir: &File, _path: &Path, max: usize) -> AppResult<Vec<String>> {
    use std::{ffi::CStr, os::fd::IntoRawFd};
    struct Handle(*mut libc::DIR);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: fdopendir succeeded and this guard owns its stream.
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
    let fd = dir.try_clone().map_err(storage_error)?.into_raw_fd();
    let mut result = Vec::new();
    // SAFETY: fd is freshly duplicated. On success fdopendir owns it.
    // Copy d_name before advancing the single-threaded directory stream.
    unsafe {
        let raw = libc::fdopendir(fd);
        if raw.is_null() {
            libc::close(fd);
            return Err(changed());
        }
        let handle = Handle(raw);
        loop {
            #[cfg(target_os = "linux")]
            let errno = libc::__errno_location();
            #[cfg(target_os = "macos")]
            let errno = libc::__error();
            *errno = 0;
            let entry = libc::readdir(handle.0);
            if entry.is_null() {
                if *errno != 0 {
                    return Err(changed());
                }
                break;
            }
            let name = CStr::from_ptr((*entry).d_name.as_ptr())
                .to_str()
                .map_err(|_| denied())?;
            if name == "." || name == ".." {
                continue;
            }
            if result.len() >= max {
                return Err(quota());
            }
            result.push(name.to_owned());
        }
    }
    Ok(result)
}

// The cap includes central-directory metadata and seek-back header updates.
struct Limited<'a> {
    file: &'a mut File,
    budget: u64,
    exceeded: bool,
}

impl Write for Limited<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self
            .file
            .stream_position()?
            .saturating_add(buf.len() as u64)
            > self.budget
        {
            self.exceeded = true;
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.file.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
impl Seek for Limited<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

fn check(cancel: &watch::Receiver<bool>) -> AppResult<()> {
    if *cancel.borrow() {
        return Err(conflict());
    }
    Ok(())
}

fn build(
    drive: &Drive,
    root: &str,
    tree: &Tree,
    budget: u64,
    cancel: watch::Receiver<bool>,
) -> AppResult<(File, u64)> {
    check(&cancel)?;
    let mut temp =
        tempfile::NamedTempFile::new_in(drive.storage.private.path()).map_err(storage_error)?;
    let mut out = Limited {
        file: temp.as_file_mut(),
        budget,
        exceeded: false,
    };
    let result = write_archive(&drive.storage, root, tree, &cancel, &mut out);
    if out.exceeded {
        return Err(quota());
    }
    result?;
    check(&cancel)?;
    // Only a read handle survives publication. Unlink even on worker abort.
    let file = File::open(temp.path()).map_err(storage_error)?;
    temp.close().map_err(storage_error)?;
    let total = file.metadata().map_err(storage_error)?.len();
    if total > budget || total < 22 {
        return Err(quota());
    }
    Ok((file, total))
}

fn write_archive(
    store: &storage::Storage,
    root: &str,
    tree: &Tree,
    cancel: &watch::Receiver<bool>,
    out: &mut Limited<'_>,
) -> AppResult<()> {
    let mut zip = ZipWriter::new(out);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let zip_error = |_| storage_error(io::ErrorKind::Other.into());
    let mut buffer = vec![0; 64 * 1024];
    let copied = Tree::walk(store, root, &mut 0, false, |path, node, file| {
        check(cancel)?;
        if tree.entries.get(path) != Some(node) {
            return Err(changed());
        }
        if node.directory {
            zip.add_directory(path, options).map_err(zip_error)?;
        } else {
            zip.start_file(path, options).map_err(zip_error)?;
            let mut left = node.stamp.size;
            while left > 0 {
                check(cancel)?;
                let n = left.min(buffer.len() as u64) as usize;
                file.read_exact(&mut buffer[..n]).map_err(|_| changed())?;
                zip.write_all(&buffer[..n]).map_err(storage_error)?;
                left -= n as u64;
            }
        }
        Ok(())
    })?;
    if copied != *tree {
        return Err(changed());
    }
    zip.finish()
        .map_err(zip_error)?
        .flush()
        .map_err(storage_error)?;
    // Files visited early may have been changed while copying later siblings.
    if Tree::walk(store, root, &mut 0, false, |_, _, _| check(cancel))? != *tree {
        return Err(changed());
    }
    Ok(())
}

pub enum Plan {
    Queued(Value),
    Archive(Archive),
}

pub struct Archive {
    running: Running,
    root: String,
    tree: Arc<Tree>,
    budget: u64,
}

impl Plan {
    pub(super) fn archive(drive: Arc<Drive>, id: String, task: &Task, tree: Arc<Tree>) -> Self {
        Self::Archive(Archive {
            running: Running {
                preparing: true,
                drive,
                id,
                cancel: task.cancel.subscribe(),
            },
            root: task.path.clone(),
            tree,
            budget: task.reserved,
        })
    }

    pub async fn finish(self) -> AppResult<Value> {
        let Archive {
            running,
            root,
            tree,
            budget,
        } = match self {
            Self::Queued(value) => return Ok(value),
            Self::Archive(archive) => archive,
        };
        // The request keeps the guard. Dropping it signals an abandoned
        // snapshot to the worker, which can never publish on its own.
        let drive = running.drive.clone();
        let cancel = running.cancel.clone();
        let worker =
            tokio::task::spawn_blocking(move || build(&drive, &root, &tree, budget, cancel));
        let result = tokio::time::timeout(std::time::Duration::from_secs(110), worker)
            .await
            .map_err(|_| AppError::User("RDP_TRANSFER_TIMEOUT".into()))
            .and_then(|r| r.map_err(|_| AppError::User("RDP_TRANSFER_INTERRUPTED".into())))
            .and_then(|r| r);
        running.update(|task| {
            let (file, total) = result.inspect_err(|err| {
                task.error = Some(match err {
                    AppError::User(s) if s == "RDP_FILE_QUOTA" => "RDP_FILE_QUOTA",
                    AppError::User(s) if s == "RDP_TRANSFER_TIMEOUT" => "RDP_TRANSFER_TIMEOUT",
                    AppError::User(s) if s == "RDP_TRANSFER_INTERRUPTED" => {
                        "RDP_TRANSFER_INTERRUPTED"
                    }
                    AppError::Conflict(_) => "RDP_SNAPSHOT_CHANGED",
                    AppError::Forbidden(_) => "RDP_ACCESS_DENIED",
                    _ => "RDP_FILE_IO",
                });
            })?;
            task.total = total;
            task.reserved = total;
            task.reader = Some(tokio::fs::File::from_std(file));
            task.preparing = false;
            task.status = "queued";
            Ok(task.snapshot(&running.drive.sid, &running.id))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::rdp::files::Start;
    use axum::body::to_bytes;
    use futures_util::StreamExt;
    use std::{fs, path::PathBuf};

    fn source() -> (tempfile::TempDir, Arc<Drive>, PathBuf) {
        let db = tempfile::tempdir().unwrap();
        let drive = Arc::new(Drive::new("snapshot", &db.path().join("db")).unwrap());
        let root = drive.storage.incoming().join("folder");
        fs::create_dir_all(root.join("sub/empty")).unwrap();
        fs::write(root.join("sub/file.txt"), b"verified").unwrap();
        (db, drive, root)
    }
    fn request(id: &str, confirm: bool) -> Start {
        Start::Download {
            file_id: id.into(),
            confirm_snapshot: confirm,
        }
    }
    fn plan(drive: &Arc<Drive>) -> Plan {
        let items = drive.list().unwrap();
        let id = items[0]["fileId"].as_str().unwrap();
        drive.clone().prepare(request(id, true)).unwrap()
    }
    fn task_id(task: &Value) -> String {
        task["transferId"].as_str().unwrap().to_owned()
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn open_writer_is_visible_but_not_ready_for_confirmation() {
        let (_db, d, root) = source();
        let pending = plan(&d);
        let writer = File::options()
            .write(true)
            .open(root.join("sub/file.txt"))
            .unwrap();
        let items = d.list().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["directory"], true);
        assert_eq!(items[0]["size"], 8);
        assert_eq!(items[0]["ready"], false);
        assert!(d
            .clone()
            .prepare(request(items[0]["fileId"].as_str().unwrap(), true))
            .is_err());
        assert!(pending.finish().await.is_err());
        drop(writer);
        assert_eq!(d.list().unwrap()[0]["ready"], true);
    }

    #[tokio::test]
    async fn confirmed_archive_is_frozen_bounded_and_single_use() {
        let (_db, d, root) = source();
        let items = d.list().unwrap();
        assert_eq!(items[0]["size"], 8);
        assert_eq!(items[0]["directory"], true);
        assert_eq!(items[0]["ready"], true);
        let id = items[0]["fileId"].as_str().unwrap();
        assert!(d.clone().prepare(request(id, false)).is_err());
        let pending = plan(&d);
        assert_eq!(d.tasks()[0]["stage"], "snapshot");
        assert!(d.tasks()[0]["bytesTotal"].is_null());
        let task = pending.finish().await.unwrap();
        let tid = task_id(&task);
        assert_eq!(task["status"], "queued");
        assert_eq!(task["bytesDone"], 0);
        fs::write(root.join("sub/file.txt"), b"later").unwrap();
        let (size, body) = d
            .clone()
            .begin_download(tid.clone())
            .unwrap()
            .await
            .unwrap();
        assert_eq!(task["bytesTotal"], size);
        let bytes = to_bytes(body, 4096).await.unwrap();
        assert_eq!(bytes.len() as u64, size);
        let mut zip = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
        assert_eq!(zip.len(), 4);
        assert!(zip.by_name("folder/sub/empty/").unwrap().is_dir());
        let mut text = String::new();
        zip.by_name("folder/sub/file.txt")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "verified");
        assert_eq!(d.tasks()[0]["status"], "completed");
        assert!(d.clone().begin_download(tid).is_err());
        assert_ne!(d.list().unwrap()[0]["fileId"], id);
        assert!(d.clone().prepare(request(id, true)).is_err());
    }

    #[tokio::test]
    async fn changed_contents_or_membership_never_publish_partial_output() {
        let (_db, d, root) = source();
        let pending = plan(&d);
        fs::write(root.join("sub/file.txt"), b"new content").unwrap();
        assert!(matches!(pending.finish().await, Err(AppError::Conflict(_))));
        assert_eq!(d.tasks()[0]["errorCode"], "RDP_SNAPSHOT_CHANGED");
        let pending = plan(&d);
        fs::create_dir(root.join("new")).unwrap();
        assert!(pending.finish().await.is_err());
        let pending = plan(&d);
        fs::remove_file(root.join("sub/file.txt")).unwrap();
        assert!(pending.finish().await.is_err());
        assert!(d
            .index
            .lock()
            .unwrap()
            .tasks
            .values()
            .all(|t| t.status == "failed" && t.reader.is_none() && t.reserved == 0));
        assert!(fs::read_dir(d.storage.private.path()).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".tmp")));
    }

    #[tokio::test]
    async fn cancel_before_during_and_after_archiving_preserves_source() {
        let (_db, d, root) = source();
        fs::write(root.join("large"), vec![7; 150000]).unwrap();
        let pending = plan(&d);
        let id = task_id(&d.tasks()[0]);
        assert_eq!(d.cancel(&id).unwrap()["status"], "canceled");
        assert!(pending.finish().await.is_err());
        let pending = plan(&d);
        drop(pending.finish());
        assert!(d
            .tasks()
            .iter()
            .any(|t| t["errorCode"] == "RDP_TRANSFER_INTERRUPTED"));
        let id = task_id(&plan(&d).finish().await.unwrap());
        assert_eq!(d.cancel(&id).unwrap()["status"], "canceled");
        assert!(d.clone().begin_download(id).is_err());
        let id = task_id(&plan(&d).finish().await.unwrap());
        let (_, body) = d.clone().begin_download(id.clone()).unwrap().await.unwrap();
        let mut stream = body.into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap().len(), 65536);
        assert_eq!(d.cancel(&id).unwrap()["status"], "canceled");
        assert!(d.index.lock().unwrap().tasks[&id].reader.is_none());
        assert!(stream.next().await.unwrap().is_err());
        let id = task_id(&plan(&d).finish().await.unwrap());
        drop(d.clone().begin_download(id.clone()).unwrap());
        assert!(d.index.lock().unwrap().tasks[&id].reader.is_none());
        assert_eq!(d.cancel(&id).unwrap()["status"], "failed");
        let id = task_id(&plan(&d).finish().await.unwrap());
        let (_, body) = d.clone().begin_download(id.clone()).unwrap().await.unwrap();
        drop(body);
        assert_eq!(d.cancel(&id).unwrap()["status"], "failed");
        let pending = plan(&d);
        d.revoke();
        assert!(pending.finish().await.is_err());
        assert!(d
            .index
            .lock()
            .unwrap()
            .tasks
            .values()
            .all(|t| t.reader.is_none() && t.reserved == 0));
        assert_eq!(fs::metadata(root.join("large")).unwrap().len(), 150000);
    }

    #[test]
    fn reject_links_unsafe_names_and_excess_depth() {
        let (db, d, root) = source();
        let outside = db.path().join("outside");
        fs::write(&outside, b"private").unwrap();
        fs::hard_link(&outside, root.join("link")).unwrap();
        assert!(Tree::inspect(&d.storage, "folder", &mut 0).is_err());
        assert!(d.list().unwrap().is_empty());
        fs::remove_file(root.join("link")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("symlink")).unwrap();
            assert!(Tree::inspect(&d.storage, "folder", &mut 0).is_err());
            fs::remove_file(root.join("symlink")).unwrap();
        }
        for name in [
            "..",
            ".",
            "/",
            "a/b",
            "lpt1.txt",
            "bad:ads",
            "C:",
            "trailing.",
        ] {
            assert!(Tree::inspect(&d.storage, name, &mut 0).is_err());
        }
        let mut count = LIMITS.count;
        assert!(Tree::inspect(&d.storage, "folder", &mut count).is_err());
        fs::create_dir_all(root.join("nested/".repeat(16))).unwrap();
        assert!(Tree::inspect(&d.storage, "folder", &mut 0).is_err());
        assert_eq!(fs::read(outside).unwrap(), b"private");
    }

    #[test]
    fn mutation_in_a_directory_during_walk_is_detected() {
        let (_db, d, root) = source();
        let mut changed = false;
        let result = Tree::walk(&d.storage, "folder", &mut 0, false, |path, _, _| {
            if path == "folder/sub/file.txt" {
                fs::write(root.join("added.txt"), b"new").unwrap();
                changed = true;
            }
            Ok(())
        });
        assert!(changed && result.is_err());
    }

    #[test]
    fn cap_applies_to_headers_as_well_as_contents() {
        let mut file = tempfile::tempfile().unwrap();
        let mut out = Limited {
            file: &mut file,
            budget: 5,
            exceeded: false,
        };
        out.write_all(b"12345").unwrap();
        out.seek(SeekFrom::Start(2)).unwrap();
        out.write_all(b"abc").unwrap();
        assert!(out.write_all(b"1").is_err());
        assert!(out.exceeded);
        assert_eq!(file.metadata().unwrap().len(), 5);
    }
}
