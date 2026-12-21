//! Only the trusted main WebView can obtain a grant. No path, mode or
//! authority is ever taken from HTTP create, or from the remote device.
use super::{tree, worker, Link, MODE, NAME, TICKET_TTL, WRITE_MODE};
use crate::{
    models::DbPool,
    service::{
        host,
        rdp::{
            authorized, files, ipc,
            save::{args, Window},
            secret, Control, State, SESSIONS, SESSION_LIMIT,
        },
    },
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tauri::{ipc::Request, Webview};
use tauri_plugin_dialog::{
    DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
};
use tokio::sync::{oneshot, Semaphore};

const DENIED: &str = "RDP_ACCESS_DENIED";
const TTL: Duration = Duration::from_secs(300);
type Result<T> = std::result::Result<T, &'static str>;
static DB: OnceLock<DbPool> = OnceLock::new();
static DIALOG: Semaphore = Semaphore::const_new(1);
static MAIN_GENERATION: AtomicU64 = AtomicU64::new(0);
static CHECKS: Semaphore = Semaphore::const_new(SESSION_LIMIT);
static CHOICES: LazyLock<Mutex<HashMap<String, Choice>>> = LazyLock::new(Default::default);

#[cfg(test)]
#[path = "../tests/mapping/grants.rs"]
mod tests;

pub(crate) fn install(db: &DbPool) {
    let _ = DB.set(db.clone());
}
pub(super) fn installed() -> bool {
    DB.get().is_some()
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Target {
    id: i64,
    host: String,
    port: u16,
    username: String,
    domain: String,
}

impl Target {
    pub(super) fn new(id: i64, host: &str, port: u16, username: &str, domain: &str) -> Self {
        Self {
            id,
            host: host.into(),
            port,
            username: username.into(),
            domain: domain.into(),
        }
    }
    async fn lookup(db: &DbPool, id: i64) -> Result<Self> {
        if !(1..=9_007_199_254_740_991).contains(&id) || !files::enabled() {
            return Err(DENIED);
        }
        let saved = host::get_by_id(db, id).await.map_err(|_| DENIED)?;
        if saved.protocol != "rdp" {
            return Err(DENIED);
        }
        let (port, user, domain) = host::rdp_target(
            &saved.addr,
            &saved.port,
            &saved.username,
            &saved.rdp_profile.unwrap_or_default(),
        )
        .map_err(|_| DENIED)?;
        if saved
            .addr
            .chars()
            .chain(user.chars())
            .chain(domain.chars())
            .any(tree::invisible)
        {
            return Err(DENIED);
        }
        Ok(Self::new(id, &saved.addr, port, &user, &domain))
    }
    async fn verify(&self, db: &DbPool) -> Result<()> {
        if Self::lookup(db, self.id).await? != *self {
            return Err(DENIED);
        }
        Ok(())
    }
    fn write_prompt(&self, path: &str) -> String {
        format!("本次连接可读取整个目录及其子目录，并在其中新建真实普通文件，消耗本机空间。不能覆盖、改名、删除、改属性或新建目录。断开不会撤回已创建的文件或已复制的数据。请勿向不可信主机开放，也不要选择敏感目录。\n\
        This host can read the entire tree and create real files in existing directories, consuming local disk space. No overwrite, rename, deletion, attribute changes or new folders. Disconnecting leaves created files and copied data in place. Do not allow untrusted hosts or sensitive folders.\n\n\
        主机 Host　{}\n端口 Port　{}\n账号 Account　{}\n域 Domain　{}\n远端名称 Remote name　AShellDir (ASHDIR)\n本机目录 Local folder　{}",
        self.host,self.port,self.username,if self.domain.is_empty(){"（无 / none）"}else{&self.domain},path)
    }
    fn prompt(&self, path: &str) -> String {
        format!("允许远端在本次连接期间列出、读取并复制整个目录及其子目录中的文件（包括新增文件）？\n只读映射不能修改原件。断开后已复制的数据无法收回。\n\n目标主机　{}\n端口　{}\n账号　{}\n域　{}\n远端名称　AShellDir（可能显示为 ASHDIR）\n本机目录　{}",
            self.host,self.port,self.username,if self.domain.is_empty(){"（无）"}else{&self.domain},path)
    }
}

struct Choice {
    window: Window,
    target: Target,
    root: Arc<tree::Root>,
    issued: Instant,
    claimed: bool,
    _expiry: oneshot::Sender<()>,
}
impl Choice {
    fn accepts(&self, window: &Window, state: &State) -> bool {
        self.window.same(window)
            && self.issued.elapsed() < TTL
            && state.mapping.target.as_ref() == Some(&self.target)
            && state.mapping.created.is_some_and(|t| t >= self.issued)
            && state
                .ticket
                .as_ref()
                .is_some_and(|t| t.issued >= self.issued)
    }
}

fn main_window(webview: &Webview) -> Result<Window> {
    let w = Window::capture(webview)?;
    if w.label != "main" {
        return Err(DENIED);
    }
    Ok(w)
}

fn current(webview: &Webview, window: &Window) -> Result<()> {
    if !window.same(&main_window(webview)?) || !files::enabled() {
        return Err(DENIED);
    }
    Ok(())
}

pub fn window_destroyed(label: &str) {
    if label == "main" {
        MAIN_GENERATION.fetch_add(1, Ordering::SeqCst);
        let expired = std::mem::take(&mut *CHOICES.lock().unwrap());
        if !expired.is_empty() {
            tauri::async_runtime::spawn_blocking(move || drop(expired));
        }
    }
    let sessions: Vec<_> = SESSIONS.lock().unwrap().values().cloned().collect();
    for session in sessions {
        let mut state = session.lock();
        if !state.mapping.binding && !state.mapping.bound() {
            continue;
        }
        // Closing the guest during a normal return must not revoke the
        // main window's session. A destroyed granting main window is final.
        if label == "main"
            || (state.guest
                && state.home.is_none()
                && !state.moving()
                && state
                    .native_guest
                    .as_ref()
                    .is_some_and(|v| label == format!("ashell-rdp-{v}")))
        {
            state.mapping.close();
            session.stop.send_replace(true);
        }
    }
}

async fn inspect<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let slot = CHECKS.try_acquire().map_err(|_| DENIED)?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        f()
    })
    .await
    .map_err(|_| DENIED)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Choose {
    host_id: i64,
    mode: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Discard {
    mapping_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Bind {
    mapping_id: String,
    sid: String,
    control_token: String,
}

#[tauri::command]
pub async fn rdp_mapping_choose(webview: Webview, request: Request<'_>) -> Result<Option<Value>> {
    let Choose { host_id, mode } = args(request)?;
    let generation = MAIN_GENERATION.load(Ordering::SeqCst);
    let window = main_window(&webview)?;
    if !choose_allowed(host_id, &mode) || CHOICES.lock().unwrap().len() >= SESSION_LIMIT {
        return Err(DENIED);
    }
    let db = DB.get().ok_or(DENIED)?;
    let slot = DIALOG.try_acquire().map_err(|_| DENIED)?;
    inspect(|| {
        (super::available(true) && ipc::helper().is_ok())
            .then_some(())
            .ok_or(DENIED)
    })
    .await?;
    let target = Target::lookup(db, host_id).await?;
    current(&webview, &window)?;
    let parent = window.pin.as_ref().ok_or(DENIED)?;
    let (tx, rx) = oneshot::channel();
    parent
        .dialog()
        .file()
        .set_parent(parent)
        .pick_folder(move |path| {
            let _ = tx.send((slot, path));
        });
    let (slot, path) = tokio::time::timeout(TTL, rx)
        .await
        .map_err(|_| DENIED)?
        .map_err(|_| DENIED)?;
    let Some(path) = path else { return Ok(None) };
    current(&webview, &window)?;
    target.verify(db).await?;
    let path = path.into_path().map_err(|_| DENIED)?;
    let root = inspect(move || tree::Root::select(&path).map(Arc::new).map_err(|_| DENIED)).await?;
    target.verify(db).await?;
    current(&webview, &window)?;
    let creates = mode == WRITE_MODE;
    let (tx, rx) = oneshot::channel();
    parent
        .dialog()
        .message(if creates {
            target.write_prompt(root.path())
        } else {
            target.prompt(root.path())
        })
        .parent(parent)
        .title(if creates {
            "RDP 读取和新建文件 / Read and create files"
        } else {
            "RDP 只读目录映射"
        })
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::YesNo)
        .show(move |ok| {
            let _ = tx.send((slot, ok));
        });
    let (slot, ok) = tokio::time::timeout(TTL, rx)
        .await
        .map_err(|_| DENIED)?
        .map_err(|_| DENIED)?;
    if !ok {
        return Ok(None);
    }
    if creates {
        let check = root.clone();
        inspect(move || check.verify().map_err(|_| DENIED)).await?;
        target.verify(db).await?;
        current(&webview, &window)?;
        let (tx, rx) = oneshot::channel();
        // The first (default) and cancellation responses are both negative.
        // Never use a boolean callback or treat closing the sheet as consent.
        parent
            .dialog()
            .message(target.write_prompt(root.path()))
            .parent(parent)
            .title("再次确认本机写入 / Confirm local file creation")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::YesNoCancelCustom(
                "取消 / Cancel".into(),
                ALLOW_CREATE.into(),
                "关闭 / Close".into(),
            ))
            .show_with_result(move |answer| {
                let _slot = slot;
                let _ = tx.send(explicit_create(answer));
            });
        if !tokio::time::timeout(TTL, rx)
            .await
            .map_err(|_| DENIED)?
            .map_err(|_| DENIED)?
        {
            return Ok(None);
        }
    }
    current(&webview, &window)?;
    let root = inspect(move || {
        root.verify().map_err(|_| DENIED)?;
        let mut root = Arc::try_unwrap(root).map_err(|_| DENIED)?;
        root.creates = creates;
        Ok(Arc::new(root))
    })
    .await?;
    target.verify(db).await?;
    current(&webview, &window)?;
    let id = secret();
    let (tx, rx) = oneshot::channel();
    let mut choices = CHOICES.lock().unwrap();
    if choices.len() >= SESSION_LIMIT
        || choices.contains_key(&id)
        || MAIN_GENERATION.load(Ordering::SeqCst) != generation
    {
        return Err(DENIED);
    }
    choices.insert(
        id.clone(),
        Choice {
            window,
            target,
            root,
            issued: Instant::now(),
            claimed: false,
            _expiry: tx,
        },
    );
    let key = id.clone();
    tokio::spawn(async move {
        if tokio::time::timeout(TTL, rx).await.is_err() {
            let mut choices = CHOICES.lock().unwrap();
            if choices.get(&key).is_some_and(|c| c.issued.elapsed() >= TTL) {
                choices.remove(&key);
            }
        }
    });
    Ok(Some(json!({"mappingId":id,"remoteName":NAME,"mode":mode})))
}

