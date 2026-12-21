//! Native desktop upload grants. The dialog or a one-shot runtime drop
//! identifies roots. Only collect may walk them, and only a claimed, matching
//! POST may read content. No local path is stored in Drive or its snapshots.
use super::{
    authorized,
    files::{Drive, LocalUpload},
    save::{args, owner, Window},
    secret, Control, Session, State, SESSIONS,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Weak,
    },
    time::{Duration, Instant},
};
use tauri::{
    ipc::{JavaScriptChannelId, Request},
    Webview,
};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{oneshot, watch, Semaphore};

mod drop_event;
pub use drop_event::{drag_event, window_destroyed};
pub(super) mod source;
use source::Source;
#[cfg(test)]
#[path = "tests/upload.rs"]
mod tests;

pub(super) type Result<T> = std::result::Result<T, &'static str>;
pub(super) const UNSAFE: &str = "RDP_UPLOAD_UNSAFE";
const FOLDER: &str = "RDP_UPLOAD_USE_FOLDER";
pub(super) const CHANGED: &str = "RDP_FILE_CHANGED";
pub(super) const QUOTA: &str = "RDP_FILE_QUOTA";
pub(super) const READ: &str = "RDP_UPLOAD_READ";
pub(super) const IO: &str = "RDP_FILE_IO";
pub(super) const DENIED: &str = "RDP_ACCESS_DENIED";
pub(super) const LIMIT: &str = "RDP_TRANSFER_LIMIT";
const PICK_TTL: Duration = Duration::from_secs(300);
const QUEUE_TTL: Duration = Duration::from_secs(1800);
static DIALOGS: Semaphore = Semaphore::const_new(8);
static SCANS: Semaphore = Semaphore::const_new(4);
// DELETE makes a Drive slot available immediately, but an OS read can still
// be returning on the blocking pool. Count those draining workers as well.
static COPIES: Semaphore = Semaphore::const_new(super::SESSION_LIMIT * 2);

#[derive(Clone)]
struct Owner {
    window: Window,
    generation: u64,
    socket: String,
    revision: u64,
}

impl Owner {
    fn new(state: &State, window: &Window, generation: u64) -> Result<Self> {
        if state.drive_denied() {
            return Err(DENIED);
        }
        Ok(Self {
            window: window.clone(),
            generation,
            socket: owner(state, window, generation)?.into(),
            revision: state.uploads.revision,
        })
    }

    fn matches(&self, current: &Self) -> bool {
        self.window.same(&current.window)
            && self.socket == current.socket
            && self.generation == current.generation
            && self.revision == current.revision
    }
}

fn access(control: &Control, window: &Window, state: &State) -> Result<Owner> {
    if !control.session.sharing.drive
        || control.session.drive.is_none()
        || *control.session.stop.borrow()
    {
        return Err(DENIED);
    }
    Owner::new(state, window, control.generation)
}

struct Pending {
    id: String,
    owner: Owner,
    issued: Instant,
    // Dropping this sole sender wakes pending pickers and stops scans.
    lifetime: watch::Sender<()>,
    phase: Phase,
}
enum Phase {
    Picking,
    Selected(Vec<Source>),
    Scanning,
}

struct Item {
    source: Arc<Source>,
    // Minimum POST ordinal. MAX fences concurrent use and successful replay.
    floor: Arc<AtomicUsize>,
}

struct Batch {
    owner: Owner,
    used: Instant,
    items: HashMap<String, Item>,
}

#[derive(Default)]
pub(super) struct Vault {
    pending: Option<Pending>,
    batches: HashMap<String, Batch>,
    revision: u64,
}

impl Vault {
    pub(super) fn retire(&mut self) {
        self.pending = None;
        self.batches.clear();
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now.saturating_duration_since(p.issued) >= PICK_TTL)
        {
            self.pending = None;
        }
        self.batches
            .retain(|_, b| now.saturating_duration_since(b.used) < QUEUE_TTL);
    }

    fn release(&mut self, window: &Window, id: &str) -> Result<bool> {
        if let Some(p) = self.pending.as_ref().filter(|p| p.id == id) {
            if !p.owner.window.same(window) {
                return Err(DENIED);
            }
            self.pending = None;
        }
        if let Some(batch) = self.batches.get(id) {
            if !batch.owner.window.same(window) {
                return Err(DENIED);
            }
            self.batches.remove(id);
        }
        Ok(true)
    }
}

