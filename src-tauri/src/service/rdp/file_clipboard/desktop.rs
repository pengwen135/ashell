//! Only trusted, direct window invocations can start a selection or confirm it.
use super::super::{
    authorized,
    save::{self, Window},
    secret, Control, SESSIONS, SESSION_LIMIT,
};
use super::{
    worker::{self, Message, Reply},
    *,
};
use std::sync::{mpsc::SyncSender, OnceLock};
use tauri::{ipc::Request, AppHandle, Manager, Webview};
use tokio::sync::{oneshot, Semaphore};

static APP: OnceLock<AppHandle> = OnceLock::new();
#[cfg(windows)]
mod focus;
#[cfg(windows)]
pub(in crate::service::rdp) use focus::{focused, listening, text_sequence};
#[cfg(windows)]
pub(super) static CHANGED: Notify = Notify::const_new();
#[cfg(test)]
#[path = "../tests/file_clipboard/desktop.rs"]
mod tests;
static WORKERS: Semaphore = Semaphore::const_new(SESSION_LIMIT * 2);
const DENIED: &str = "RDP_ACCESS_DENIED";
const FAILED: &str = "RDP_FILE_CLIPBOARD_FAILED";
const TIME: Duration = Duration::from_secs(26);
pub(super) type Result<T> = std::result::Result<T, &'static str>;

pub fn install(app: &AppHandle) {
    #[cfg(windows)]
    focus::install();
    #[cfg(target_os = "macos")]
    if files::enabled() {
        super::macos::install();
    }
    #[cfg(target_os = "linux")]
    if files::enabled() && super::linux::install() {
        let _ = APP.set(app.clone());
    }
    if cfg!(any(windows, target_os = "macos")) {
        let _ = APP.set(app.clone());
    }
}
pub(super) fn installed() -> bool {
    APP.get().is_some()
}

fn label(state: &State) -> Option<String> {
    let view = state.view.as_ref()?;
    Some(if state.guest {
        format!("ashell-rdp-{}", view.id)
    } else {
        "main".into()
    })
}

// Resolve the webview outside the IPC reader and session lock. The resource
// table (not the reusable label) pins a specific webview instance.
pub(super) async fn bind(session: &Session) {
    let Some(app) = APP.get() else {
        return;
    };
    let (epoch, key, name) = {
        let state = session.lock();
        if !session.direct(&state) || state.clips.owner.is_some() {
            return;
        }
        let Some(name) = label(&state) else {
            return;
        };
        (
            state.clips.epoch,
            state.view.as_ref().unwrap().key.clone(),
            name,
        )
    };
    let Ok(Some(window)) = tokio::task::spawn_blocking(move || {
        Window::capture(app.get_webview_window(&name)?.as_ref()).ok()
    })
    .await
    else {
        return;
    };
    let mut state = session.lock();
    if session.direct(&state)
        && state.clips.epoch == epoch
        && save::owner(&state, &window, state.authority.generation) == Ok(key.as_str())
    {
        state.clips.owner = Some(window);
    }
}