#[tauri::command]
pub async fn rdp_mapping_discard(webview: Webview, request: Request<'_>) -> Result<bool> {
    let Discard { mapping_id } = args(request)?;
    let window = main_window(&webview)?;
    let mut choices = CHOICES.lock().unwrap();
    if choices
        .get(&mapping_id)
        .is_some_and(|c| c.window.same(&window))
    {
        choices.remove(&mapping_id);
    }
    Ok(true)
}

const ALLOW_CREATE: &str = "允许新建文件 / Allow file creation";
fn explicit_create(answer: MessageDialogResult) -> bool {
    matches!(answer,MessageDialogResult::Custom(label) if label==ALLOW_CREATE)
}
fn choose_allowed(id: i64, mode: &str) -> bool {
    (1..=9_007_199_254_740_991).contains(&id)
        && (mode == MODE || (mode == WRITE_MODE && super::can_create()))
}

impl Link {
    // Invalidate login immediately, leaving a short window for the owner's
    // existing DELETE to observe and await cleanup. The supervisor closes
    // even if the Tauri reply or the subsequent DELETE was lost.
    fn abandon(state: &mut State) {
        state.ticket = None;
        state.mapping.binding = true;
        state.mapping.abandoned = Some(Instant::now() + Duration::from_secs(3));
        state.mapping.timer.notify_one();
    }

