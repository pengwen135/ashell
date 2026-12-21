//! Desktop Save As. Only the native dialog supplies a destination. A queued
//! transfer is claimed exactly once, then belongs to the session, like HTTP.
use super::{
    authorized,
    files::{Drive, SaveRead, SaveSource},
    native, secret, storage, Control, Session, State, SESSIONS,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Read, Write},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use tauri::{
    ipc::{InvokeBody, JavaScriptChannelId, Request},
    Manager, Webview, WebviewWindow,
};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{oneshot, watch};

#[cfg(unix)]
#[path = "save/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "save/windows.rs"]
mod platform;
use platform::Destination;

// Only the mapping worker may construct this with a retained directory.
// Its root-to-parent chain remains pinned across the publication callback.
pub(super) struct MappedFile {
    dest: Destination,
    stage: platform::Stage,
}
impl MappedFile {
    pub(super) fn create(
        parent: &std::fs::File,
        path: &str,
        name: &str,
        #[cfg(target_os = "macos")] private: &std::fs::File,
    ) -> SaveResult<Self> {
        if !storage::component(name) {
            return Err(UNSAFE);
        }
        let dest = Destination::mapped(parent, path, name)?;
        #[cfg(target_os = "macos")]
        let stage = dest.mapped_stage(private)?;
        #[cfg(not(target_os = "macos"))]
        let stage = dest.create()?;
        Ok(Self { dest, stage })
    }
    pub(super) fn file(&mut self) -> &mut std::fs::File {
        self.stage.file()
    }
    pub(super) fn publish(mut self, total: u64, check: impl FnOnce() -> bool) -> SaveResult<()> {
        let f = self.stage.file();
        f.flush().and_then(|_| f.sync_all()).map_err(|_| IO)?;
        if f.metadata().map_err(|_| IO)?.len() != total {
            return Err(IO);
        }
        #[cfg(target_os = "macos")]
        self.stage.mapped_length(total);
        self.stage
            .publish(&self.dest, || check().then_some(()).ok_or(CANCELED))
    }
}
#[cfg(test)]
#[path = "tests/save.rs"]
mod tests;

pub(super) type SaveResult<T> = Result<T, &'static str>;
pub(super) const CANCELED: &str = "RDP_SAVE_CANCELED";
pub(super) const CHANGED: &str = "RDP_SAVE_CHANGED";
pub(super) const UNSAFE: &str = "RDP_SAVE_UNSAFE";
pub(super) const IO: &str = "RDP_SAVE_IO";
// Publication may have happened. Check the selected file before any retry.
pub(super) const UNCONFIRMED: &str = "RDP_SAVE_UNCONFIRMED";
pub(super) const CLEANUP: &str = "RDP_SAVE_CLEANUP";
pub(super) const DENIED: &str = "RDP_ACCESS_DENIED";
const TTL: Duration = Duration::from_secs(300);
const MAX_SAVES: usize = 4;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone)]
pub(super) struct Window {
    pub(super) label: String,
    instance: usize,
    // Pin the webview's per-instance resource table, even after label reuse.
    pub(super) pin: Option<WebviewWindow>,
}

impl Window {
    pub(super) fn capture(win: &Webview) -> SaveResult<Self> {
        let live = win
            .app_handle()
            .get_webview_window(win.label())
            .ok_or(DENIED)?;
        if !native::trusted(&live) {
            return Err(DENIED);
        }
        // Compare separate guards, never lock the same table twice.
        let instance = std::ptr::from_ref(&*win.resources_table()) as usize;
        let current = std::ptr::from_ref(&*live.resources_table()) as usize;
        if instance != current {
            return Err(DENIED);
        }
        Ok(Self {
            label: win.label().to_owned(),
            instance,
            pin: Some(live),
        })
    }
    pub(super) fn same(&self, other: &Self) -> bool {
        self.label == other.label && self.instance == other.instance
    }

    #[cfg(test)]
    pub(super) fn mock(label: &str, instance: usize) -> Self {
        Self {
            label: label.into(),
            instance,
            pin: None,
        }
    }
}

