//! One helper, one active controller and at most one preview per login.
mod capabilities;
mod cleanup;
mod commands;
pub(crate) mod cursor;
mod pacing;
pub use cleanup::recover;
pub mod file_clipboard;
pub mod files;
mod flow;
pub mod frame;
mod handover;
mod ipc;
#[cfg(feature = "desktop")]
pub mod mapping;
use handover::Preview;
pub mod native;
mod protocol;
#[cfg(feature = "desktop")]
pub mod save;
#[cfg(any(
    all(windows, feature = "desktop"),
    all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
mod shared;
mod storage;
#[cfg(test)]
mod tests;
#[cfg(feature = "desktop")]
pub mod upload;
pub use protocol::Envelope;

use crate::{
    errors::{AppError, AppResult},
    models::DbPool,
    service::{host, AppState},
};
use flow::Flow;
use frame::{Frame, FrameConsumer};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, watch, Notify, OwnedSemaphorePermit, Semaphore};

const MAX_JSON: usize = 1024 * 1024;
const TICKET_TTL: Duration = Duration::from_secs(15);
const GRACE: Duration = Duration::from_secs(30);
static SESSIONS: LazyLock<Mutex<HashMap<String, Arc<Session>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const SESSION_LIMIT: usize = 8;
static SLOTS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(SESSION_LIMIT)));

fn secret() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn denied() -> AppError {
    AppError::Forbidden("RDP_ACCESS_DENIED".into())
}

fn invalid() -> AppError {
    AppError::BadRequest("RDP_INVALID_REQUEST".into())
}

fn text_listener(desktop: bool) -> bool {
    #[cfg(all(windows, feature = "desktop"))]
    return desktop && file_clipboard::desktop::listening();
    #[cfg(not(all(windows, feature = "desktop")))]
    {
        let _ = desktop;
        false
    }
}

pub async fn capabilities(desktop: bool) -> Value {
    let checked = tokio::task::spawn_blocking(ipc::helper)
        .await
        .unwrap_or_else(|_| Err(AppError::User("RDP_RUNTIME_UNAVAILABLE".into())));
    let mut renderers = Vec::new();
    if checked.is_ok() {
        if desktop && native::available().await {
            renderers.push("native-wgpu");
        }
        renderers.push("canvas2d");
    }
    let mut result = json!({
        "hostIdentityCheck":true,"available":checked.is_ok(), "handover":true,
        "clipboardDirections":true, "directoryDownload":files::directories_enabled(),
        "renderers":renderers,
        "fileTransfer":checked.is_ok() && files::enabled(),
        "textClipboard":checked.is_ok(), "dynamicResolution":checked.is_ok(),
        "limits":files::limits(),
        "minDimension":200, "maxDimension":8192, "maxPixels":16777216,
    });
    if let Ok(path) = &checked {
        let helper = path.clone();
        if tokio::task::spawn_blocking(move || ipc::has_marker(&helper, ipc::PACING))
            .await
            .unwrap_or(false)
        {
            result["framePacingV1"] = true.into();
        }
        if desktop && cfg!(all(windows, feature = "desktop")) && renderers.contains(&"native-wgpu")
        {
            result["nativeOverlayV1"] = true.into();
        }
        if desktop && cfg!(all(windows, feature = "desktop")) {
            result["clipboardBoundaryV1"] = true.into();
            let init_path = path.clone();
            let audio_path = path.clone();
            if tokio::task::spawn_blocking(move || ipc::has_marker(&audio_path, ipc::AUDIO_V1))
                .await
                .unwrap_or(false)
            {
                result["audioPlaybackV1"] = true.into();
                if tokio::task::spawn_blocking(move || ipc::has_marker(&init_path, ipc::AUDIO_INIT))
                    .await
                    .unwrap_or(false)
                {
                    result["audioInitV1"] = true.into();
                }
            }
        }
        let path = path.clone();
        let listener = text_listener(desktop);
        let (paste, sync) = tokio::task::spawn_blocking(move || {
            let paste = ipc::supports_paste(&path);
            (
                paste,
                paste && listener && ipc::has_marker(&path, ipc::SYNC_V1),
            )
        })
        .await
        .unwrap_or_default();
        if paste {
            result["textPasteV1"] = true.into();
            result["textPasteConfirmV1"] = true.into();
            if sync {
                result["textClipboardSyncV1"] = true.into();
            }
        }
    }
    if renderers.contains(&"native-wgpu") {
        result["nativeWindow"] = true.into();
    }
    #[cfg(all(feature = "desktop", any(target_os = "linux", target_os = "macos")))]
    if desktop && checked.is_ok() && files::enabled() {
        file_clipboard::wait_ready().await;
    }
    let clipboard = file_clipboard::directions(desktop);
    #[cfg(feature = "desktop")]
    if checked.is_ok() && mapping::available(desktop) {
        result["directoryMappingVersion"] = 1.into();
        result["directoryMappingReadOnly"] = true.into();
        mapping::advertise_create(&mut result);
    }
    if checked.is_ok() && (clipboard.to || clipboard.from) {
        clipboard.advertise(&mut result);
    }
    if let Err(e) = checked {
        result["reason"] = e.to_string().into();
    }
    result
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(try_from = "SharingRequest")]
pub struct Sharing {
    drive: bool,
    text_to_remote: bool,
    text_from_remote: bool,
    explicit: bool,
    file_to_remote: bool,
    file_from_remote: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct SharingRequest {
    drive: bool,
    text_clipboard: bool,
    #[serde(deserialize_with = "direction")]
    text_to_remote: Option<bool>,
    #[serde(deserialize_with = "direction")]
    text_from_remote: Option<bool>,
    file_clipboard: bool,
    #[serde(deserialize_with = "direction")]
    file_clipboard_to_remote: Option<bool>,
    #[serde(deserialize_with = "direction")]
    file_clipboard_from_remote: Option<bool>,
}

fn direction<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(d).map(Some)
}