    pub(super) fn fresh(state: &State) -> bool {
        !state.closed
            && !state.started
            && !state.revoked
            && !state.guest
            && !state.moving()
            && state.authority.generation == 1
            && state.view.is_none()
            && state.size.is_none()
            && state.certificate.is_none()
            && !state.mapping.bound()
            && state.mapping.target.is_some()
            && state.ticket.as_ref().is_some_and(|t| {
                t.generation == 1
                    && t.issued.elapsed() < TICKET_TTL
                    && t.view.is_none()
                    && !t.handover
            })
    }
}

// Reserve the attach boundary before async host and filesystem verification.
// No UI, DB, filesystem work or blocking wait while either mutex is held.
struct Reservation {
    control: Control,
    key: String,
    committed: bool,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let mut choices = CHOICES.lock().unwrap();
        if choices.get(&self.key).is_some_and(|c| c.claimed) {
            choices.remove(&self.key);
        }
        drop(choices);
        let s = &self.control.session;
        let mut state = s.lock();
        if state.mapping.binding && !state.started && !state.closed {
            Link::abandon(&mut state);
        }
    }
}

impl Reservation {
    fn begin(
        control: Control,
        key: String,
        window: &Window,
    ) -> Result<(Self, Target, Arc<tree::Root>, Instant)> {
        let mut choices = CHOICES.lock().unwrap();
        let mut state = control.current().map_err(|_| DENIED)?;
        if state.mapping.binding || state.started || state.mapping.bound() {
            return Err(DENIED);
        }
        if !Link::fresh(&state)
            || key.len() != 32
            || !key
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            Link::abandon(&mut state);
            return Err(DENIED);
        }
        let Some(c) = choices
            .get_mut(&key)
            .filter(|c| !c.claimed && c.window.same(window))
        else {
            Link::abandon(&mut state);
            return Err(DENIED);
        };
        if c.target.host != control.session.host
            || c.target.port != control.session.port
            || !c.accepts(window, &state)
        {
            let failed = choices.remove(&key);
            Link::abandon(&mut state);
            drop(state);
            drop(choices);
            drop(failed);
            return Err(DENIED);
        }
        c.claimed = true;
        state.mapping.binding = true;
        let until = state.ticket.as_ref().unwrap().issued + TICKET_TTL;
        drop(state);
        Ok((
            Self {
                control,
                key,
                committed: false,
            },
            c.target.clone(),
            c.root.clone(),
            until,
        ))
    }
    async fn finish(
        self,
        webview: &Webview,
        window: &Window,
        target: Target,
        root: Arc<tree::Root>,
        until: Instant,
    ) -> Result<Value> {
        let s = &self.control.session;
        target.verify(&s.db).await?;
        let weak = Arc::downgrade(s);
        let lease = inspect(move || {
            root.verify().map_err(|_| DENIED)?;
            worker(weak, root, until).map_err(|_| DENIED)
        })
        .await?;
        target.verify(&s.db).await?;
        current(webview, window)?;
        self.commit(window, lease)
    }

    fn commit(mut self, window: &Window, lease: super::Lease) -> Result<Value> {
        let s = &self.control.session;
        let mut choices = CHOICES.lock().unwrap();
        let mut state = self.control.current().map_err(|_| DENIED)?;
        if !Link::fresh(&state)
            || !state.mapping.binding
            || *s.stop.borrow()
            || !choices.get(&self.key).is_some_and(|c| {
                c.claimed && c.root.creates == lease.creates && c.accepts(window, &state)
            })
        {
            return Err(DENIED);
        }
        choices.remove(&self.key);
        let mode = lease.mode();
        state.mapping.lease = Some(lease);
        state.mapping.binding = false;
        state.mapping.timer.notify_one();
        self.committed = true;
        Ok(json!({"remoteName":NAME,"mode":mode,"status":"bound"}))
    }
}

#[tauri::command]
pub async fn rdp_mapping_bind(webview: Webview, request: Request<'_>) -> Result<Value> {
    let Bind {
        mapping_id,
        sid,
        control_token,
    } = args(request)?;
    let window = main_window(&webview)?;
    let control = authorized(&sid, &control_token).map_err(|_| DENIED)?;
    let (pending, target, root, until) = Reservation::begin(control, mapping_id, &window)?;
    tokio::time::timeout(
        Duration::from_secs(6),
        pending.finish(&webview, &window, target, root, until),
    )
    .await
    .map_err(|_| DENIED)?
}