// A new choice supersedes only an unconfirmed picker/scan. Published
// manifests may already be in the serial queue, including manual retries.
struct Operation {
    session: Weak<Session>,
    id: String,
    active: watch::Receiver<()>,
    keep: bool,
}

impl Drop for Operation {
    fn drop(&mut self) {
        if !self.keep {
            if let Some(s) = self.session.upgrade() {
                let mut state = s.lock();
                if state
                    .uploads
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.id == self.id)
                {
                    state.uploads.pending = None;
                }
            }
        }
    }
}

impl Operation {
    fn begin(control: &Control, window: &Window) -> Result<Self> {
        let mut state = control.current().map_err(|_| DENIED)?;
        let owner = access(control, window, &state)?;
        let id = secret();
        let (lifetime, active) = watch::channel(());
        state.uploads.pending = Some(Pending {
            id: id.clone(),
            owner,
            issued: Instant::now(),
            lifetime,
            phase: Phase::Picking,
        });
        Ok(Self {
            session: Arc::downgrade(&control.session),
            id,
            active,
            keep: false,
        })
    }

    fn selected(mut self, control: &Control, window: &Window, roots: Vec<Source>) -> Result<Value> {
        let names: Vec<_> = roots.iter().map(|s| s.name().to_owned()).collect();
        let mut state = control.current().map_err(|_| DENIED)?;
        let pending = pending(control, window, &mut state, &self.id)?;
        if !matches!(pending.phase, Phase::Picking) {
            return Err(DENIED);
        }
        pending.phase = Phase::Selected(roots);
        pending.issued = Instant::now();
        self.keep = true;
        Ok(json!({"selectionId":self.id,"names":names}))
    }

    fn collect(control: &Control, window: &Window, id: String) -> Result<(Self, Vec<Source>)> {
        let mut state = control.current().map_err(|_| DENIED)?;
        let pending = pending(control, window, &mut state, &id)?;
        if !matches!(pending.phase, Phase::Selected(_)) {
            return Err(DENIED);
        }
        let Phase::Selected(roots) = std::mem::replace(&mut pending.phase, Phase::Scanning) else {
            return Err(DENIED);
        };
        pending.issued = Instant::now();
        Ok((
            Self {
                session: Arc::downgrade(&control.session),
                id,
                active: pending.lifetime.subscribe(),
                keep: false,
            },
            roots,
        ))
    }

    fn collected(self, control: &Control, window: &Window, sources: Vec<Source>) -> Result<Value> {
        let mut items = HashMap::new();
        let mut rows = Vec::new();
        for source in sources {
            let id = secret();
            rows.push(
                json!({"sourceId":id, "name":source.name(), "size":source.size(),
                "relativePath":source.relative}),
            );
            items.insert(
                id,
                Item {
                    source: Arc::new(source),
                    floor: Arc::new(AtomicUsize::new(usize::MAX)),
                },
            );
        }
        let reply = json!({"selectionId":self.id, "items":rows});
        let mut state = control.current().map_err(|_| DENIED)?;
        let p = pending(control, window, &mut state, &self.id)?;
        if !matches!(p.phase, Phase::Scanning) {
            return Err(DENIED);
        }
        let owner = p.owner.clone();
        let count: usize = state.uploads.batches.values().map(|b| b.items.len()).sum();
        if items.is_empty() || items.len() + count > Drive::upload_limits().0 {
            return Err(QUOTA);
        }
        let after = control.session.drive.as_ref().ok_or(DENIED)?.upload_floor();
        for item in items.values() {
            item.floor.store(after, Ordering::Release);
        }
        state.uploads.pending = None;
        state.uploads.batches.insert(
            self.id.clone(),
            Batch {
                owner,
                used: Instant::now(),
                items,
            },
        );
        drop(state);
        Ok(reply)
    }

