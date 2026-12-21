//! A directory is granted once to a particular login, never to a renderer,
//! transfer, or public API. Only the worker below can see OS handles.
use super::{capabilities::Status, files, Session, State, TICKET_TTL};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io,
    sync::{
        mpsc::{sync_channel, SyncSender},
        Arc, Weak,
    },
    time::{Duration, Instant},
};
use tokio::sync::{watch, Notify, Semaphore};

pub mod desktop;
mod platform;
mod tree;

#[cfg(test)]
#[path = "tests/mapping.rs"]
mod tests;

const NAME: &str = "AShellDir";
const MODE: &str = "readOnly";
const WRITE_MODE: &str = "readWrite";
const SCOPE: &str = "createFiles";

fn can_create() -> bool {
    cfg!(any(windows, target_os = "linux", target_os = "macos"))
        && files::limits()["fileBytes"].as_u64().is_some_and(|n| n > 0)
}

// Called only after the desktop runtime, helper and file gates.
pub(super) fn advertise_create(caps: &mut Value) {
    if can_create()
        && caps["directoryMappingVersion"] == 1
        && caps["directoryMappingReadOnly"] == true
        && caps["fileTransfer"] == true
        && caps["handover"] == true
    {
        caps["directoryMappingWrite"] = true.into();
        caps["directoryMappingWriteScope"] = SCOPE.into();
    }
}
const MAX_REQUEST: u32 = 131072;
const BASE: u32 = 0x40000000;
const BUDGET: Duration = Duration::from_secs(8);
static WORKERS: Semaphore = Semaphore::const_new(super::SESSION_LIMIT);

pub(super) fn check_parent(dir: &std::fs::File, path: &std::path::Path) -> bool {
    path.to_str()
        .is_some_and(|p| platform::check(dir, p).is_ok())
        && dir.metadata().is_ok_and(|m| m.is_dir())
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

pub(super) fn available(desktop: bool) -> bool {
    desktop && files::enabled() && desktop::installed() && platform::supported()
}

// Re-read the raw object because serde_json::Value alone would discard
// duplicated keys inside the nested grant. The outer object and the payload
// are already checked by the strict IPC and clipboard envelope parsers.
pub(super) fn check_echo(bytes: &[u8]) -> io::Result<()> {
    #[derive(Deserialize)]
    struct Ready {
        #[serde(rename = "payload")]
        _payload: Echo,
    }
    #[derive(Deserialize)]
    struct Echo {
        #[serde(rename = "directoryMapping")]
        _grant: Grant,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Grant {
        #[serde(rename = "epoch")]
        _epoch: u32,
        #[serde(rename = "version")]
        _version: u32,
        #[serde(rename = "remoteName")]
        _name: String,
        #[serde(rename = "mode")]
        _mode: String,
        #[serde(default, rename = "writeScope")]
        _scope: Option<String>,
    }
    serde_json::from_slice::<Ready>(bytes)
        .map(|_| ())
        .map_err(|_| invalid())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    epoch: u32,
    state: Status,
    retired: bool,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Open {
        components: Vec<String>,
        kind: String,
        readable: bool,
    },
    Create {
        components: Vec<String>,
        allocation: u64,
    },
    Write {
        offset: u64,
        data: String,
    },
    Allocate {
        size: u64,
    },
    Expect {
        size: u64,
    },
    Finish {
        size: u64,
    },
    Abort {},
    Stat {},
    Read {
        offset: u64,
        length: u32,
    },
    List {
        restart: bool,
        pattern: String,
    },
    Close {},
}
impl Action {
    fn name(&self) -> &'static str {
        match self {
            Self::Open { .. } => "open",
            Self::Create { .. } => "create",
            Self::Write { .. } => "write",
            Self::Allocate { .. } => "allocate",
            Self::Expect { .. } => "expect",
            Self::Finish { .. } => "finish",
            Self::Abort {} => "abort",
            Self::Read { .. } => "read",
            Self::List { .. } => "list",
            Self::Stat {} => "stat",
            Self::Close {} => "close",
        }
    }
}

struct Request {
    epoch: u32,
    id: u32,
    handle: u32,
    action: Action,
}
impl Request {
    #[cfg(test)]
    fn parse(p: Value) -> io::Result<Self> {
        Self::parse_for(p, false)
    }
    fn parse_for(mut p: Value, creates: bool) -> io::Result<Self> {
        let fields = p.as_object_mut().ok_or_else(invalid)?;
        let mut number = |key: &str| {
            fields
                .remove(key)
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n != 0)
                .ok_or_else(invalid)
        };
        let epoch = number("epoch")?;
        let id = number("requestId")?;
        let handle = number("handle")?;
        if id > MAX_REQUEST || !(BASE + 1..=BASE + id).contains(&handle) || !p["op"].is_string() {
            return Err(invalid());
        }
        let action: Action = serde_json::from_value(p).map_err(|_| invalid())?;
        if (!creates
            && matches!(
                action,
                Action::Create { .. }
                    | Action::Write { .. }
                    | Action::Allocate { .. }
                    | Action::Expect { .. }
                    | Action::Finish { .. }
                    | Action::Abort {}
            ))
            || matches!(action, Action::Open { .. } | Action::Create { .. })
                != (handle == BASE + id)
        {
            return Err(invalid());
        }
        Ok(Self {
            epoch,
            id,
            handle,
            action,
        })
    }
}