pub fn window_destroyed(name: &str) {
    #[cfg(windows)]
    focus::destroyed(name);
    let sessions: Vec<_> = SESSIONS
        .lock()
        .unwrap()
        .values()
        .filter(|s| s.sharing.clips())
        .cloned()
        .collect();
    for session in sessions {
        let mut state = session.lock();
        if label(&state).as_deref() == Some(name) {
            state.clips.retired_socket = state.view.as_ref().map(|v| v.key.clone());
            session.reset_files(&mut state);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Args {
    sid: String,
    control_token: String,
    view_id: String,
    generation: u64,
    #[serde(default, deserialize_with = "required_direction")]
    direction: Option<Direction>,
    #[serde(default, deserialize_with = "required_id")]
    offer_id: Option<String>,
    #[serde(default, deserialize_with = "required_sequence")]
    sequence: Option<u32>,
}

fn matches_sequence(expected: Option<u32>, current: u32) -> bool {
    expected.is_none_or(|value| current != 0 && value == current)
}

fn required_sequence<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<u32>, D::Error> {
    std::num::NonZeroU32::deserialize(d).map(|v| Some(v.get()))
}

#[cfg(any(windows, test))]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Boundary {
    sid: String,
    control_token: String,
    view_id: String,
    generation: u64,
    action: String,
    #[serde(default, deserialize_with = "required_sequence")]
    sequence: Option<u32>,
    #[serde(default, deserialize_with = "required_id")]
    text: Option<String>,
}

#[cfg(any(windows, test))]
impl Boundary {
    fn permitted(&self, grant: Sharing, text_allowed: bool) -> bool {
        let text = grant.explicit && text_allowed;
        match (self.action.as_str(), self.sequence, &self.text) {
            ("activate", None, None) => text && grant.text(),
            ("deactivate", None, None) => true,
            ("snapshot", None, None) => grant.clips() || (text && grant.text()),
            ("read", Some(_), None) => text && grant.text_to_remote,
            ("write" | "manualWrite", Some(_), Some(s)) => {
                text && grant.text_from_remote && s.len() <= 128 * 1024 && !s.contains('\0')
            }
            _ => false,
        }
    }
}

#[tauri::command]
pub async fn rdp_clipboard_boundary(webview: Webview, request: Request<'_>) -> Result<Value> {
    #[cfg(not(windows))]
    {
        let _ = (webview, request);
        Err(DENIED)
    }
    #[cfg(windows)]
    {
        let order = focus::order();
        let args: Boundary = save::args(request)?;
        if !valid_id(&args.sid) || !valid_id(&args.control_token) || !installed() {
            return Err(DENIED);
        }
        let control = authorized(&args.sid, &args.control_token).map_err(|_| DENIED)?;
        if control.generation != args.generation {
            return Err(DENIED);
        }
        let window = Window::capture(&webview)?;
        let session = control.session;
        if matches!(args.action.as_str(), "activate" | "deactivate") {
            return focus::bind(&session, &window, &args, order).map(Value::Bool);
        }
        let (socket, offer, lease) = {
            let mut state = session.lock();
            let socket = save::owner(&state, &window, args.generation)?.to_owned();
            if !state.flow.interactive() {
                if args.action != "snapshot"
                    || !args.permitted(
                        session.sharing.for_view(state.guest),
                        session.boundary_text_allowed(&state),
                    )
                {
                    return Err(DENIED);
                }
                return session
                    .wait_text_frame(&mut state, &args.view_id, order)
                    .ok_or(DENIED);
            }
            let lease = session.sync_active(&state).filter(|v| *v < order);
            let file_snapshot =
                args.action == "snapshot" && session.sharing.for_view(state.guest).clips();
            if lease.is_none()
                && (args.action == "manualWrite"
                    || (state.paste.sync && session.sharing.text() && !file_snapshot))
            {
                return Err(DENIED);
            }
            // Do not let an early write become authorized while waiting for
            // a worker. Consume it only at the final check under OpenClipboard.
            if let (Some(owner), Some(seq), Some(text)) =
                (lease, args.sequence, args.text.as_deref())
            {
                if text.len() > 128 * 1024
                    || !session.remote_write_allowed(
                        &state,
                        owner,
                        state.paste.latest_offer,
                        seq,
                        text,
                    )
                {
                    return Err(DENIED);
                }
            }
            (socket, state.paste.latest_offer, lease)
        };
        let permit = WORKERS.try_acquire().map_err(|_| FAILED)?;
        let (tx, rx) = oneshot::channel();
        let until = Instant::now() + Duration::from_secs(5);
        std::thread::Builder::new()
            .name("rdp-boundary".into())
            .spawn(move || {
                let _permit = permit;
                let guard = || {
                    let state = session.lock();
                    if tx.is_closed()
                        || Instant::now() >= until
                        || *session.stop.borrow()
                        || save::owner(&state, &window, args.generation)? != socket
                        || !state.view.as_ref().is_some_and(|v| v.id == args.view_id)
                        || !state.flow.interactive()
                        || !args.permitted(
                            session.sharing.for_view(state.guest),
                            session.boundary_text_allowed(&state),
                        )
                    {
                        return Err(DENIED);
                    }
                    Ok(())
                };
                let result = (|| {
                    guard()?;
                    let pin = window.pin.as_ref().ok_or(DENIED)?;
                    if !pin.is_visible().unwrap_or(false)
                        || !pin.is_focused().unwrap_or(false)
                        || !window.same(&Window::capture(pin.as_ref())?)
                    {
                        return Err(DENIED);
                    }
                    // A delayed worker must never acquire a replacement pane's lease.
                    let current = || {
                        guard()?;
                        if lease.is_some() && focus::focused(&session, &session.lock()) != lease {
                            return Err(DENIED);
                        }
                        Ok(())
                    };
                    let value = super::windows::boundary(
                        &window,
                        &args.action,
                        args.sequence,
                        args.text.as_deref(),
                        &current,
                        &|| {
                            if let (Some(owner), Some(seq), Some(text)) =
                                (lease, args.sequence, args.text.as_deref())
                            {
                                if !session.take_remote_write(
                                    &mut session.lock(),
                                    owner,
                                    offer,
                                    seq,
                                    text,
                                ) {
                                    return Err(DENIED);
                                }
                            }
                            Ok(())
                        },
                    )
                    .map_err(|_| FAILED)?;
                    current()?;
                    if let (Some(sequence), Some(text)) = (args.sequence, value["text"].as_str()) {
                        let mut state = session.lock();
                        if lease.is_some() && session.sync_active(&state) == lease {
                            session.record_read(&mut state, sequence, text);
                        }
                    }
                    Ok(value)
                })();
                let _ = tx.send(result);
            })
            .map_err(|_| FAILED)?;
        tokio::time::timeout_at(until.into(), rx)
            .await
            .map_err(|_| FAILED)?
            .map_err(|_| FAILED)?
    }
}

fn required_direction<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Direction>, D::Error> {
    match String::deserialize(d)?.as_str() {
        "toRemote" => Ok(Some(Direction::ToRemote)),
        "fromRemote" => Ok(Some(Direction::FromRemote)),
        _ => Err(serde::de::Error::custom("invalid direction")),
    }
}
fn required_id<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Selecting,
    Preparing,
    Prepared,
    Review,
    Confirming,
    Committing,
    Live,
    Reading,
}

pub(super) struct Active {
    pub(super) id: String,
    pub(super) direction: Direction,
    pub(super) until: Instant,
    pub(super) sent: bool,
    pub(super) phase: Phase,
    pub(super) socket: String,
    pub(super) generation: u64,
    pub(super) tx: SyncSender<Message>,
    reading: Option<Instant>,
}

impl Active {
    pub(super) fn trace_failure(&self, cancel: bool) {
        log::trace!(
            "RDP file clipboard failed phase={:?} outbound={} awaiting_block={} cancel={}",
            self.phase,
            self.direction == Direction::ToRemote,
            self.reading.is_some(),
            cancel
        );
    }

    pub(super) fn dispatched(&mut self, packet: &Value) {
        match packet["type"].as_str() {
            Some("fileClipboardPrepare") => self.phase = Phase::Preparing,
            Some("fileClipboardCommit") => self.phase = Phase::Committing,
            Some("fileClipboardRead") => self.phase = Phase::Reading,
            Some("fileClipboardData") => self.reading = None,
            _ => {}
        }
    }
    pub(super) fn deadline(&self) -> Instant {
        self.reading
            .map_or(self.until, |until| until.min(self.until))
    }
    pub(super) fn current(&self, state: &State, id: &str) -> bool {
        self.id == id
            && self.deadline() > Instant::now()
            && state.authority.generation == self.generation
            && state.clips.evidence.permits(self.direction)
            && state.view.as_ref().is_some_and(|v| v.key == self.socket)
    }
}

impl Link {
    pub(super) fn route(&mut self, kind: &str, p: Value) {
        let Some(a) = self.active.as_mut() else {
            return;
        };
        if p["epoch"].as_u64() != Some(self.epoch.into()) || p["offerId"] != a.id {
            return;
        }
        let fields = p.as_object().map_or(0, |o| o.len());
        let direction = p["direction"] == json!(a.direction);
        let msg = match kind {
            "fileClipboardEnded" if fields == 3 => {
                let reason = match p["reason"].as_str() {
                    Some("changed") => "changed",
                    Some("expired") => "expired",
                    Some("canceled") => "canceled",
                    _ => "failed",
                };
                self.invalidate(reason, false);
                return;
            }
            "fileClipboardPrepared"
                if fields == 5
                    && direction
                    && a.phase == Phase::Preparing
                    && p["revision"].as_u64() == Some(self.evidence.revision.into()) =>
            {
                a.phase = Phase::Prepared;
                Message::Prepared(p)
            }
            "fileClipboardOffered"
                if fields == 3
                    && direction
                    && a.phase == Phase::Committing
                    && a.direction == Direction::ToRemote =>
            {
                a.phase = Phase::Live;
                Message::Accepted
            }
            "fileClipboardReadable"
                if fields == 3
                    && direction
                    && a.phase == Phase::Committing
                    && a.direction == Direction::FromRemote =>
            {
                a.phase = Phase::Live;
                Message::Accepted
            }
            "fileClipboardRead"
                if fields == 6
                    && a.direction == Direction::ToRemote
                    && a.phase == Phase::Live
                    && a.reading.is_none() =>
            {
                a.reading = Some(Instant::now() + Duration::from_secs(10));
                self.notices.notify_one();
                Message::Read(p)
            }
            "fileClipboardData"
                if fields == 7
                    && a.direction == Direction::FromRemote
                    && a.phase == Phase::Reading =>
            {
                a.phase = Phase::Live;
                Message::Data(p)
            }
            _ => {
                self.invalidate("failed", true);
                return;
            }
        };
        if a.tx.try_send(msg).is_err() {
            self.invalidate("failed", true);
        }
    }
}

fn authenticate(
    webview: &Webview,
    request: Request<'_>,
    focus: bool,
) -> Result<(Args, Control, Window)> {
    let args: Args = save::args(request)?;
    if !available(true)
        || !valid_id(&args.sid)
        || !valid_id(&args.control_token)
        || args.offer_id.as_deref().is_some_and(|id| !valid_id(id))
    {
        return Err(DENIED);
    }
    let control = authorized(&args.sid, &args.control_token).map_err(|_| DENIED)?;
    let supported = directions(true);
    if args.generation != control.generation
        || !supported.covers(control.session.sharing)
        || args.direction.is_some_and(|d| !supported.supports(d))
    {
        return Err(DENIED);
    }
    let window = Window::capture(webview)?;
    if focus
        && !window
            .pin
            .as_ref()
            .is_some_and(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false))
    {
        return Err(DENIED);
    }
    Ok((args, control, window))
}