    fn guard(&self) -> impl Fn() -> Result<()> + Send + 'static {
        let active = self.active.clone();
        move || active.has_changed().map(|_| ()).map_err(|_| DENIED)
    }
}

fn pending<'a>(
    control: &Control,
    window: &Window,
    state: &'a mut State,
    id: &str,
) -> Result<&'a mut Pending> {
    let current = access(control, window, state)?;
    state.uploads.expire(Instant::now());
    state
        .uploads
        .pending
        .as_mut()
        .filter(|p| p.id == id && p.owner.matches(&current))
        .ok_or(DENIED)
}

struct Job {
    session: Arc<Session>,
    owner: Owner,
    worker: LocalUpload,
    source: Arc<Source>,
    floor: Arc<AtomicUsize>,
}

fn claim(
    control: &Control,
    window: &Window,
    selection: &str,
    source: &str,
    transfer: String,
) -> Result<Job> {
    let mut state = control.current().map_err(|_| DENIED)?;
    let current = access(control, window, &state)?;
    state.uploads.expire(Instant::now());
    let batch = state
        .uploads
        .batches
        .get_mut(selection)
        .filter(|b| b.owner.matches(&current))
        .ok_or(DENIED)?;
    let item = batch.items.get(source).ok_or(DENIED)?;
    let after = item.floor.load(Ordering::Acquire);
    if after == usize::MAX {
        return Err(DENIED);
    }
    let worker =
        control
            .session
            .drive
            .as_ref()
            .ok_or(DENIED)?
            .claim_local(transfer, after, &item.source)?;
    item.floor.store(usize::MAX, Ordering::Release);
    batch.used = Instant::now();
    Ok(Job {
        session: control.session.clone(),
        owner: current,
        worker,
        source: item.source.clone(),
        floor: item.floor.clone(),
    })
}

impl Job {
    fn run(self, send: impl FnMut(u64) -> bool) -> Result<Value> {
        self.execute(send, |worker, source, progress| {
            worker.run(source, progress)
        })
    }

    fn execute(
        self,
        mut send: impl FnMut(u64) -> bool,
        copy: impl FnOnce(LocalUpload, &Source, &mut dyn FnMut(u64)) -> Result<Value>,
    ) -> Result<Value> {
        let Self {
            session,
            owner,
            worker,
            source,
            floor,
        } = self;
        let mut connected = true;
        let result = copy(worker, &source, &mut |done| {
            if connected {
                let live = Owner::new(&session.lock(), &owner.window, owner.generation)
                    .is_ok_and(|o| owner.matches(&o));
                connected = live && send(done);
            }
        });
        if !matches!(&result, Ok(row) if row["status"] == "completed") {
            // The trusted controller must explicitly confirm a retry and POST
            // another task after this attempt. Never replay a queued sibling.
            if let Some(drive) = &session.drive {
                floor.store(drive.upload_floor(), Ordering::Release);
            }
        }
        result
    }
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Files,
    Folder,
    Drop,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Choose {
    sid: String,
    control_token: String,
    kind: Kind,
    #[serde(default, deserialize_with = "paths")]
    paths: Option<Vec<String>>,
}

impl Choose {
    fn validate(&self) -> Result<()> {
        if (self.kind == Kind::Drop) != self.paths.is_some() {
            return Err(UNSAFE);
        }
        Ok(())
    }
}

// Explicit null isn't an omitted field.
fn paths<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Collect {
    sid: String,
    control_token: String,
    selection_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SendFile {
    sid: String,
    control_token: String,
    selection_id: String,
    source_id: String,
    transfer_id: String,
    on_progress: JavaScriptChannelId,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Release {
    sid: String,
    selection_id: String,
}

async fn picker(window: &Window, kind: Kind) -> Result<Option<Vec<PathBuf>>> {
    let slot = DIALOGS.try_acquire().map_err(|_| LIMIT)?;
    let parent = window.pin.as_ref().ok_or(DENIED)?;
    let dialog = parent.dialog().file().set_parent(parent);
    let (tx, rx) = oneshot::channel();
    match kind {
        Kind::Files => dialog.pick_files(move |paths| {
            let _slot = slot;
            let _ = tx.send(
                paths
                    .map(|paths| {
                        paths
                            .into_iter()
                            .map(|p| p.into_path().map_err(|_| UNSAFE))
                            .collect::<Result<Vec<_>>>()
                    })
                    .transpose(),
            );
        }),
        Kind::Folder => dialog.pick_folder(move |path| {
            let _slot = slot;
            let _ = tx.send(
                path.map(|p| p.into_path().map(|path| vec![path]).map_err(|_| UNSAFE))
                    .transpose(),
            );
        }),
        Kind::Drop => return Err(UNSAFE),
    }
    tokio::time::timeout(PICK_TTL, rx)
        .await
        .map_err(|_| DENIED)?
        .map_err(|_| READ)?
}

async fn inspect<T: Send + 'static>(op: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let slot = SCANS.try_acquire().map_err(|_| LIMIT)?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        op()
    })
    .await
    .map_err(|_| READ)?
}

