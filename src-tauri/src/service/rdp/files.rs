use super::{
    denied, invalid, secret,
    storage::{self, Stamp, Storage},
};
use crate::errors::{AppError, AppResult};
use axum::body::Body;
use bytes::Bytes;
use futures_util::{stream, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    sync::watch,
};

#[cfg(unix)]
mod drive_ready;
mod snapshot;
#[cfg(feature = "desktop")]
#[path = "save/source.rs"]
mod source;
#[cfg(feature = "desktop")]
mod upload;
pub use snapshot::Plan;
use snapshot::Tree;
#[cfg(feature = "desktop")]
pub(super) use source::{SaveRead, SaveSource};
#[cfg(feature = "desktop")]
pub(super) use upload::LocalUpload;

pub(super) fn directories_enabled() -> bool {
    enabled() && std::env::var("ASHELL_RDP_DIRECTORY_DOWNLOAD").as_deref() != Ok("0")
}

struct Limits {
    file: u64,
    session: u64,
    count: usize,
}

fn setting(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0 && n <= default)
        .unwrap_or(default)
}

static LIMITS: LazyLock<Limits> = LazyLock::new(|| {
    // At most eight active sessions, including detached sessions and draining helpers.
    let session = setting("ASHELL_RDP_SESSION_BYTES", 1024 * 1024 * 1024)
        .min(setting("ASHELL_RDP_TOTAL_BYTES", 8 * 1024 * 1024 * 1024) / 8);
    Limits {
        file: setting("ASHELL_RDP_FILE_BYTES", 256 * 1024 * 1024).min(session),
        session,
        count: setting("ASHELL_RDP_FILES", 512) as usize,
    }
});

pub(super) fn limits() -> Value {
    json!({"fileBytes":LIMITS.file,"sessionBytes":LIMITS.session,
        "totalBytes":LIMITS.session*8,"fileCount":LIMITS.count,"concurrency":2})
}

pub(super) fn enabled() -> bool {
    std::env::var("ASHELL_RDP_FILES_ENABLED").as_deref() != Ok("0")
}

pub(super) fn storage_error(_: io::Error) -> AppError {
    AppError::User("RDP_FILE_IO: check space, permissions and open files".into())
}

fn quota() -> AppError {
    AppError::User("RDP_FILE_QUOTA".into())
}

fn conflict() -> AppError {
    AppError::Conflict("RDP_FILE_NOT_READY".into())
}

#[derive(Deserialize)]
#[serde(tag = "direction", rename_all = "lowercase", deny_unknown_fields)]
pub enum Start {
    Upload {
        name: String,
        size: u64,
        #[serde(rename = "relativePath")]
        relative_path: Option<String>,
    },
    Download {
        #[serde(rename = "fileId")]
        file_id: String,
        #[serde(default, rename = "confirmSnapshot")]
        confirm_snapshot: bool,
    },
}

struct Entry {
    #[cfg(unix)]
    proof: Option<drive_ready::Proof>,
    #[cfg(feature = "desktop")]
    identity: Option<snapshot::Node>,
    id: String,
    stamp: Stamp,
    tree: Option<Arc<Tree>>,
    ready: bool,
}

struct Task {
    ordinal: usize,
    #[cfg(feature = "desktop")]
    saved_locally: bool,
    #[cfg(unix)]
    proof: Option<drive_ready::Proof>,
    #[cfg(feature = "desktop")]
    origin: Option<source::Origin>,
    #[cfg(feature = "desktop")]
    committing: bool,
    // Uploads switch from the requested to the published relative path in
    // the same critical section as completion. Downloads keep their source.
    path: String,
    source: Option<Stamp>,
    // Keep an idle download handle in the task so cancellation closes it
    // even if a stalled HTTP client never polls the response body again.
    reader: Option<File>,
    preparing: bool,
    reserved: u64,
    total: u64,
    done: u64,
    status: &'static str,
    error: Option<&'static str>,
    cancel: watch::Sender<bool>,
}

impl Task {
    // Called under the index lock after Running::update checked this phase.
    // Readers must never see a running task with a terminal upload error.
    fn fail(&mut self, code: &'static str) {
        self.reader = None;
        self.reserved = 0;
        self.status = "failed";
        self.error = Some(code);
        self.cancel.send_replace(true);
    }