enum Job {
    Execute(Request),
    Verify(u32, Value),
}
struct Lease {
    epoch: u32,
    creates: bool,
    connecting: bool,
    ready: bool,
    state: Status,
    retired: watch::Sender<bool>,
    released: watch::Receiver<bool>,
    input: Option<SyncSender<Job>>,
    wake: Arc<Notify>,
    deadline: Option<Instant>,
    last: u32,
    busy: bool,
    output: Option<(Option<Instant>, Value)>,
    rate: (Instant, u32),
}
impl Lease {
    fn mode(&self) -> &'static str {
        if self.creates {
            WRITE_MODE
        } else {
            MODE
        }
    }
    fn grant(&self) -> Value {
        if self.creates {
            return json!({"epoch":self.epoch,"version":2,"remoteName":NAME,"mode":WRITE_MODE,"writeScope":SCOPE});
        }
        json!({"epoch":self.epoch,"version":1,"remoteName":NAME,"mode":MODE})
    }
    fn scoped(&self, mut p: Value) -> Value {
        if self.creates {
            p["writeScope"] = SCOPE.into();
        }
        p
    }

    // Version 1 has neither field. Version 2 scopes even the read requests
    // and preserves the original IRP deadline across both IPC queues.
    fn unpack(&self, p: &mut Value, request: bool) -> io::Result<Duration> {
        let map = p.as_object_mut().ok_or_else(invalid)?;
        let scope = map.remove("writeScope");
        if self.creates {
            if scope.as_ref().and_then(Value::as_str) != Some(SCOPE) {
                return Err(invalid());
            }
            if request {
                let end = map
                    .remove("expiresMs")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(invalid)?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| invalid())?
                    .as_millis() as u64;
                let ms = end.saturating_sub(now);
                if ms <= 1000 {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                if ms > 10001 {
                    return Err(invalid());
                }
                return Ok(BUDGET.min(Duration::from_millis(ms - 1000)));
            }
        } else if scope.is_some() {
            return Err(invalid());
        }
        Ok(BUDGET)
    }
    fn permitted(&self) -> bool {
        self.ready && self.state == Status::Allowed && self.input.is_some() && files::enabled()
    }
    fn retire(&mut self, state: Status) {
        self.retired.send_replace(true);
        self.input = None;
        self.output = None;
        self.busy = false;
        self.state = state;
        self.deadline = None;
    }
    fn update(&mut self, e: Evidence) -> io::Result<bool> {
        if e.epoch == 0 {
            return Err(invalid());
        }
        if self.epoch != e.epoch || self.input.is_none() {
            return Ok(false);
        }
        if !self.ready {
            return Err(invalid());
        }
        if e.retired {
            if !matches!(e.state, Status::Denied | Status::Unknown) {
                return Err(invalid());
            }
            self.retire(e.state);
        } else {
            if self.deadline.is_some_and(|t| Instant::now() >= t)
                || e.state == Status::Denied
                || (self.state == Status::Allowed && e.state != Status::Allowed)
                || (self.state == Status::Negotiating && e.state == Status::Unknown)
            {
                return Err(invalid());
            }
            if self.state == e.state {
                return Ok(false);
            }
            self.state = e.state;
            if self.state == Status::Allowed {
                self.deadline = None;
            }
        }
        Ok(true)
    }
    #[cfg(test)]
    fn submit(&mut self, q: Request) -> io::Result<()> {
        self.submit_before(q, BUDGET)
    }
    fn submit_before(&mut self, q: Request, budget: Duration) -> io::Result<()> {
        if q.epoch != self.epoch || q.id <= self.last || self.input.is_none() {
            return Ok(());
        }
        if !self.permitted() || self.busy {
            return Err(invalid());
        }
        let now = Instant::now();
        if self.rate.0.elapsed() >= Duration::from_secs(1) {
            self.rate = (now, 0);
        }
        self.rate.1 += 1;
        if self.rate.1 > 2048 {
            return Err(invalid());
        }
        self.last = q.id;
        self.busy = true;
        self.deadline = Some(now + budget);
        self.input
            .as_ref()
            .ok_or_else(invalid)?
            .try_send(Job::Execute(q))
            .map_err(|_| invalid())
    }
    fn current(&self, id: u32) -> bool {
        self.permitted()
            && self.busy
            && self.last == id
            && self.deadline.is_some_and(|end| Instant::now() < end)
    }
    fn answer(&mut self, id: u32, result: Value, checked: bool) {
        if self.current(id) && self.output.is_none() {
            let mut result = result;
            if self.creates {
                result["payload"]["writeScope"] = SCOPE.into();
            }
            self.output = Some((checked.then(Instant::now), result));
            self.wake.notify_one();
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.retire(Status::Unknown);
    }
}