fn access(
    session: &Session,
    state: &State,
    window: &Window,
    view: &str,
    generation: u64,
    action: bool,
) -> Result<()> {
    if !session.files_current(state)
        || !state.clips.owner.as_ref().is_some_and(|w| w.same(window))
        || !state.view.as_ref().is_some_and(|v| v.id == view)
        || state.authority.generation != generation
        || (action && !state.flow.interactive())
    {
        return Err(DENIED);
    }
    Ok(())
}

// A dropped invoke must not leave an unobserved confirmation running.
struct Pending {
    session: Arc<Session>,
    id: String,
    armed: bool,
}
impl Drop for Pending {
    fn drop(&mut self) {
        if self.armed {
            worker::end(&self.session, &self.id, "failed");
        }
    }
}
impl Pending {
    async fn receive(mut self, rx: oneshot::Receiver<Value>, deadline: Instant) -> Result<Value> {
        let result = tokio::time::timeout_at(deadline.into(), rx)
            .await
            .map_err(|_| FAILED)?;
        let Ok(value) = result else {
            // The worker or a matching terminal packet owns the reason.
            self.armed = false;
            return Err(FAILED);
        };
        if !value.is_null() {
            let state = self.session.lock();
            if !self.session.files_current(&state)
                || !state
                    .clips
                    .active
                    .as_ref()
                    .is_some_and(|a| a.current(&state, &self.id))
            {
                return Err(FAILED);
            }
        }
        self.armed = false;
        Ok(value)
    }
}