    fn stop(&mut self) {
        #[cfg(feature = "desktop")]
        if self.committing {
            return;
        }
        if matches!(self.status, "queued" | "running") {
            self.reader = None;
            self.reserved = 0;
            self.status = "canceled";
            self.error = None;
            self.cancel.send_replace(true);
        }
    }

    fn snapshot(&self, sid: &str, id: &str) -> Value {
        let upload = self.source.is_none();
        let stage = if self.preparing {
            "snapshot"
        } else {
            match (upload, self.status) {
                (true, "completed") => "placed",
                #[cfg(feature = "desktop")]
                (false, "completed") if self.saved_locally => "savedLocally",
                (false, "completed") => "sentToBrowser",
                (true, _) => "upload",
                _ => "download",
            }
        };
        let mut result = json!({"transferId":id,"sid":sid,"direction":if upload {"upload"} else {"download"},
            "stage":stage,"bytesDone":self.done,"bytesTotal":(!self.preparing).then_some(self.total),
            "status":self.status,"errorCode":self.error});
        if stage == "placed" {
            result["placedPath"] = self.path.as_str().into();
        }
        result
    }
}

#[derive(Default)]
struct Index {
    revoked: bool,
    next: usize,
    usage: Usage,
    tasks: HashMap<String, Task>,
    incoming: HashMap<String, Entry>,
}

// Terminal history is independent of both disk usage and admission order.
const HISTORY: usize = 512;

impl Index {
    fn active(&self) -> impl Iterator<Item = &Task> {
        self.tasks
            .values()
            .filter(|t| matches!(t.status, "running" | "queued"))
    }

    fn reserved(&self) -> u64 {
        self.active()
            .map(|t| {
                if t.source.is_none() {
                    t.total
                } else {
                    t.reserved
                }
            })
            .sum()
    }

    fn over_budget(&self) -> bool {
        self.usage.bytes.saturating_add(self.reserved()) > LIMITS.session
            || self.usage.files + self.active().filter(|t| t.source.is_none()).count()
                > LIMITS.count
    }