enum Phase {
    Choosing,
    Ready(Destination, usize),
    Running,
    Committing,
}
struct Permit {
    window: Window,
    socket: String,
    generation: u64,
    name: String,
    source: Option<SaveSource>,
    phase: Phase,
    issued: Instant,
    cancel: watch::Sender<bool>,
}

#[derive(Default)]
pub(super) struct Vault(HashMap<String, Permit>);

impl Vault {
    // Handover invalidates idle grants, not an already claimed download.
    pub(super) fn retire(&mut self) {
        self.0
            .retain(|_, p| matches!(p.phase, Phase::Running | Phase::Committing));
    }
    pub(super) fn close(&mut self) {
        self.revoke(|_| true);
    }
    pub(super) fn detached(&mut self, socket: &str) {
        self.revoke(|p| p.socket == socket);
    }
    fn destroyed(&mut self, label: &str, generation: u64, moving: bool) {
        // A transfer already handed over belongs to the session. Its former
        // window can no longer receive progress or start another write.
        self.revoke(|p| {
            p.window.label == label
                && (!matches!(p.phase, Phase::Running) || (!moving && p.generation == generation))
        });
        for permit in self.0.values_mut().filter(|p| p.window.label == label) {
            permit.socket.clear();
        }
    }
    fn revoke(&mut self, filter: impl Fn(&Permit) -> bool) {
        self.0.retain(|_, p| {
            if !filter(p) {
                return true;
            }
            match p.phase {
                Phase::Committing => true,
                Phase::Running => {
                    p.cancel.send_replace(true);
                    true
                }
                _ => false,
            }
        });
    }
    fn expire(&mut self) {
        self.expire_at(Instant::now());
    }
    fn expire_at(&mut self, now: Instant) {
        self.0.retain(|_, p| {
            matches!(p.phase, Phase::Running | Phase::Committing)
                || now.saturating_duration_since(p.issued) < TTL
        });
    }
}

pub fn window_destroyed(label: &str) {
    let sessions: Vec<_> = SESSIONS.lock().unwrap().values().cloned().collect();
    for session in sessions {
        let mut state = session.lock();
        let generation = state.authority.generation;
        let moving = state.moving() || (state.guest && state.home.is_some());
        state.saves.destroyed(label, generation, moving);
    }
}

pub(super) fn owner<'a>(state: &'a State, window: &Window, generation: u64) -> SaveResult<&'a str> {
    let view = state.view.as_ref().ok_or(DENIED)?;
    if !state.owns_window(&window.label, &view.id, generation)
        || state.moving()
        || state.detached.is_some()
        || !state.started
        || state.size.is_none()
        || state.certificate.is_some()
    {
        return Err(DENIED);
    }
    Ok(&view.key)
}

fn drive(control: &Control) -> SaveResult<&Arc<Drive>> {
    control.session.drive.as_ref().ok_or(DENIED)
}

fn filename(name: &str) -> bool {
    storage::component(name) || name.strip_suffix(".zip").is_some_and(storage::component)
}

fn target_name(path: &std::path::Path) -> SaveResult<&str> {
    let text = path.to_str().ok_or(UNSAFE)?;
    let leaf = path
        .file_name()
        .and_then(|v| v.to_str())
        .filter(|s| filename(s))
        .ok_or(UNSAFE)?;
    if !path.is_absolute() || !text.ends_with(leaf) || path.components().count() > 128 {
        return Err(UNSAFE);
    }
    Ok(leaf)
}

struct Choice {
    session: Weak<Session>,
    id: String,
    cancel: watch::Receiver<bool>,
}
impl Drop for Choice {
    fn drop(&mut self) {
        if let Some(s) = self.session.upgrade() {
            let mut state = s.lock();
            if state
                .saves
                .0
                .get(&self.id)
                .is_some_and(|p| matches!(p.phase, Phase::Choosing))
            {
                state.saves.0.remove(&self.id);
            }
        }
    }
}