#[tauri::command]
pub async fn rdp_file_clipboard_prepare(webview: Webview, request: Request<'_>) -> Result<Value> {
    let until = Instant::now() + TIME;
    let (args, control, window) = authenticate(&webview, request, true)?;
    let direction = args.direction.ok_or(DENIED)?;
    #[cfg(windows)]
    let version = super::windows::sequence().map_err(|_| FAILED)?;
    #[cfg(not(windows))]
    let version = 0;
    if args.offer_id.is_some() || !matches_sequence(args.sequence, version) {
        return Err(DENIED);
    }
    let session = control.session;
    let permit = WORKERS.try_acquire().map_err(|_| FAILED)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
    let id = secret();
    let (reply, result) = oneshot::channel();
    let (epoch, revision, media_version) = {
        let mut state = session.lock();
        access(
            &session,
            &state,
            &window,
            &args.view_id,
            args.generation,
            true,
        )?;
        if !state.clips.evidence.permits(direction)
            || state.clips.issued >= 4096
            || state.clips.ended.len() >= 7
        {
            return Err(DENIED);
        }
        state.clips.invalidate("changed", true);
        state.clips.issued += 1;
        state.clips.notices.notify_one();
        state.clips.active = Some(Active {
            id: id.clone(),
            direction,
            until,
            sent: false,
            phase: Phase::Selecting,
            generation: args.generation,
            socket: state.view.as_ref().unwrap().key.clone(),
            tx,
            reading: None,
        });
        (
            state.clips.epoch,
            state.clips.evidence.revision,
            state.clips.media_version,
        )
    };
    let pending = Pending {
        session: session.clone(),
        id: id.clone(),
        armed: true,
    };
    let job = worker::Job {
        session: Arc::downgrade(&session),
        id,
        epoch,
        revision,
        direction,
        media_version,
        rx,
        window,
    };
    // A delayed-render clipboard owner can block a native GetClipboardData.
    // A bounded dedicated thread never pins a runtime worker during shutdown.
    std::thread::Builder::new()
        .name("rdp-file-clipboard".into())
        .spawn(move || {
            let _permit = permit;
            job.start(reply, version);
        })
        .map_err(|_| FAILED)?;
    pending.receive(result, until).await
}