#[derive(Default)]
pub(super) struct Link {
    target: Option<desktop::Target>,
    created: Option<Instant>,
    lease: Option<Lease>,
    abandoned: Option<Instant>,
    timer: Arc<Notify>,
    binding: bool,
    #[cfg(target_os = "macos")]
    registry: Option<std::path::PathBuf>,
}
impl Link {
    #[cfg(target_os = "macos")]
    pub(super) fn with_registry(mut self, path: &std::path::Path) -> Self {
        if self.target.is_some() {
            self.registry = Some(path.to_owned())
        }
        self
    }
    pub(super) fn new(
        desktop: bool,
        created: Instant,
        id: i64,
        addr: &str,
        port: u16,
        username: &str,
        domain: &str,
    ) -> Self {
        Self {
            target: desktop.then(|| desktop::Target::new(id, addr, port, username, domain)),
            created: desktop.then_some(created),
            ..Default::default()
        }
    }
    pub(super) fn blocks_attach(&self) -> bool {
        self.binding
    }
    pub(super) fn bound(&self) -> bool {
        self.lease.is_some()
    }
    pub(super) fn ownership(&self, p: &mut Value) {
        if self.target.is_some() {
            p["directoryMappingMode"] = json!(self.lease.as_ref().map(Lease::mode));
        }
    }
    pub(super) fn project(&self, p: &mut Value) {
        if let Some(lease) = &self.lease {
            p["directoryMapping"] = json!(lease.state);
        }
    }
    pub(super) fn connect(&mut self, mut packet: Value) -> io::Result<Value> {
        if let Some(lease) = &mut self.lease {
            if lease.input.is_none()
                || lease.ready
                || lease.connecting
                || !files::enabled()
                || lease.deadline.is_none_or(|t| Instant::now() >= t)
            {
                return Err(invalid());
            }
            packet["payload"]["directoryMapping"] = lease.grant();
            // Give the native certificate prompt its own bounded window.
            lease.connecting = true;
            lease.deadline = Some(Instant::now() + Duration::from_secs(180));
            self.timer.notify_one();
        }
        Ok(packet)
    }
    pub(super) fn ready(&mut self, p: &Value) -> io::Result<()> {
        match (&mut self.lease, p.get("directoryMapping")) {
            (None, None) => Ok(()),
            (Some(l), Some(v))
                if l.input.is_some()
                    && !l.ready
                    && l.connecting
                    && l.deadline.is_some_and(|t| Instant::now() < t)
                    && *v == l.grant() =>
            {
                l.ready = true;
                l.connecting = false;
                l.deadline = Some(Instant::now() + Duration::from_secs(30));
                self.timer.notify_one();
                Ok(())
            }
            _ => Err(invalid()),
        }
    }
    pub(super) fn close(&mut self) {
        if let Some(l) = &mut self.lease {
            l.retire(Status::Unknown);
        }
        self.timer.notify_one();
    }
    pub(super) fn released(&self) -> Option<watch::Receiver<bool>> {
        self.lease.as_ref().map(|l| l.released.clone())
    }
    pub(super) fn revoke(&self) -> Option<Value> {
        self.lease
            .as_ref()
            .filter(|l| l.ready)
            .map(|l| json!({"type":"directoryMappingRevoke","payload":l.scoped(json!({"epoch":l.epoch}))}))
    }
    pub(super) fn wake(&self) -> Option<Arc<Notify>> {
        self.lease.as_ref().map(|l| l.wake.clone())
    }
    pub(super) fn take(&mut self) -> Option<Value> {
        let l = self.lease.as_mut()?;
        let (checked, v) = l.output.take()?;
        // Never keep a successful check alive behind a slow control queue.
        if !l.current(l.last) {
            return None;
        }
        if v["payload"]["status"] == "ok"
            && !matches!(
                v["payload"]["op"].as_str(),
                Some("close" | "abort" | "finish")
            )
            && checked.is_none_or(|t| t.elapsed() > Duration::from_millis(100))
        {
            let _ = l.input.as_ref()?.try_send(Job::Verify(l.last, v));
            return None;
        }
        Some(v)
    }
}