fn reserve(control: &Control, window: &Window, name: &str, title: &str) -> SaveResult<Choice> {
    if !filename(name) || !matches!(title, "另存为…" | "Save as…") {
        return Err(UNSAFE);
    }
    let mut state = control.current().map_err(|_| DENIED)?;
    let socket = owner(&state, window, control.generation)?.to_owned();
    state.saves.expire();
    if state.saves.0.len() >= MAX_SAVES
        || state
            .saves
            .0
            .values()
            .any(|p| matches!(p.phase, Phase::Choosing) && p.window.same(window))
    {
        return Err(DENIED);
    }
    let (source, _) = drive(control)?.save_source(name)?;
    let id = secret();
    let (tx, cancel) = watch::channel(false);
    state.saves.0.insert(
        id.clone(),
        Permit {
            window: window.clone(),
            socket,
            generation: control.generation,
            name: name.into(),
            source: Some(source),
            phase: Phase::Choosing,
            issued: Instant::now(),
            cancel: tx,
        },
    );
    Ok(Choice {
        session: Arc::downgrade(&control.session),
        id,
        cancel,
    })
}

impl Choice {
    fn selected(self, window: &Window, destination: Destination) -> SaveResult<String> {
        let s = self.session.upgrade().ok_or(CANCELED)?;
        let mut state = s.lock();
        state.saves.expire();
        let p = state.saves.0.get(&self.id).ok_or(CANCELED)?;
        if !matches!(p.phase, Phase::Choosing)
            || !p.window.same(window)
            || owner(&state, window, p.generation)? != p.socket
        {
            return Err(DENIED);
        }
        let (source, after) = s.drive.as_ref().ok_or(DENIED)?.save_source(&p.name)?;
        if p.source.as_ref() != Some(&source) {
            return Err(CHANGED);
        }
        let p = state.saves.0.get_mut(&self.id).ok_or(CANCELED)?;
        p.phase = Phase::Ready(destination, after);
        p.issued = Instant::now();
        let weak = self.session.clone();
        let mut cancel = self.cancel.clone();
        tokio::spawn(async move {
            tokio::select! {
                _=cancel.changed()=>{},
                _=tokio::time::sleep(TTL)=>{
                    if let Some(s)=weak.upgrade(){s.lock().saves.expire();}
                }
            }
        });
        Ok(self.id.clone())
    }
}

fn cancel(session: &Session, window: &Window, id: &str) -> bool {
    let mut state = session.lock();
    state.saves.expire();
    let Some(p) = state.saves.0.get(id) else {
        return false;
    };
    if !window.same(&p.window) || *p.cancel.borrow() {
        return false;
    }
    match p.phase {
        Phase::Ready(..) => {
            state.saves.0.remove(id);
            true
        }
        Phase::Running => {
            p.cancel.send_replace(true);
            true
        }
        _ => false,
    }
}

struct Job {
    session: Arc<Session>,
    id: String,
    transfer: String,
    total: u64,
    destination: Destination,
    reader: SaveRead,
    cancel: watch::Receiver<bool>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.session.lock().saves.0.remove(&self.id);
    }
}

fn claim(
    control: &Control,
    window: &Window,
    id: String,
    transfer: String,
    total: u64,
) -> SaveResult<Job> {
    let mut state = control.current().map_err(|_| DENIED)?;
    state.saves.expire();
    let socket = owner(&state, window, control.generation)?;
    let p = state.saves.0.get(&id).ok_or(DENIED)?;
    if !p.window.same(window)
        || p.generation != control.generation
        || p.socket != socket
        || !matches!(p.phase, Phase::Ready(..))
    {
        return Err(DENIED);
    }
    // Consume on the first authorized attempt, even if its POST was wrong.
    let mut p = state.saves.0.remove(&id).ok_or(DENIED)?;
    let Phase::Ready(destination, after) = std::mem::replace(&mut p.phase, Phase::Running) else {
        return Err(DENIED);
    };
    let reader = drive(control)?.claim_save(
        transfer.clone(),
        total,
        p.source.take().ok_or(DENIED)?,
        after,
    )?;
    let cancel = p.cancel.subscribe();
    state.saves.0.insert(id.clone(), p);
    Ok(Job {
        session: control.session.clone(),
        id,
        transfer,
        total,
        destination,
        reader,
        cancel,
    })
}