fn confirm(
    session: &Session,
    state: &mut State,
    window: &Window,
    args: &Args,
    id: &str,
    reply: Reply,
    until: Instant,
) -> Result<()> {
    access(session, state, window, &args.view_id, args.generation, true)?;
    let a = state
        .clips
        .active
        .as_ref()
        .filter(|a| {
            a.current(state, id) && Some(a.direction) == args.direction && a.phase == Phase::Review
        })
        .ok_or(DENIED)?;
    a.tx.try_send(Message::Confirm(reply, until))
        .map_err(|_| FAILED)?;
    let a = state.clips.active.as_mut().unwrap();
    a.phase = Phase::Confirming;
    // Admission already checked the review deadline; the confirmed transfer
    // now has its own bounded deadline, even near the end of review.
    a.until = until;
    state.clips.notices.notify_one();
    Ok(())
}

#[tauri::command]
pub async fn rdp_file_clipboard_commit(webview: Webview, request: Request<'_>) -> Result<Value> {
    let until = Instant::now() + TIME;
    let (args, control, window) = authenticate(&webview, request, true)?;
    if args.sequence.is_some() {
        return Err(DENIED);
    }
    let id = args.offer_id.clone().ok_or(DENIED)?;
    let session = control.session;
    #[cfg(windows)]
    {
        // Reject stale review before enqueueing. The worker and writer also
        // recheck the same version after any queue delay.
        let current = super::windows::sequence().map_err(|_| FAILED)?;
        let state = session.lock();
        if state.clips.sequence != Some(current) {
            return Err(FAILED);
        }
    }
    let (reply, result) = oneshot::channel();
    confirm(
        &session,
        &mut session.lock(),
        &window,
        &args,
        &id,
        reply,
        until,
    )?;
    Pending {
        session,
        id,
        armed: true,
    }
    .receive(result, until)
    .await
}

#[tauri::command]
pub async fn rdp_file_clipboard_cancel(webview: Webview, request: Request<'_>) -> Result<bool> {
    let (args, control, window) = authenticate(&webview, request, false)?;
    let id = args.offer_id.ok_or(DENIED)?;
    if args.direction.is_some() || args.sequence.is_some() {
        return Err(DENIED);
    }
    let mut state = control.session.lock();
    access(
        &control.session,
        &state,
        &window,
        &args.view_id,
        args.generation,
        false,
    )?;
    if state.clips.active.as_ref().is_some_and(|a| a.id == id) {
        state.clips.invalidate("canceled", true);
    }
    Ok(true)
}