impl TryFrom<SharingRequest> for Sharing {
    type Error = &'static str;
    fn try_from(req: SharingRequest) -> Result<Self, Self::Error> {
        let (to, from, explicit) = match (req.text_to_remote, req.text_from_remote) {
            (Some(to), Some(from)) => (to, from, true),
            (None, None) => (req.text_clipboard, req.text_clipboard, false),
            _ => return Err("RDP_INVALID_CLIPBOARD_DIRECTIONS"),
        };
        if (to || from) != req.text_clipboard {
            return Err("RDP_INVALID_CLIPBOARD_DIRECTIONS");
        }
        let (file_to_remote, file_from_remote) = match (
            req.file_clipboard,
            req.file_clipboard_to_remote,
            req.file_clipboard_from_remote,
        ) {
            (false, None, None) | (false, Some(false), Some(false)) => (false, false),
            (true, Some(to), Some(from)) if to || from => (to, from),
            _ => return Err("RDP_FILE_CLIPBOARD_UNAVAILABLE"),
        };
        Ok(Self {
            drive: req.drive,
            text_to_remote: to,
            text_from_remote: from,
            explicit,
            file_to_remote,
            file_from_remote,
        })
    }
}

impl Sharing {
    fn clips(self) -> bool {
        self.file_to_remote || self.file_from_remote
    }

    fn file_grant(self, payload: &mut Value) {
        payload["fileClipboard"] = self.clips().into();
        if self.clips() {
            payload["fileClipboardToRemote"] = self.file_to_remote.into();
            payload["fileClipboardFromRemote"] = self.file_from_remote.into();
        }
    }

    fn text(self) -> bool {
        self.text_to_remote || self.text_from_remote
    }

    fn for_view(mut self, guest: bool) -> Self {
        if guest && !self.explicit {
            self.text_to_remote = false;
            self.text_from_remote = false;
        }
        self
    }