impl Job {
    fn report(
        &self,
        progress: &mut impl FnMut(Value) -> SaveResult<()>,
        event: Value,
    ) -> SaveResult<()> {
        // Never depend on an old webview or its channel after a handover.
        let attached = || {
            let state = self.session.lock();
            state.saves.0.get(&self.id).is_some_and(|p| {
                state.authority.generation == p.generation
                    && state
                        .view
                        .as_ref()
                        .is_some_and(|v| v.key == p.socket && !v.tx.is_closed())
            })
        };
        if attached() && progress(event).is_err() && attached() {
            return Err(IO);
        }
        Ok(())
    }

    fn check(&self) -> SaveResult<()> {
        if *self.cancel.borrow() {
            return Err(CANCELED);
        }
        self.reader.check()
    }

    fn commit(&self) -> SaveResult<()> {
        let mut state = self.session.lock();
        if state.closed || state.revoked {
            return Err(CANCELED);
        }
        let p = state.saves.0.get_mut(&self.id).ok_or(CANCELED)?;
        if !matches!(p.phase, Phase::Running) {
            return Err(CANCELED);
        }
        self.check()?;
        self.reader.committing()?;
        p.phase = Phase::Committing;
        Ok(())
    }

    fn copy(
        &self,
        progress: &mut impl FnMut(Value) -> SaveResult<()>,
        mut write: impl FnMut(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
        mut now: impl FnMut() -> Instant,
    ) -> SaveResult<()> {
        self.check()?;
        let mut source = self.reader.open()?;
        self.check()?;
        #[cfg(target_os = "macos")]
        let mut stage = self.destination.create(&self.reader, self.total)?;
        #[cfg(not(target_os = "macos"))]
        let mut stage = self.destination.create()?;
        let result = (|| {
            let mut buffer = [0; 64 * 1024];
            let mut done = 0;
            self.check()?;
            self.report(progress, json!({"stage":"saving","bytesDone":0}))?;
            let mut last = now();
            while done < self.total {
                self.check()?;
                let count = (self.total - done).min(buffer.len() as u64) as usize;
                source.read_exact(&mut buffer[..count]).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::UnexpectedEof {
                        CHANGED
                    } else {
                        IO
                    }
                })?;
                self.check()?;
                write(stage.file(), &buffer[..count]).map_err(|_| IO)?;
                done += count as u64;
                self.reader.progress(done)?;
                // Only completed, nonempty writes advance progress. Keep one
                // timestamp, with no lifetime cap or timer-driven heartbeats.
                let tick = now();
                if tick.saturating_duration_since(last) >= PROGRESS_INTERVAL {
                    self.check()?;
                    self.report(progress, json!({"stage":"saving","bytesDone":done}))?;
                    last = tick;
                }
            }
            self.check()?;
            stage.file().flush().map_err(|_| IO)?;
            stage.file().sync_all().map_err(|_| IO)?;
            if stage.file().metadata().map_err(|_| IO)?.len() != self.total {
                return Err(IO);
            }
            self.check()?;
            self.report(progress, json!({"stage":"committing","bytesDone":done}))?;
            self.check()?;
            self.reader.verify(&source)?;
            stage.publish(&self.destination, || self.commit())
        })();
        if result.is_err() && result != Err(UNCONFIRMED) {
            stage.discard()?;
        }
        result
    }

    fn run(self, progress: impl FnMut(Value) -> SaveResult<()>) -> SaveResult<Value> {
        self.run_with(progress, |file, bytes| file.write_all(bytes))
    }

    fn run_with(
        self,
        mut progress: impl FnMut(Value) -> SaveResult<()>,
        write: impl FnMut(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
    ) -> SaveResult<Value> {
        let result = self.copy(&mut progress, write, Instant::now);
        self.finish(result)
    }

    fn finish(self, mut result: SaveResult<()>) -> SaveResult<Value> {
        // Retire under the same lock as cancel before deciding the terminal
        // error. The task lock independently orders HTTP cancellation.
        self.session.lock().saves.0.remove(&self.id);
        if !matches!(result, Ok(()) | Err(CLEANUP | UNCONFIRMED)) && self.check() == Err(CANCELED) {
            result = Err(CANCELED);
        }
        self.reader.finish(result)?;
        Ok(json!({"status":"saved","transferId":self.transfer,"bytesDone":self.total}))
    }
}