#[tauri::command]
pub async fn rdp_upload_choose(webview: Webview, request: Request<'_>) -> Result<Option<Value>> {
    let request: Choose = args(request)?;
    request.validate()?;
    let Choose {
        sid,
        control_token,
        kind,
        paths,
    } = request;
    let window = Window::capture(&webview)?;
    let control = authorized(&sid, &control_token).map_err(|_| DENIED)?;
    let mut choice = Operation::begin(&control, &window)?;
    let paths = match (kind, paths) {
        (Kind::Drop, Some(paths)) => drop_event::take(&control, &window, &paths)?,
        (Kind::Files | Kind::Folder, None) => {
            drop_event::forget(&window.label);
            let picked = tokio::select! {
                biased;
                _ = choice.active.changed() => return Err(DENIED),
                result = picker(&window, kind) => result?,
            };
            let Some(paths) = picked else {
                return Ok(None);
            };
            paths
        }
        _ => return Err(UNSAFE),
    };
    let live = Window::capture(&webview)?;
    {
        let mut state = control.current().map_err(|_| DENIED)?;
        pending(&control, &live, &mut state, &choice.id)?;
    }
    let check = choice.guard();
    let roots = inspect(move || source::select(paths, kind, check)).await?;
    choice
        .selected(&control, &Window::capture(&webview)?, roots)
        .map(Some)
}

#[tauri::command]
pub async fn rdp_upload_collect(webview: Webview, request: Request<'_>) -> Result<Value> {
    let Collect {
        sid,
        control_token,
        selection_id,
    } = args(request)?;
    let control = authorized(&sid, &control_token).map_err(|_| DENIED)?;
    let (scan, roots) = Operation::collect(&control, &Window::capture(&webview)?, selection_id)?;
    let check = scan.guard();
    let sources = inspect(move || source::scan(roots, check)).await?;
    scan.collected(&control, &Window::capture(&webview)?, sources)
}

#[tauri::command]
pub async fn rdp_upload_send(webview: Webview, request: Request<'_>) -> Result<Value> {
    let SendFile {
        sid,
        control_token,
        selection_id,
        source_id,
        transfer_id,
        on_progress,
    } = args(request)?;
    let control = authorized(&sid, &control_token).map_err(|_| DENIED)?;
    let slot = COPIES.try_acquire().map_err(|_| LIMIT)?;
    let job = claim(
        &control,
        &Window::capture(&webview)?,
        &selection_id,
        &source_id,
        transfer_id,
    )?;
    let channel: tauri::ipc::Channel<Value> = on_progress.channel_on(webview);
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        job.run(|n| channel.send(json!({"bytesDone":n})).is_ok())
    })
    .await
    .map_err(|_| "RDP_TRANSFER_INTERRUPTED")?
}

#[tauri::command]
pub async fn rdp_upload_release(webview: Webview, request: Request<'_>) -> Result<bool> {
    let Release { sid, selection_id } = args(request)?;
    let window = Window::capture(&webview)?;
    let session = SESSIONS.lock().unwrap().get(&sid).cloned();
    if let Some(session) = session {
        return session.lock().uploads.release(&window, &selection_id);
    }
    Ok(true)
}