    fn prune(&mut self) {
        while self.tasks.len() >= HISTORY + LIMITS.count {
            let Some(id) = self
                .tasks
                .iter()
                .filter(|(_, t)| !matches!(t.status, "running" | "queued"))
                .min_by_key(|(_, t)| t.ordinal)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            self.tasks.remove(&id);
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Usage {
    files: usize,
    dirs: usize,
    visited: usize,
    bytes: u64,
    warning: Option<&'static str>,
}

impl Usage {
    fn warn(&mut self, code: &'static str) {
        if self.warning.is_none() || code == "RDP_DRIVE_LIMIT" {
            self.warning = Some(code);
        }
    }

    // Only descend into ordinary directories. Keep every ancestor pinned
    // during the bounded walk. A bad item never terminates its siblings.
    fn walk(&mut self, path: &std::path::Path, depth: usize) {
        let Ok(_pin) = storage::open_dir(path) else {
            return self.warn("RDP_FILE_UNSAFE");
        };
        let Ok(entries) = std::fs::read_dir(path) else {
            return self.warn("RDP_FILE_IO");
        };
        for result in entries {
            self.visited += 1;
            if self.visited > 2 * LIMITS.count + 2
                || self.files > LIMITS.count
                || self.dirs > LIMITS.count + 2
            {
                return self.warn("RDP_DRIVE_LIMIT");
            }
            let Ok(entry) = result else {
                self.warn("RDP_FILE_IO");
                continue;
            };
            if !entry.file_name().to_str().is_some_and(storage::component) {
                // Still charge the object even if the UI cannot name it.
                self.warn("RDP_FILE_UNSAFE");
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                self.warn("RDP_FILE_IO");
                continue;
            };
            if !storage::ordinary(&meta) || !(meta.is_file() || meta.is_dir()) {
                self.warn("RDP_FILE_UNSAFE");
                continue;
            }
            if meta.is_dir() {
                self.dirs += 1;
                if depth >= 17 || self.dirs > LIMITS.count + 2 {
                    self.warn("RDP_DRIVE_LIMIT");
                } else {
                    self.walk(&entry.path(), depth + 1);
                }
            } else {
                self.files += 1;
                self.bytes = self.bytes.saturating_add(meta.len());
                if meta.len() > LIMITS.file
                    || self.files > LIMITS.count
                    || self.bytes > LIMITS.session
                {
                    self.warn("RDP_DRIVE_LIMIT");
                } else if storage::stamp(&meta).is_err() {
                    self.warn("RDP_FILE_UNSAFE");
                }
            }
        }
    }
}

pub struct Drive {
    #[cfg(unix)]
    close_gate: Mutex<drive_ready::Gate>,
    sid: String,
    storage: Storage,
    index: Mutex<Index>,
    scan: Mutex<()>,
}

impl Drive {
    pub fn new(sid: &str, db: &std::path::Path) -> AppResult<Self> {
        if !enabled() {
            return Err(denied());
        }
        let storage = Storage::new(db).map_err(storage_error)?;
        Ok(Self {
            #[cfg(unix)]
            close_gate: Mutex::default(),
            sid: sid.into(),
            storage,
            index: Mutex::default(),
            scan: Mutex::new(()),
        })
    }

    pub(super) fn child_guard(&self) -> io::Result<std::fs::File> {
        self.storage.private.child_guard()
    }

    // Called with scan held, serialized with publication. Disk accounting
    // survives history eviction, and deleting a file returns its capacity.
    fn measure(&self) -> AppResult<Usage> {
        self.storage.check_roots()?;
        let mut usage = Usage::default();
        // The shared root and both direction roots must remain accessible.
        // Individual descendant failures are handled by the bounded walk.
        for path in [
            self.storage.shared.clone(),
            self.storage.incoming(),
            self.storage.shared.join("上传"),
        ] {
            std::fs::read_dir(path).map_err(storage_error)?;
        }
        usage.walk(&self.storage.shared, 0);
        self.storage.check_roots()?;
        let mut index = self.index.lock().unwrap();
        if index.revoked {
            return Err(denied());
        }
        index.usage = usage;
        if index.over_budget() {
            usage.warn("RDP_DRIVE_LIMIT");
        }
        Ok(usage)
    }

    pub(super) fn audit(&self) -> AppResult<Option<&'static str>> {
        let _scan = self.scan.lock().unwrap();
        if self.revoked() {
            return Err(denied());
        }
        let usage = self.measure()?;
        if usage.bytes >= LIMITS.session {
            return Ok(Some("RDP_DRIVE_LIMIT"));
        }
        #[cfg(unix)]
        if usage.warning.is_none()
            && usage.files != 0
            && !self.close_gate.lock().unwrap().available()
            && std::fs::read_dir(self.storage.incoming())
                .map_err(storage_error)?
                .take(LIMITS.count)
                .flatten()
                .any(|e| e.file_type().is_ok_and(|t| t.is_file()))
        {
            return Ok(Some("RDP_FILE_NOT_READY"));
        }
        Ok(usage.warning)
    }

    pub fn path(&self) -> AppResult<&str> {
        self.storage.shared.to_str().ok_or_else(invalid)
    }

    pub(super) fn revoked(&self) -> bool {
        self.index.lock().unwrap().revoked
    }

    pub fn revoke(&self) {
        let mut index = self.index.lock().unwrap();
        index.revoked = true;
        #[cfg(unix)]
        self.close_gate.lock().unwrap().disable();
        for task in index.tasks.values_mut() {
            task.stop();
        }
    }

    #[cfg(all(test, not(unix)))]
    pub fn mark_ready(&self, name: &str) {
        // Windows derives eligibility from the exclusive read open.
        self.storage.open(name).unwrap();
    }

    pub fn list(&self) -> AppResult<Vec<Value>> {
        let _scan = self.scan.lock().unwrap();
        self.measure()?;
        let mut found = Vec::new();
        let mut count = 0;
        let mut total = 0u64;
        for (i, entry) in std::fs::read_dir(self.storage.incoming())
            .map_err(storage_error)?
            .enumerate()
        {
            if i >= LIMITS.count * 2 + 2 {
                break;
            }
            let Ok(entry) = entry else { continue };
            let mut candidate = count;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !storage::component(&name) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if !storage::ordinary(&meta) {
                continue;
            }
            let (stamp, tree) = if meta.is_dir() && directories_enabled() {
                // A directory is eligible for explicit snapshot confirmation.
                // It has no file-close signal and is never treated as complete.
                match Tree::inspect(&self.storage, &name, &mut candidate) {
                    Ok(tree) => (tree.stamp, Some(Arc::new(tree))),
                    Err(_) => continue,
                }
            } else {
                let Ok(stamp) = storage::stamp(&meta) else {
                    continue;
                };
                candidate += 1;
                if stamp.size > LIMITS.file {
                    continue;
                }
                (stamp, None)
            };
            if total.saturating_add(stamp.size) > LIMITS.session || candidate > LIMITS.count {
                continue;
            }
            count = candidate;
            total += stamp.size;
            #[cfg(feature = "desktop")]
            let mut identity = None;
            #[cfg(not(feature = "desktop"))]
            let identity = ();
            #[cfg(unix)]
            let mut object = None;
            let readable = tree.is_some()
                || self.storage.open(&name).is_ok_and(|(_file, s)| {
                    #[cfg(unix)]
                    {
                        object = drive_ready::Object::read(&name, &_file);
                    }
                    #[cfg(feature = "desktop")]
                    {
                        identity = snapshot::Node::read(&_file).ok();
                    }
                    s == stamp
                });
            #[cfg(unix)]
            let readable = readable.then_some(object).flatten();
            found.push((name, stamp, tree, readable, identity));
        }
        self.storage.check_roots()?;
        let mut index = self.index.lock().unwrap();
        if index.revoked {
            return Err(denied());
        }
        #[cfg(unix)]
        let proofs = self.close_gate.lock().unwrap().snapshot();
        let mut result = Vec::new();
        let mut next = HashMap::new();
        for (name, stamp, tree, readable, _identity) in found {
            #[cfg(unix)]
            let proof = readable.and_then(|object| object.proof_in(&proofs));
            let ready = match &tree {
                Some(tree) => !tree.busy,
                #[cfg(unix)]
                None => proof.is_some(),
                #[cfg(not(unix))]
                None => cfg!(windows) && readable,
            };
            let id = index
                .incoming
                .get(&name)
                .filter(|e| {
                    #[cfg(unix)]
                    if e.proof != proof {
                        return false;
                    }
                    e.stamp == stamp && e.tree == tree
                })
                .map(|e| e.id.clone())
                .unwrap_or_else(secret);
            let mut row = json!({"fileId":id,"name":name,"size":stamp.size,"ready":ready});
            if tree.is_some() {
                row["directory"] = true.into();
            }
            result.push(row);
            next.insert(
                name,
                Entry {
                    #[cfg(unix)]
                    proof,
                    #[cfg(feature = "desktop")]
                    identity: _identity,
                    id,
                    stamp,
                    tree,
                    ready,
                },
            );
        }
        index.incoming = next;
        Ok(result)
    }

    // Admission is synchronous and fenced by the current view. All archive
    // I/O takes place afterwards on the blocking pool.
    pub fn prepare(self: Arc<Self>, req: Start) -> AppResult<Plan> {
        let mut index = self.index.lock().unwrap();
        if index.revoked {
            return Err(denied());
        }
        if index.active().count() >= LIMITS.count || index.next == usize::MAX {
            return Err(quota());
        }
        let mut tree = None;
        #[cfg(unix)]
        let mut proof = None;
        #[cfg(feature = "desktop")]
        let origin = source::Origin::from_request(&req, &index);
        let used = index.usage.bytes.saturating_add(index.reserved());
        let budget = LIMITS.session.saturating_sub(used);
        let (path, total, source) = match req {
            Start::Upload {
                name,
                size,
                relative_path,
            } => {
                let path = relative_path.unwrap_or_else(|| name.clone());
                if !storage::relative(&path, &name) {
                    return Err(invalid());
                }
                if size > LIMITS.file
                    || size > budget
                    || index.usage.warning.is_some()
                    || index.usage.files + index.active().filter(|t| t.source.is_none()).count()
                        >= LIMITS.count
                {
                    return Err(quota());
                }
                (path, size, None)
            }
            Start::Download {
                file_id,
                confirm_snapshot,
            } => {
                let (name, entry) = index
                    .incoming
                    .iter()
                    .find(|(_, e)| e.id == file_id && e.ready)
                    .ok_or_else(|| {
                        if confirm_snapshot {
                            snapshot::changed()
                        } else {
                            conflict()
                        }
                    })?;
                if confirm_snapshot != entry.tree.is_some()
                    || (confirm_snapshot && !directories_enabled())
                {
                    return Err(denied());
                }
                tree = entry.tree.clone();
                #[cfg(unix)]
                if tree.is_none() {
                    self.check_proof(name, entry.proof)?;
                    proof = entry.proof;
                }
                (name.clone(), entry.stamp.size, Some(entry.stamp))
            }
        };
        let id = secret();
        let mut task = Task {
            #[cfg(feature = "desktop")]
            saved_locally: false,
            ordinal: index.next,
            #[cfg(unix)]
            proof,
            #[cfg(feature = "desktop")]
            origin,
            #[cfg(feature = "desktop")]
            committing: false,
            path,
            source,
            total,
            done: 0,
            status: "queued",
            error: None,
            cancel: watch::channel(false).0,
            preparing: false,
            reader: None,
            reserved: 0,
        };
        let plan = if let Some(tree) = tree {
            if index
                .tasks
                .values()
                .filter(|t| t.status == "running")
                .count()
                >= 2
            {
                return Err(AppError::Conflict("RDP_TRANSFER_LIMIT".into()));
            }
            if index.usage.warning.is_some() {
                return Err(quota());
            }
            if tree.stamp.size + 22 > budget {
                return Err(quota());
            }
            task.status = "running";
            task.preparing = true;
            task.reserved = tree.budget().min(budget);
            Plan::archive(self.clone(), id.clone(), &task, tree)
        } else {
            Plan::Queued(task.snapshot(&self.sid, &id))
        };
        index.prune();
        index.next += 1;
        index.tasks.insert(id, task);
        Ok(plan)
    }

    #[cfg(test)]
    pub fn start(self: &Arc<Self>, req: Start) -> AppResult<Value> {
        self.list()?;
        match self.clone().prepare(req)? {
            Plan::Queued(value) => Ok(value),
            _ => Err(invalid()),
        }
    }

    pub fn tasks(&self) -> Vec<Value> {
        self.index
            .lock()
            .unwrap()
            .tasks
            .iter()
            .map(|(id, t)| t.snapshot(&self.sid, id))
            .collect()
    }

    pub fn cancel(&self, id: &str) -> AppResult<Value> {
        let mut index = self.index.lock().unwrap();
        let task = index.tasks.get_mut(id).ok_or_else(denied)?;
        task.stop();
        Ok(task.snapshot(&self.sid, id))
    }

    fn begin(self: &Arc<Self>, id: String, upload: bool) -> AppResult<Running> {
        self.claim(id, upload, |_| Ok(()))
    }

    fn claim(
        self: &Arc<Self>,
        id: String,
        upload: bool,
        check: impl FnOnce(&Task) -> AppResult<()>,
    ) -> AppResult<Running> {
        let mut index = self.index.lock().unwrap();
        if index.revoked {
            return Err(denied());
        }
        if index
            .tasks
            .values()
            .filter(|t| t.status == "running")
            .count()
            >= 2
        {
            return Err(AppError::Conflict("RDP_TRANSFER_LIMIT".into()));
        }
        let task = index.tasks.get_mut(&id).ok_or_else(denied)?;
        if task.status != "queued" || upload != task.source.is_none() {
            return Err(conflict());
        }
        check(task)?;
        #[cfg(unix)]
        if self.check_task(task).is_err() {
            task.fail("RDP_SNAPSHOT_CHANGED");
            return Err(conflict());
        }
        task.status = "running";
        Ok(Running {
            preparing: false,
            drive: self.clone(),
            id,
            cancel: task.cancel.subscribe(),
        })
    }

    // Claim the queued transfer while the caller still owns the session.
    // The returned future uses only the running task, not the control token.
    pub fn begin_upload(
        self: Arc<Self>,
        id: String,
        body: Body,
    ) -> AppResult<impl std::future::Future<Output = AppResult<Value>> + Send> {
        let running = self.begin(id, true)?;
        Ok(self.stream_upload(running, body))
    }

    #[cfg(test)]
    pub async fn upload(self: Arc<Self>, id: String, body: Body) -> AppResult<Value> {
        self.begin_upload(id, body)?.await
    }

    async fn stream_upload(self: Arc<Self>, mut running: Running, body: Body) -> AppResult<Value> {
        let temp = running.create_upload(self.storage.private.path())?;
        let (file, path) = temp.into_parts();
        running
            .write_upload(File::from_std(file), body, Duration::from_secs(60))
            .await?;
        // Keep Running in this future. Abandonment marks the job failed
        // while the blocking worker is still waiting for the scan lock.
        let id = running.id.clone();
        tokio::task::spawn_blocking(move || self.finish_upload(&id, path))
            .await
            .map_err(|_| conflict())?
    }

    fn finish_upload(&self, id: &str, path: tempfile::TempPath) -> AppResult<Value> {
        let _scan = self.scan.lock().unwrap();
        self.measure()?;
        let mut index = self.index.lock().unwrap();
        let blocked = index.usage.warning.is_some() || index.over_budget();
        let task = index.tasks.get_mut(id).ok_or_else(denied)?;
        if task.status != "running" || task.preparing {
            return Err(conflict());
        }
        let result = (|| {
            if blocked {
                task.fail("RDP_FILE_QUOTA");
                return Err(quota());
            }
            if task.done != task.total {
                task.fail("RDP_LENGTH_MISMATCH");
                return Err(invalid());
            }
            task.path = match self.storage.publish(&path, &task.path) {
                Ok(placed) => placed,
                Err(err) => {
                    task.fail(match &err {
                        AppError::Conflict(code) if code == storage::NAME_CONFLICT => {
                            storage::NAME_CONFLICT
                        }
                        _ => "RDP_FILE_IO",
                    });
                    return Err(err);
                }
            };
            task.status = "completed";
            Ok(task.snapshot(&self.sid, id))
        })()?;
        // Remove the private link before the next scan can observe it.
        drop(path);
        let bytes = task.total;
        index.usage.files += 1;
        index.usage.bytes += bytes;
        Ok(result)
    }

    pub fn begin_download(
        self: Arc<Self>,
        id: String,
    ) -> AppResult<impl std::future::Future<Output = AppResult<(u64, Body)>> + Send> {
        let running = self.begin(id, false)?;
        Ok(async move {
            tokio::task::spawn_blocking(move || self.download(running))
                .await
                .map_err(|_| conflict())?
        })
    }

    fn download(self: Arc<Self>, running: Running) -> AppResult<(u64, Body)> {
        let (total, expected) = self.open_download(&running)?;
        Self::stream_download(running, total, expected)
    }

    fn open_download(&self, running: &Running) -> AppResult<(u64, Option<Stamp>)> {
        let (name, expected, archive, total) = running.update(|t| {
            Ok((
                t.path.clone(),
                t.source.unwrap(),
                t.reader.is_some(),
                t.total,
            ))
        })?;
        if archive {
            return Ok((total, None));
        }
        self.list()?;
        if !self
            .index
            .lock()
            .unwrap()
            .incoming
            .get(&name)
            .is_some_and(|e| e.ready && e.stamp == expected)
        {
            return Err(conflict());
        }
        let (file, stamp) = self.storage.open(&name)?;
        if expected != stamp {
            return Err(conflict());
        }
        running.update(|t| {
            #[cfg(unix)]
            if t.proof.is_none() || self.close_proof(&name, &file) != t.proof {
                t.error = Some("RDP_SNAPSHOT_CHANGED");
                return Err(conflict());
            }
            t.reader = Some(File::from_std(file));
            Ok(())
        })?;
        Ok((stamp.size, Some(stamp)))
    }

    fn stream_download(
        running: Running,
        size: u64,
        expected: Option<Stamp>,
    ) -> AppResult<(u64, Body)> {
        if size == 0 {
            running.update(|t| {
                #[cfg(unix)]
                running.check_download(t)?;
                t.reader = None;
                t.status = "completed";
                Ok(())
            })?;
            return Ok((0, Body::empty()));
        }
        let stream = stream::try_unfold((running, size), move |(running, left)| async move {
            let aborted = || io::Error::from(io::ErrorKind::Interrupted);
            if left == 0 {
                return Ok(None);
            }
            let mut file = running
                .update(|t| {
                    #[cfg(unix)]
                    running.check_download(t)?;
                    t.reader.take().ok_or_else(conflict)
                })
                .map_err(|_| aborted())?;
            let mut buf = vec![0; left.min(64 * 1024) as usize];
            file.read_exact(&mut buf).await?;
            let remaining = left - buf.len() as u64;
            if remaining == 0 {
                if let Some(stamp) = expected {
                    if storage::stamp(&file.metadata().await?)? != stamp {
                        return Err(aborted());
                    }
                }
            }
            running
                .update(|t| {
                    #[cfg(unix)]
                    running.check_download(t)?;
                    t.done += buf.len() as u64;
                    if remaining == 0 {
                        t.status = "completed";
                        t.reserved = 0;
                    } else {
                        t.reader = Some(file);
                    }
                    Ok(())
                })
                .map_err(|_| aborted())?;
            Ok(Some((Bytes::from(buf), (running, remaining))))
        });
        Ok((size, Body::from_stream(stream)))
    }
}

// A dropped HTTP future / response stream must not leave the task marked running.
struct Running {
    // Snapshot preparation and streaming share an ID but have distinct guards.
    preparing: bool,
    drive: Arc<Drive>,
    id: String,
    cancel: watch::Receiver<bool>,
}

impl Running {
    #[cfg(unix)]
    fn check_download(&self, task: &mut Task) -> AppResult<()> {
        self.drive
            .check_task(task)
            .inspect_err(|_| task.error = Some("RDP_SNAPSHOT_CHANGED"))
    }

    // If cancellation already won, update returns the usual 409 and leaves
    // the terminal snapshot untouched, even for a late disk error.
    fn fail_upload<T>(&self, code: &'static str, response: AppError) -> AppResult<T> {
        self.update(|task| {
            task.fail(code);
            Err(response)
        })
    }

    fn upload_io<T>(&self, result: io::Result<T>) -> AppResult<T> {
        match result {
            Ok(value) => Ok(value),
            Err(err) => self.fail_upload("RDP_FILE_IO", storage_error(err)),
        }
    }

    fn create_upload(&self, dir: &std::path::Path) -> AppResult<tempfile::NamedTempFile> {
        self.upload_io(tempfile::NamedTempFile::new_in(dir))
    }

    async fn write_upload(&mut self, mut file: File, body: Body, idle: Duration) -> AppResult<()> {
        let mut stream = body.into_data_stream();
        loop {
            let item = tokio::select! {
                biased;
                _ = self.cancel.changed() => return Err(conflict()),
                result = tokio::time::timeout(idle, stream.next()) => result,
            };
            let bytes = match item {
                Ok(Some(Ok(bytes))) => bytes,
                Ok(None) => break,
                Ok(Some(Err(_))) => {
                    return self.fail_upload(
                        "RDP_TRANSFER_INTERRUPTED",
                        AppError::User("RDP_UPLOAD_INTERRUPTED".into()),
                    )
                }
                Err(_) => {
                    return self.fail_upload(
                        "RDP_TRANSFER_TIMEOUT",
                        AppError::User("RDP_TRANSFER_TIMEOUT".into()),
                    )
                }
            };
            self.check_chunk(bytes.len())?;
            self.upload_io(file.write_all(&bytes).await)?;
            self.advance(bytes.len())?;
        }
        self.upload_io(file.flush().await)
    }

    fn check_chunk(&self, len: usize) -> AppResult<()> {
        self.update_checked(true, |task, blocked| {
            if blocked || len as u64 > task.total - task.done {
                task.fail("RDP_FILE_QUOTA");
                return Err(quota());
            }
            Ok(())
        })
    }

    fn advance(&self, len: usize) -> AppResult<u64> {
        self.update(|task| {
            task.done += len as u64;
            Ok(task.done)
        })
    }

    fn update<T>(&self, op: impl FnOnce(&mut Task) -> AppResult<T>) -> AppResult<T> {
        self.update_checked(false, |t, _| op(t))
    }

    fn update_checked<T>(
        &self,
        upload: bool,
        op: impl FnOnce(&mut Task, bool) -> AppResult<T>,
    ) -> AppResult<T> {
        let mut index = self.drive.index.lock().unwrap();
        let blocked = upload && (index.usage.warning.is_some() || index.over_budget());
        let task = index.tasks.get_mut(&self.id).ok_or_else(denied)?;
        if task.status != "running" || task.preparing != self.preparing {
            return Err(conflict());
        }
        op(task, blocked)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.update(|t| {
            t.fail(t.error.unwrap_or("RDP_TRANSFER_INTERRUPTED"));
            Ok(())
        });
    }
}

#[cfg(test)]
#[path = "tests/upload_errors.rs"]
mod upload_errors;