    fn configure(self, payload: &mut Value) {
        payload["textClipboard"] = self.text().into();
        self.file_grant(payload);
        if self.clips() {
            payload["fileClipboardVersion"] = 1.into();
        }
        // Old strict helpers can still handle a disabled clipboard. A
        // directional grant must never be retried as an aggregate grant.
        if self.explicit && self.text() {
            payload["textToRemote"] = self.text_to_remote.into();
            payload["textFromRemote"] = self.text_from_remote.into();
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Create {
    #[serde(default, deserialize_with = "expected_host")]
    expected_host: Option<ExpectedHost>,
    #[serde(default = "default_volume", deserialize_with = "audio_volume")]
    audio_volume: u8,
    #[serde(default)]
    frame_mode: pacing::Mode,
    host_id: i64,
    width: i64,
    height: i64,
    password: Option<String>,
    #[serde(default)]
    sharing: Sharing,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedHost {
    addr: String,
    port: String,
    username: String,
    domain: String,
}

fn default_volume() -> u8 {
    100
}

fn audio_volume<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    let v = u8::deserialize(d)?;
    if v > 100 {
        return Err(serde::de::Error::custom("invalid audio volume"));
    }
    Ok(v)
}

fn expected_host<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<ExpectedHost>, D::Error> {
    struct Object;
    impl<'de> serde::de::Visitor<'de> for Object {
        type Value = ExpectedHost;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("RDP target object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            ExpectedHost::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object).map(Some)
}
impl ExpectedHost {
    fn matches(&self, addr: &str, port: &str, username: &str, domain: &str) -> bool {
        self.addr == addr && self.port == port && self.username == username && self.domain == domain
    }
}

struct Authority {
    token: String,
    generation: u64,
}

impl Default for Authority {
    fn default() -> Self {
        Self {
            token: secret(),
            generation: 1,
        }
    }
}

struct Ticket {
    generation: u64,
    handover: bool,
    token: String,
    issued: Instant,
    view: Option<String>,
}

impl Ticket {
    fn new(view: Option<String>, generation: u64) -> Self {
        Self {
            generation,
            handover: false,
            token: secret(),
            issued: Instant::now(),
            view,
        }
    }

    fn valid(&self, token: &str, view: &str) -> bool {
        self.issued.elapsed() < TICKET_TTL
            && self.view.as_deref().is_none_or(|v| v == view)
            && bool::from(self.token.as_bytes().ct_eq(token.as_bytes()))
    }
}

pub enum Output {
    Json(Value),
    Frame(Frame),
}

struct View {
    // Never use a caller-supplied viewId as the identity of a socket.
    key: String,
    id: String,
    tx: mpsc::Sender<Output>,
    cursor: watch::Sender<Option<cursor::Notice>>,
}

impl FrameConsumer for View {
    fn submit(&self, frame: Frame) -> io::Result<()> {
        self.tx
            .try_send(Output::Frame(frame))
            .map_err(|_| io::ErrorKind::WouldBlock.into())
    }
}

#[derive(Default)]
struct State {
    pacing: pacing::Link,
    audio_requested: bool,
    initial_volume: Option<u8>,
    audio: Option<Value>,
    audio_dirty: bool,
    paste: protocol::Paste,
    text_listener: bool,
    authority: Authority,
    guest: bool,
    home: Option<View>,
    preview: Option<Preview>,
    capabilities: Option<capabilities::Capabilities>,
    clips: file_clipboard::Link,
    #[cfg(feature = "desktop")]
    mapping: mapping::Link,
    ticket: Option<Ticket>,
    view: Option<View>,
    detached: Option<Instant>,
    size: Option<(u32, u32)>,
    certificate: Option<Value>,
    // Recheck the approved certificate at ready, including its expiry.
    remember: Option<Value>,
    flow: Flow,
    native: Option<native::Binding>,
    #[cfg(all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    unix_pane: Option<native::unix::Lease>,
    #[cfg(any(
        test,
        all(windows, feature = "desktop"),
        all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    native_cursor: Option<native::cursor::Link>,
    #[cfg(any(
        all(windows, feature = "desktop"),
        all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    shared: shared::Link,
    #[cfg(any(
        test,
        all(windows, feature = "desktop"),
        all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    revision: u64,
    #[cfg(any(
        test,
        all(windows, feature = "desktop"),
        all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    layout_pending: Option<native::WindowKey>,
    // Only an acknowledged handover can nominate a native guest. A resume
    // ticket can change a canvas view ID but cannot nominate another window.
    #[cfg(any(test, feature = "desktop"))]
    native_guest: Option<String>,
    #[cfg(feature = "desktop")]
    saves: save::Vault,
    #[cfg(feature = "desktop")]
    uploads: upload::Vault,
    started: bool,
    closed: bool,
    revoked: bool,
    drive_retired: bool,
}

pub struct Session {
    pub sid: String,
    host: String,
    port: u16,
    db: DbPool,
    sharing: Sharing,
    drive: Option<Arc<files::Drive>>,
    state: Mutex<State>,
    commands: commands::Sender,
    start: Notify,
    handover_change: Notify,
    stop: watch::Sender<bool>,
    exited: watch::Sender<bool>,
    _permit: OwnedSemaphorePermit,
}

pub async fn create(app: &AppState, req: Create) -> AppResult<Value> {
    #[cfg(feature = "desktop")]
    let created = Instant::now();
    let path = tokio::task::spawn_blocking(ipc::helper)
        .await
        .map_err(|_| AppError::User("RDP_RUNTIME_UNAVAILABLE".into()))??;
    if req.sharing.clips() && !file_clipboard::directions(app.desktop).covers(req.sharing) {
        return Err(AppError::User("RDP_FILE_CLIPBOARD_UNAVAILABLE".into()));
    }
    host::validate_size(req.width, req.height)?;
    // Read credentials and the domain in one SQLite snapshot.
    let mut tx = app.db.begin().await?;
    let mut saved =
        sqlx::query_as::<_, crate::models::Host>("SELECT * FROM hosts WHERE id=? AND is_del=0")
            .bind(req.host_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| AppError::NotFound("RDP_HOST_REQUIRED".into()))?;
    if saved.protocol != "rdp" {
        return Err(AppError::BadRequest("RDP_HOST_REQUIRED".into()));
    }
    let profile = sqlx::query_as::<_, crate::models::RdpProfile>(
        "SELECT * FROM rdp_profiles WHERE host_id=?",
    )
    .bind(req.host_id)
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or_default();
    tx.commit().await?;
    if req
        .expected_host
        .as_ref()
        .is_some_and(|h| !h.matches(&saved.addr, &saved.port, &saved.username, &profile.domain))
    {
        return Err(AppError::Conflict("RDP_HOST_CHANGED".into()));
    }
    let (port, username, domain) =
        host::rdp_target(&saved.addr, &saved.port, &saved.username, &profile)?;
    if let Ok(allowed) = std::env::var("ASHELL_RDP_ALLOWED_TARGETS") {
        let target = format!("{}:{}", saved.addr, port);
        if !allowed
            .split(',')
            .any(|s| s.trim().eq_ignore_ascii_case(&target))
        {
            return Err(denied());
        }
    }
    let password = match req.password {
        Some(p) => p,
        None => {
            host::decrypt_credentials(&app.config.crypto_key, &mut saved)?;
            saved.password.take().unwrap_or_default()
        }
    };
    if password.is_empty() {
        return Err(AppError::User("RDP_PASSWORD_REQUIRED".into()));
    }
    if password.len() > 4096 || password.contains('\0') {
        return Err(invalid());
    }
    let permit = SLOTS
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::Conflict("RDP_SESSION_LIMIT".into()))?;
    let sid = secret();
    let mut payload = json!({
        "host":saved.addr, "port":port, "username":username, "domain":domain,
        "password":password, "width":req.width, "height":req.height,
    });
    req.sharing.configure(&mut payload);
    let drive = if req.sharing.drive {
        let drive = files::Drive::new(&sid, &app.config.db_path)?;
        payload["drivePath"] = Value::String(drive.path()?.to_owned());
        Some(Arc::new(drive))
    } else {
        None
    };
    let db_path = app.config.db_path.clone();
    let exchange = drive.clone();
    let audio_requested = app.desktop && cfg!(all(windows, feature = "desktop"));
    let initial_volume = audio_requested.then_some(req.audio_volume);
    let stamp_text = text_listener(app.desktop) && req.sharing.explicit && req.sharing.text();
    let frame_mode = req.frame_mode.name();
    let retry =
        pacing::RetryKey::new((&db_path, req.host_id, &saved.addr, port, &username, &domain));
    let disable_avc = retry.take();
    let child = tokio::task::spawn_blocking(move || {
        ipc::spawn_with_audio(
            path,
            &db_path,
            exchange.as_deref(),
            initial_volume,
            frame_mode,
            disable_avc,
            stamp_text,
        )
    })
    .await
    .map_err(|_| AppError::User("RDP_HELPER_START_FAILED".into()))??;
    let ticket = Ticket::new(None, 1);
    let authority = Authority::default();
    let response = json!({"sid":sid,"controlToken":authority.token,"ticket":ticket.token});
    let (commands, rx) = commands::channel(256);
    #[cfg(feature = "desktop")]
    let mapping = mapping::Link::new(
        app.desktop,
        created,
        req.host_id,
        &saved.addr,
        port,
        &username,
        &domain,
    );
    #[cfg(all(feature = "desktop", target_os = "macos"))]
    let mapping = mapping.with_registry(std::path::Path::new(&app.config.db_path));
    let session = Arc::new(Session {
        sid: sid.clone(),
        db: app.db.clone(),
        host: saved.addr,
        port,
        sharing: req.sharing,
        drive,
        commands,
        state: Mutex::new(State {
            audio_requested,
            text_listener: stamp_text,
            initial_volume,
            pacing: pacing::Link {
                retry: (!disable_avc).then_some(retry),
                ..Default::default()
            },
            authority,
            #[cfg(feature = "desktop")]
            mapping,
            ticket: Some(ticket),
            detached: Some(Instant::now()),
            ..Default::default()
        }),
        start: Notify::new(),
        handover_change: Notify::new(),
        stop: watch::channel(false).0,
        exited: watch::channel(false).0,
        _permit: permit,
    });
    SESSIONS.lock().unwrap().insert(sid, session.clone());
    // Capture the guard before the first poll. Dropping a cancelled supervisor
    // also retires the registered session and any native binding.
    let guard = SupervisorGuard(session.clone());
    tokio::spawn(async move {
        let _guard = guard;
        ipc::supervise(
            session,
            child,
            rx,
            json!({"type":"connect","payload":payload}),
        )
        .await;
    });
    Ok(response)
}

struct SupervisorGuard(Arc<Session>);

impl Drop for SupervisorGuard {
    fn drop(&mut self) {
        if !self.0.state.is_poisoned() {
            self.0.finish();
        }
    }
}

// Re-check the generation under the state mutex at the operation boundary.
pub struct Control {
    session: Arc<Session>,
    generation: u64,
}

pub fn authorized(sid: &str, control: &str) -> AppResult<Control> {
    let session = SESSIONS
        .lock()
        .unwrap()
        .get(sid)
        .cloned()
        .ok_or_else(denied)?;
    let state = session.lock();
    if state.closed || !bool::from(state.authority.token.as_bytes().ct_eq(control.as_bytes())) {
        return Err(denied());
    }
    let generation = state.authority.generation;
    drop(state);
    Ok(Control {
        session,
        generation,
    })
}

pub fn attach(
    ticket: &str,
    view: String,
) -> AppResult<(Arc<Session>, String, cursor::CanvasOutput)> {
    if !valid_id(&view) || ticket.len() != 32 {
        return Err(denied());
    }
    let sessions: Vec<_> = SESSIONS.lock().unwrap().values().cloned().collect();
    for session in sessions {
        let mut state = session.lock();
        #[cfg(feature = "desktop")]
        if state.mapping.blocks_attach() {
            continue;
        }
        if state.closed || state.detached.is_some_and(|t| t.elapsed() >= GRACE) {
            continue;
        }
        let Some(grant) = state
            .ticket
            .as_ref()
            .filter(|t| t.generation == state.authority.generation && t.valid(ticket, &view))
        else {
            continue;
        };
        let (tx, rx) = mpsc::channel(16);
        let (cursor, updates) = watch::channel(None);
        let rx = cursor::CanvasOutput::new(rx, updates);
        let key = secret();
        let target = View {
            key: key.clone(),
            id: view,
            tx,
            cursor,
        };
        let handover = grant.handover;
        let issued = grant.issued;
        state.ticket = None;
        if handover {
            session.begin_preview(&mut state, target, issued)?;
        } else {
            if state.view.is_some() {
                return Err(denied());
            }
            #[cfg(any(
                test,
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            {
                state.revision = 0;
            }
            state.view = Some(target);
            state.detached = None;
            if state.started {
                session.reset_files(&mut state);
                session.reset_text(&mut state)?;
            }
            if !state.started {
                state.started = true;
                session.start.notify_one();
            } else if let Some(cert) = &state.certificate {
                session.emit(&state, "certificate", cert.clone());
            } else if let Some((width, height)) = state.size {
                session.emit(&state, "ready", json!({"width":width,"height":height}));
                session.publish_audio(&mut state);
                session.publish_pacing(&mut state);
                if state.has_snapshot() {
                    session.emit(
                        &state,
                        "capabilities",
                        state
                            .capabilities
                            .unwrap_or_default()
                            .payload(session.sharing.for_view(state.guest)),
                    );
                }
                state.reset_flow(true);
                session.command("refresh", json!({}))?;
            }
        }
        drop(state);
        return Ok((session, key, rx));
    }
    Err(denied())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
}

impl Session {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub async fn input_ready(&self) {
        self.commands.ready().await;
    }

    fn command(&self, kind: &str, payload: Value) -> AppResult<()> {
        self.commands
            .try_send(json!({"type":kind,"payload":payload}))
            .map_err(|_| {
                // Do not continue a session that could have dropped a release event.
                self.stop.send_replace(true);
                AppError::Conflict("RDP_HELPER_BUSY".into())
            })
    }

    async fn expire_detached(&self) {
        let mut restricted = None;
        let mut warned = None;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            {
                let mut state = self.lock();
                if state.pacing.dirty {
                    self.publish_pacing(&mut state);
                }
                if state.audio_dirty {
                    self.publish_audio(&mut state);
                }
            }
            #[cfg(feature = "desktop")]
            self.lock().uploads.expire(Instant::now());
            if self.lock().detached.is_some_and(|t| t.elapsed() >= GRACE) {
                return;
            }
            if let Some(drive) = self.drive.clone() {
                // Only loss of the trusted root revokes this exchange. Keep
                // monitoring while limited so cleanup can restore capacity.
                let check = drive.clone();
                let warning = match tokio::task::spawn_blocking(move || check.audit()).await {
                    Ok(Ok(warning)) => warning,
                    _ => {
                        drive.revoke();
                        Some("RDP_FILE_UNSAFE")
                    }
                };
                let mode = if drive.revoked() {
                    Some("driveStop")
                } else if warning.is_some_and(|code| code != "RDP_FILE_NOT_READY") {
                    Some("driveLimit")
                } else {
                    None
                };
                if mode != restricted {
                    // Independent of the renderer command overflow policy.
                    let kind = mode.unwrap_or("driveResume");
                    if self
                        .commands
                        .send(json!({"type":kind,"payload":{}}))
                        .await
                        .is_ok()
                    {
                        restricted = mode;
                    }
                }
                let mut state = self.lock();
                if drive.revoked() && !state.drive_retired {
                    state.retire_drive();
                    if let Some(view) = &state.view {
                        self.notify(&state, view, "capabilities", self.owner_caps(&state));
                    }
                }
                if let (Some(code), Some(view)) = (warning, &state.view) {
                    if view.tx.capacity() > 2
                        && warned.as_ref() != Some(&(code, view.key.clone()))
                        && self.notify(&state, view, "fileWarning", json!({"code":code}))
                    {
                        warned = Some((code, view.key.clone()));
                    }
                } else {
                    warned = None;
                }
            }
        }
    }

    fn finish(&self) {
        self.close_locked(self.lock());
    }

    fn close_locked(&self, mut state: MutexGuard<'_, State>) {
        if state.closed {
            return;
        }
        self.paste_pipe_closed(&mut state);
        state.closed = true;
        #[cfg(feature = "desktop")]
        state.mapping.close();
        state.clips = Default::default();
        #[cfg(feature = "desktop")]
        state.saves.close();
        #[cfg(feature = "desktop")]
        state.uploads.retire();
        state.flow.cursor = None;
        state.drop_native();
        #[cfg(any(
            all(windows, feature = "desktop"),
            all(
                feature = "desktop",
                any(target_os = "linux", target_os = "macos"),
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        ))]
        {
            // A file stream can hold the session Arc beyond helper shutdown.
            state.shared = shared::Link::default();
        }
        self.emit(&state, "closed", json!({}));
        if let Some(home) = state.home.take() {
            self.notify(&state, &home, "closed", json!({}));
        }
        if let Some(preview) = state.preview.take() {
            self.notify(&state, &preview.target, "closed", json!({}));
        }
        state.view = None;
        state.ticket = None;
        drop(state);
        self.stop.send_replace(true);
        SESSIONS.lock().unwrap().remove(&self.sid);
        if let Some(drive) = &self.drive {
            drive.revoke();
        }
    }
}

impl Control {
    fn current(&self) -> AppResult<MutexGuard<'_, State>> {
        let state = self.session.lock();
        if state.closed || state.authority.generation != self.generation {
            return Err(denied());
        }
        Ok(state)
    }