// Decode the complete top-level object here. Even malformed arguments and
// channel IDs get a constant error instead of a framework echo of the input.
pub(super) fn args<T: DeserializeOwned>(request: Request<'_>) -> SaveResult<T> {
    let InvokeBody::Json(body) = request.body() else {
        return Err(DENIED);
    };
    if !body.is_object() {
        return Err(DENIED);
    }
    T::deserialize(body).map_err(|_| DENIED)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Choose {
    sid: String,
    control_token: String,
    name: String,
    title: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Download {
    sid: String,
    control_token: String,
    save_id: String,
    transfer_id: String,
    bytes_total: u64,
    on_progress: JavaScriptChannelId,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Cancel {
    sid: String,
    save_id: String,
}

#[tauri::command]
pub async fn rdp_save_choose(
    webview: Webview,
    request: Request<'_>,
) -> Result<Option<Value>, &'static str> {
    let Choose {
        sid,
        control_token,
        name,
        title,
    } = args(request)?;
    let caller = Window::capture(&webview)?;
    let mut choice = reserve(
        &authorized(&sid, &control_token).map_err(|_| DENIED)?,
        &caller,
        &name,
        &title,
    )?;
    let window = caller.pin.as_ref().ok_or(DENIED)?;
    let (tx, rx) = oneshot::channel();
    window
        .dialog()
        .file()
        .set_parent(window)
        .set_file_name(name)
        .set_title(title)
        .save_file(move |path| {
            let _ = tx.send(path.map(|p| p.into_path().map_err(|_| UNSAFE)).transpose());
        });
    let path = tokio::select! {
        biased;
        _=choice.cancel.changed()=>return Err(CANCELED),
        _=tokio::time::sleep(TTL)=>return Err(CANCELED),
        response=rx=>response.map_err(|_|IO)??,
    };
    let Some(path) = path else { return Ok(None) };
    // The dialog may have been open for minutes. Refresh the incoming
    // manifest without a session lock, then compare the exact original entry
    // and the live controller under the lock before minting the grant.
    let session = choice.session.upgrade().ok_or(CANCELED)?;
    let drive = session.drive.clone().ok_or(DENIED)?;
    let destination = tokio::task::spawn_blocking(move || {
        let destination = Destination::select(path)?;
        drive.list().map_err(|_| CHANGED)?;
        Ok::<_, &'static str>(destination)
    })
    .await
    .map_err(|_| IO)??;
    let id = choice.selected(&Window::capture(&webview)?, destination)?;
    Ok(Some(json!({"saveId":id})))
}

#[tauri::command]
pub async fn rdp_save_download(
    webview: Webview,
    request: Request<'_>,
) -> Result<Value, &'static str> {
    let Download {
        sid,
        control_token,
        save_id,
        transfer_id,
        bytes_total,
        on_progress,
    } = args(request)?;
    let caller = Window::capture(&webview)?;
    let control = authorized(&sid, &control_token).map_err(|_| DENIED)?;
    let job = claim(&control, &caller, save_id, transfer_id, bytes_total)?;
    let transfer = job.transfer.clone();
    let drive = drive(&control)?.clone();
    let channel: tauri::ipc::Channel<Value> = on_progress.channel_on(webview);
    tokio::task::spawn_blocking(move || job.run(|event| channel.send(event).map_err(|_| IO)))
        .await
        .map_err(|_| drive.save_worker_error(&transfer))?
}

#[tauri::command]
pub async fn rdp_save_cancel(webview: Webview, request: Request<'_>) -> Result<bool, &'static str> {
    let Cancel { sid, save_id } = args(request)?;
    let window = Window::capture(&webview)?;
    let session = SESSIONS.lock().unwrap().get(&sid).cloned();
    Ok(session.is_some_and(|s| cancel(&s, &window, &save_id)))
}