fn worker(session: Weak<Session>, root: Arc<tree::Root>, until: Instant) -> io::Result<Lease> {
    let creates = root.creates;
    let slot = WORKERS.try_acquire().map_err(|_| invalid())?;
    #[cfg(target_os = "macos")]
    let scratch = if creates {
        let db = session
            .upgrade()
            .ok_or_else(invalid)?
            .lock()
            .mapping
            .registry
            .clone()
            .ok_or_else(invalid)?;
        Some(tree::Scratch::new(&db, &root)?)
    } else {
        None
    };
    let (tx, rx) = sync_channel::<Job>(1);
    let (retired, cancel) = watch::channel(false);
    let (done, released) = watch::channel(false);
    let epoch = u32::from_be_bytes(uuid::Uuid::new_v4().as_bytes()[..4].try_into().unwrap()).max(1);
    std::thread::Builder::new()
        .name("rdp-directory".into())
        .spawn(move || {
            let _slot = slot;
            let mut tree = tree::Tree::new(root);
            #[cfg(target_os = "macos")]
            {
                tree.scratch = scratch;
            }
            loop {
                let job = if let Some(wait) = tree.writer_wait() {
                    match rx.recv_timeout(wait) {
                        Ok(job) => job,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            tree.expire();
                            continue;
                        }
                        Err(_) => break,
                    }
                } else {
                    let Ok(job) = rx.recv() else { break };
                    job
                };
                let id = match &job {
                    Job::Execute(q) => q.id,
                    Job::Verify(id, _) => *id,
                };
                if *cancel.borrow() {
                    break;
                }
                let Some(s) = session.upgrade() else { break };
                let deadline = {
                    let state = s.lock();
                    let Some(l) = state
                        .mapping
                        .lease
                        .as_ref()
                        .filter(|l| l.epoch == epoch && l.current(id))
                    else {
                        break;
                    };
                    l.deadline.unwrap()
                };
                drop(s);
                let (answer, checked) =
                    match job {
                        Job::Execute(q) => (
                            tree.answer(&q, || {
                                if *cancel.borrow() || Instant::now() >= deadline {
                                    return false;
                                }
                                if !creates
                                    || matches!(
                                        q.action,
                                        Action::Open { .. }
                                            | Action::Read { .. }
                                            | Action::List { .. }
                                            | Action::Close {}
                                    )
                                {
                                    return true;
                                }
                                let Some(s) = session.upgrade() else {
                                    return false;
                                };
                                let state = s.lock();
                                state.started
                                    && !state.closed
                                    && !state.revoked
                                    && !*s.stop.borrow()
                                    && state.mapping.lease.as_ref().is_some_and(|l| {
                                        l.creates && l.epoch == epoch && l.current(id)
                                    })
                            }),
                            false,
                        ),
                        Job::Verify(_, v) => (tree.recheck(v), true),
                    };
                if *cancel.borrow() {
                    break;
                }
                let Some(s) = session.upgrade() else { break };
                let mut state = s.lock();
                if state.closed || state.revoked || *s.stop.borrow() {
                    break;
                }
                let Some(l) = state.mapping.lease.as_mut().filter(|l| l.epoch == epoch) else {
                    break;
                };
                l.answer(id, answer, checked);
            }
            drop(tree);
            done.send_replace(true);
        })?;
    Ok(Lease {
        epoch,
        creates,
        connecting: false,
        ready: false,
        state: Status::Unknown,
        retired,
        released,
        input: Some(tx),
        wake: Arc::default(),
        deadline: Some(until),
        last: 0,
        busy: false,
        output: None,
        rate: (Instant::now(), 0),
    })
}