    // Only admission is fenced. Body streaming outlives the initiating view.
    pub fn with_drive<T>(
        &self,
        action: impl FnOnce(Arc<files::Drive>) -> AppResult<T>,
    ) -> AppResult<T> {
        self.drive_action(false, action)
    }

    pub fn with_upload<T>(
        &self,
        action: impl FnOnce(Arc<files::Drive>) -> AppResult<T>,
    ) -> AppResult<T> {
        self.drive_action(true, action)
    }

    fn drive_action<T>(
        &self,
        upload: bool,
        action: impl FnOnce(Arc<files::Drive>) -> AppResult<T>,
    ) -> AppResult<T> {
        let state = self.current()?;
        if state.view.is_none()
            || state.size.is_none()
            || state.certificate.is_some()
            || (upload && state.drive_denied())
        {
            return Err(denied());
        }
        action(self.session.drive.clone().ok_or_else(denied)?)
    }

    pub async fn sharing(&self, requested: Sharing) -> AppResult<Value> {
        let active = self.session.sharing.for_view(self.current()?.guest);
        let revoked = (active.drive && !requested.drive)
            || (active.file_to_remote && !requested.file_to_remote)
            || (active.file_from_remote && !requested.file_from_remote)
            || (active.text_to_remote && !requested.text_to_remote)
            || (active.text_from_remote && !requested.text_from_remote);
        let reconnect = active.drive != requested.drive
            || active.file_to_remote != requested.file_to_remote
            || active.file_from_remote != requested.file_from_remote
            || active.text_to_remote != requested.text_to_remote
            || active.text_from_remote != requested.text_from_remote;
        // CLIPRDR can have an outstanding data request. Close the helper and
        // invalidate queued output rather than leaving a live revoked mapping.
        if revoked {
            {
                let mut state = self.current()?;
                state.revoked = true;
                self.session.close_locked(state);
            }
            self.wait_for_exit().await?;
        }
        let mut result = json!({
            "drive":!revoked && active.drive,
            "textClipboard":!revoked && active.text(),
            "textToRemote":!revoked && active.text_to_remote,
            "textFromRemote":!revoked && active.text_from_remote,
            "fileClipboard":false,
            "requiresReconnect":reconnect,
            "disconnected":revoked,
            "reason":if reconnect { Some("RDP_RECONNECT_REQUIRED") } else { None }
        });
        if !revoked {
            active.file_grant(&mut result);
        }
        Ok(result)
    }

    pub async fn disconnect(&self) -> AppResult<()> {
        self.session.close_locked(self.current()?);
        self.wait_for_exit().await
    }

    async fn wait_for_exit(&self) -> AppResult<()> {
        let mut exited = self.session.exited.subscribe();
        #[cfg(feature = "desktop")]
        let released = self.session.lock().mapping.released();
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            exited.wait_for(|done| *done).await.map_err(|_| ())?;
            #[cfg(feature = "desktop")]
            if let Some(mut worker) = released {
                worker.wait_for(|done| *done).await.map_err(|_| ())?;
            }
            Ok::<(), ()>(())
        })
        .await;
        match result {
            Ok(Ok(_)) => Ok(()),
            _ => Err(AppError::Conflict("RDP_CLEANUP_PENDING".into())),
        }
    }
}

pub fn shutdown() {
    let sessions: Vec<_> = SESSIONS.lock().unwrap().values().cloned().collect();
    for session in sessions {
        session.finish();
    }
    // Both Tauri exit and graceful server shutdown have synchronous hooks.
    // Give supervisors time to reap the children before the runtime cancels
    // them. The last Session field releases its slot after dropping the drive.
    // Never block a single-thread runtime that must itself run the supervisors.
    if SLOTS.available_permits() == SESSION_LIMIT {
        return;
    }
    let drain = || {
        let until = Instant::now() + Duration::from_secs(2);
        while SLOTS.available_permits() < SESSION_LIMIT && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) if runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(drain);
        }
        Err(_) => drain(),
        _ => {} // A surviving lease is retried at next startup.
    }
}