impl Session {
    pub(super) fn replay_mapping(&self, state: &State) {
        if !state.closed && !state.revoked && !state.moving() && state.mapping.bound() {
            self.emit(state, "capabilities", self.owner_caps(state));
        }
    }
    pub(super) fn receive_mapping(&self, kind: &str, mut p: Value) -> io::Result<()> {
        let mut state = self.lock();
        if state.closed || state.revoked || !state.started || *self.stop.borrow() {
            return Err(invalid());
        }
        let l = state.mapping.lease.as_mut().ok_or_else(invalid)?;
        let budget = match l.unpack(&mut p, kind == "directoryMappingRequest") {
            Ok(budget) => budget,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                // A late IRP has no time left to publish safely. Keep the
                // desktop and the independent exchange device connected.
                if p["epoch"] == l.epoch && l.input.is_some() && l.ready {
                    l.retire(Status::Unknown);
                    state.mapping.timer.notify_one();
                    self.emit(&state, "capabilities", self.owner_caps(&state));
                }
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        match kind {
            "directoryMappingState" => {
                if !p["state"].is_string() {
                    return Err(invalid());
                }
                let evidence: Evidence = serde_json::from_value(p).map_err(|_| invalid())?;
                if l.update(evidence)? {
                    self.emit(&state, "capabilities", self.owner_caps(&state));
                }
            }
            "directoryMappingRequest" => {
                l.submit_before(Request::parse_for(p, l.creates)?, budget)?
            }
            _ => return Err(invalid()),
        }
        state.mapping.timer.notify_one();
        Ok(())
    }

    pub(super) async fn mapping_expiry(&self) {
        let timer = self.lock().mapping.timer.clone();
        loop {
            let until = {
                let state = self.lock();
                state
                    .mapping
                    .abandoned
                    .or_else(|| state.mapping.lease.as_ref().and_then(|l| l.deadline))
            };
            match until {
                None => timer.notified().await,
                Some(t) => tokio::select! {
                    _=timer.notified()=>{},
                    _=tokio::time::sleep_until(t.into())=>{
                        let mut state=self.lock();
                        if state.mapping.abandoned==Some(t) { return }
                        if state.mapping.lease.as_ref().is_some_and(|l|l.deadline==Some(t)){
                            let ready=state.mapping.lease.as_ref().is_some_and(|l|l.ready);
                            state.mapping.close();
                            if !ready {return}
                            self.emit(&state,"capabilities",self.owner_caps(&state));
                        }
                    }
                },
            }
        }
    }

    pub(super) async fn write_mapping(
        &self,
        out: &mut (impl tokio::io::AsyncWrite + Unpin),
        value: Value,
    ) -> io::Result<()> {
        use tokio::io::AsyncWriteExt;
        // Encode outside the lock, then admit exactly one bounded packet.
        // A canceled partial record can only be followed by pipe closure.
        let mut wire = vec![0u8; 5];
        serde_json::to_writer(&mut wire, &value).map_err(|_| invalid())?;
        if wire.len() > 96 * 1024 + 5 {
            return Err(invalid());
        }
        let length = (wire.len() - 4) as u32;
        wire[..4].copy_from_slice(&length.to_le_bytes());
        wire[4] = 1;
        let (mut canceled, until) = {
            let mut state = self.lock();
            if state.revoked || state.closed || *self.stop.borrow() {
                return Err(invalid());
            }
            let l = state.mapping.lease.as_mut().ok_or_else(invalid)?;
            if value["payload"].get("writeScope").map(Value::as_str)
                != l.creates.then_some(Some(SCOPE))
                || value["payload"]["epoch"] != l.epoch
                || value["payload"]["requestId"] != l.last
                || !l.current(l.last)
            {
                return Err(invalid());
            }
            let until = l.deadline.ok_or_else(invalid)?;
            (l.retired.subscribe(), until)
        };
        let mut remaining = wire.as_slice();
        while !remaining.is_empty() {
            let written = tokio::select! {
                biased;
                _=canceled.changed()=>return Err(invalid()),
                _=tokio::time::sleep_until(until.into())=>return Err(invalid()),
                result=out.write(remaining)=>result?,
            };
            if written == 0 || Instant::now() >= until || *canceled.borrow() {
                return Err(invalid());
            }
            remaining = &remaining[written..];
        }
        // Windows ChildStdin delegates writes to a blocking worker. The peer
        // can read the entire record and reply before poll_flush wakes us.
        // Admit the next request only once the final byte has been handed
        // to the pipe. This single writer still serializes all flushes.
        {
            let mut state = self.lock();
            let l = state.mapping.lease.as_mut().ok_or_else(invalid)?;
            if !l.current(l.last) || l.deadline != Some(until) {
                return Err(invalid());
            }
            l.busy = false;
            l.deadline = None;
            state.mapping.timer.notify_one();
        }
        tokio::select! {
            biased;
            _=canceled.changed()=>Err(invalid()),
            _=tokio::time::sleep_until(until.into())=>Err(invalid()),
            result=out.flush()=>result,
        }
    }
}
