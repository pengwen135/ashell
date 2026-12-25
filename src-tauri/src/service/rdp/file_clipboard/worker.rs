//! One bounded blocking worker owns all native handles for a single offer.
//! No file/clipboard I/O under the session lock, no I/O on the IPC reader.
use super::super::{save::Window, storage};
use super::{desktop::Phase, Direction, Session};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{
        mpsc::{Receiver, RecvTimeoutError},
        Weak,
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

pub(super) type Reply = oneshot::Sender<Value>;
pub(super) type Result<T> = std::result::Result<T, &'static str>;
pub(super) const FAILED: &str = "failed";
pub(super) const CHANGED: &str = "changed";
const EXPIRED: &str = "expired";
pub(super) const CHUNK: u32 = 64 * 1024;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) const FRESH: Duration = Duration::from_millis(12);
#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Clone, Copy, Default)]
pub(super) enum Dispatch {
    #[default]
    Direct,
    Queued(Instant),
    Checked(Instant),
    Checking,
}
#[cfg(test)]
#[path = "../tests/file_clipboard/worker.rs"]
mod tests;
const TOTAL: u64 = 1 << 30;
const TIMEOUT: Duration = Duration::from_secs(10);
pub(super) enum Message {
    #[cfg(any(target_os = "macos", target_os = "linux", test))]
    Recheck {
        sources: bool,
    },
    Prepared(Value),
    Confirm(Reply, Instant),
    Accepted,
    Read(Value),
    Data(Value),
}

#[derive(Clone, PartialEq, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
pub(super) enum ItemKind {
    File,
    Directory,
    ImageDib,
}

impl Default for ItemKind {
    fn default() -> Self {
        Self::File
    }
}

#[derive(Clone, PartialEq, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Item {
    pub(super) name: String,
    pub(super) size: u64,
    #[serde(default, skip_serializing_if = "is_file")]
    pub(super) kind: ItemKind,
}

fn is_file(kind: &ItemKind) -> bool {
    *kind == ItemKind::File
}

fn safe(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let shortcuts = [
        ".lnk",
        ".url",
        ".webloc",
        ".scf",
        ".website",
        ".library-ms",
        ".search-ms",
        ".appref-ms",
    ];
    // Match the helper's Unicode format/line separator exclusions. Never
    // normalize or silently rewrite a name that was presented for review.
    let invisible = |c: char| {
        matches!(c as u32,
        0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 |
        0x8e2 | 0x180e | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f |
        0xfeff | 0xfff9..=0xfffb | 0x110bd | 0x110cd | 0x13430..=0x1343f |
        0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a | 0xe0001 | 0xe0020..=0xe007f)
    };
    storage::component(name)
        && name.trim() == name
        && !shortcuts.iter().any(|tail| lower.ends_with(tail))
        && !name.chars().any(invisible)
}
pub(super) fn validate(items: &[Item]) -> Result<u64> {
    if !(1..=64).contains(&items.len()) {
        return Err(FAILED);
    }
    let mut seen = HashSet::new();
    let mut sum = 0;
    let dib = items.iter().any(|i| i.kind == ItemKind::ImageDib);
    if dib
        && (items.len() != 1
            || items[0].name != "clipboard.dib"
            || !(40..=16 << 20).contains(&items[0].size))
    {
        return Err(FAILED);
    }
    for item in items {
        let path = item.kind == ItemKind::Directory || item.name.contains('\\');
        let safe_path = if path {
            let parts: Vec<_> = item.name.split('\\').collect();
            !parts.is_empty()
                && parts.len() <= 16
                && parts.iter().all(|part| safe(part))
                && item.name.encode_utf16().count() <= 259
        } else {
            safe(&item.name)
        };
        if !safe_path
            || (item.kind == ItemKind::Directory && item.size != 0)
            || (item.kind != ItemKind::ImageDib && item.size > 256 << 20)
            || !seen.insert(item.name.to_uppercase().to_lowercase())
        {
            return Err(FAILED);
        }
        let parts: Vec<_> = item.name.split('\\').collect();
        for depth in 1..parts.len() {
            let parent = parts[..depth].join("\\");
            if item.kind != ItemKind::Directory
                && !items.iter().any(|other| {
                    other.kind == ItemKind::Directory && other.name.eq_ignore_ascii_case(&parent)
                })
            {
                return Err(FAILED);
            }
        }
        if item.kind != ItemKind::ImageDib {
            sum += item.size;
        }
        if sum > TOTAL {
            return Err(FAILED);
        }
    }
    Ok(sum)
}

#[derive(Default)]
struct Budget {
    last: u32,
    calls: u32,
    bytes: u64,
}
fn number(p: &Value, k: &str) -> Result<u32> {
    p[k].as_u64().and_then(|n| n.try_into().ok()).ok_or(FAILED)
}
impl Budget {
    fn charge(&mut self, id: u32, len: u32) -> Result<()> {
        if id <= self.last
            || self.calls >= 65536
            || len > CHUNK
            || self.bytes + u64::from(len) > 2 * TOTAL
        {
            return Err(FAILED);
        }
        self.calls += 1;
        self.last = id;
        self.bytes += u64::from(len);
        Ok(())
    }
    fn request(&mut self, p: &Value, items: &[Item]) -> Result<(usize, u64, usize)> {
        let index = number(p, "index")? as usize;
        let offset = u64::from(number(p, "offset")?);
        let len = number(p, "length")?;
        if len == 0 || offset + u64::from(len) > items.get(index).ok_or(FAILED)?.size {
            return Err(FAILED);
        }
        self.charge(number(p, "requestId")?, len)?;
        Ok((index, offset, len as usize))
    }
}

fn decode(mut p: Value, q: &Value) -> Result<Vec<u8>> {
    let encoded = p.get_mut("data").ok_or(FAILED)?.take();
    let raw = encoded.as_str().ok_or(FAILED)?;
    if p.as_object_mut().ok_or(FAILED)?.remove("data").is_none() || p != *q || raw.len() > 87384 {
        return Err(FAILED);
    }
    let bytes = STANDARD.decode(raw).map_err(|_| FAILED)?;
    if bytes.len() != number(q, "length")? as usize || STANDARD.encode(&bytes) != raw {
        return Err(FAILED);
    }
    Ok(bytes)
}

// Unix hosts can supply the same version-pinned selection, chunk sink and
// ownership-checked publication. Drop must revoke only this publication.
pub(super) trait Platform {
    #[cfg(any(target_os = "macos", target_os = "linux", test))]
    fn deferred_version(&self) -> bool {
        false
    }
    fn verify_sources(&self) -> Result<()> {
        self.check()
    }
    fn version(&self) -> Option<u32> {
        None
    }
    fn check(&self) -> Result<()>;
    fn initiating(&self) -> Result<()> {
        self.check()
    }
    fn select(&mut self, guard: &dyn Fn() -> Result<()>) -> Result<Option<Vec<Item>>>;
    fn verify(&self) -> Result<()>;
    fn read(&self, index: usize, offset: u64, len: usize) -> Result<Vec<u8>>;
    fn stage(&mut self, items: &[Item]) -> Result<()>;
    fn write(&mut self, index: usize, offset: u64, bytes: &[u8]) -> Result<()>;
    fn publish(&mut self, guard: &dyn Fn() -> Result<()>) -> Result<()>;
    fn advertise(&mut self, _guard: &dyn Fn() -> Result<()>) -> Result<bool> {
        Ok(false)
    }
    fn render(
        &mut self,
        _guard: &dyn Fn() -> Result<()>,
        _fetch: &mut dyn FnMut(&mut dyn Platform) -> Result<()>,
    ) -> Result<()> {
        Err(FAILED)
    }
    fn delayed_owner(&self) -> bool {
        false
    }
    fn rendering(&self) -> bool {
        false
    }
}

pub(super) struct Job {
    pub(super) session: Weak<Session>,
    pub(super) id: String,
    pub(super) epoch: u32,
    pub(super) revision: u32,
    pub(super) direction: Direction,
    pub(super) media_version: u32,
    pub(super) rx: Receiver<Message>,
    pub(super) window: Window,
}

pub(super) fn end(session: &Session, id: &str, reason: &str) {
    let mut state = session.lock();
    if state.clips.active.as_ref().is_some_and(|a| a.id == id) {
        state.clips.invalidate(reason, true);
    }
}

impl Job {
    pub(super) fn start(self, reply: Reply, version: u32) {
        #[cfg(windows)]
        let result = self
            .trusted()
            .and_then(|_| super::windows::Clipboard::new(&self.window, version))
            .and_then(|mut platform| self.run(&mut platform, reply));
        #[cfg(target_os = "macos")]
        let result = {
            let _ = version;
            self.trusted()
                .and_then(|_| super::macos::open(&self))
                .and_then(|mut platform| self.run(&mut platform, reply))
        };
        #[cfg(target_os = "linux")]
        let result = {
            let _ = version;
            self.trusted()
                .and_then(|_| super::linux::open(&self))
                .and_then(|mut platform| self.run(&mut platform, reply))
        };
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        let result: Result<()> = {
            let _ = version;
            drop(reply);
            Err(FAILED)
        };
        if let Some(session) = self.session.upgrade() {
            end(&session, &self.id, result.err().unwrap_or(CHANGED));
        }
    }

    fn live(&self, s: &Session, state: &super::State) -> Result<()> {
        let link = &state.clips;
        if !s.files_current(state)
            || link.epoch != self.epoch
            || link.evidence.revision != self.revision
            || !link.owner.as_ref().is_some_and(|w| w.same(&self.window))
        {
            return Err(CHANGED);
        }
        let a = link.active.as_ref().ok_or(CHANGED)?;
        if a.deadline() <= Instant::now() {
            return Err(EXPIRED);
        }
        if !a.current(state, &self.id) {
            return Err(CHANGED);
        }
        Ok(())
    }

    fn check(&self) -> Result<()> {
        let session = self.session.upgrade().ok_or(CHANGED)?;
        let state = session.lock();
        self.live(&session, &state)
    }

    fn trusted(&self) -> Result<()> {
        if let Some(pin) = &self.window.pin {
            if !self
                .window
                .same(&Window::capture(pin.as_ref()).map_err(|_| CHANGED)?)
            {
                return Err(CHANGED);
            }
        } else if !cfg!(test) {
            return Err(CHANGED);
        }
        self.check()
    }

    fn check_names(&self, items: &[Item]) -> Result<u64> {
        let total = validate(items)?;
        let session = self.session.upgrade().ok_or(CHANGED)?;
        let state = session.lock();
        self.live(&session, &state)?;
        if items
            .iter()
            .any(|item| item.name == self.id || item.name == state.authority.token)
        {
            return Err(FAILED);
        }
        Ok(total)
    }

    fn send(&self, platform: &dyn Platform, kind: &str, p: Value) -> Result<()> {
        if serde_json::to_vec(&p).map_err(|_| FAILED)?.len() > 96 * 1024 {
            return Err(FAILED);
        }
        platform.check()?;
        #[cfg(any(target_os = "macos", target_os = "linux", test))]
        let checked = platform.deferred_version().then(Instant::now);
        let version = platform.version();
        let packet = json!({"type":kind,"payload":p});
        let session = self.session.upgrade().ok_or(CHANGED)?;
        let mut state = session.lock();
        self.live(&session, &state)?;
        let link = &mut state.clips;
        if link.outgoing.is_some() {
            return Err(FAILED);
        }
        #[cfg(windows)]
        {
            link.sequence = version;
        }
        #[cfg(not(windows))]
        let _ = version;
        #[cfg(any(target_os = "macos", target_os = "linux", test))]
        if let Some(t) = checked {
            link.dispatch = Dispatch::Queued(t);
        }
        link.outgoing = Some(packet);
        link.wake.notify_one();
        Ok(())
    }

    fn wait(&self, platform: &dyn Platform, until: Instant) -> Result<Message> {
        let mut next_check = Instant::now() + Duration::from_secs(1);
        loop {
            self.check()?;
            platform.check()?;
            if Instant::now() >= next_check {
                // The requesting UI may be blocked in GetClipboardData.
                // Keep checking the pinned socket/epoch without a UI round trip.
                if !platform.rendering() {
                    self.trusted()?;
                }
                platform.verify_sources()?;
                next_check = Instant::now() + Duration::from_secs(1);
            }
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(EXPIRED);
            }
            match self
                .rx
                .recv_timeout(remaining.min(Duration::from_millis(120)))
            {
                Ok(msg) => {
                    self.check()?;
                    #[cfg(any(target_os = "macos", target_os = "linux", test))]
                    if let Message::Recheck { sources } = msg {
                        if sources {
                            platform.verify_sources()?;
                        }
                        platform.check()?;
                        let at = Instant::now();
                        if at >= until {
                            return Err(EXPIRED);
                        }
                        let session = self.session.upgrade().ok_or(CHANGED)?;
                        let mut state = session.lock();
                        self.live(&session, &state)?;
                        if !matches!(state.clips.dispatch, Dispatch::Checking)
                            || state.clips.outgoing.is_none()
                        {
                            return Err(CHANGED);
                        }
                        state.clips.dispatch = Dispatch::Checked(at);
                        state.clips.wake.notify_one();
                        continue;
                    }
                    platform.check()?;
                    if Instant::now() >= until {
                        return Err(EXPIRED);
                    }
                    return Ok(msg);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(CHANGED),
            }
        }
    }

    fn receipt(
        &self,
        _platform: &dyn Platform,
        reply: Reply,
        value: Value,
        phase: Phase,
        until: Instant,
    ) -> Result<()> {
        // A delayed owner has already validated the window before publishing.
        // Do not wait on a UI that might now be requesting the delayed data.
        if _platform.delayed_owner() {
            self.check()?;
        } else {
            self.trusted()?;
        }
        // Window validation can cross the UI thread. Drain XFixes and
        // confirm the owner again after that wait, before locking state.
        #[cfg(target_os = "linux")]
        _platform.check()?;
        #[cfg(target_os = "macos")]
        if self.direction == Direction::FromRemote {
            _platform.check()?;
        }
        let session = self.session.upgrade().ok_or(CHANGED)?;
        let mut state = session.lock();
        self.live(&session, &state)?;
        let a = state.clips.active.as_mut().ok_or(CHANGED)?;
        a.until = until;
        a.phase = phase;
        state.clips.notices.notify_one();
        reply.send(value).map_err(|_| FAILED)
    }

    pub(super) fn run(&self, platform: &mut dyn Platform, reply: Reply) -> Result<()> {
        self.trusted()?;
        let outbound = self.direction == Direction::ToRemote;
        let payload = json!({"epoch":self.epoch,"offerId":self.id,"direction":self.direction,"revision":self.revision});
        let mut prepare = payload.clone();
        if self.media_version == 2 {
            prepare["mediaVersion"] = json!(2);
        }
        let mut local = None;
        if outbound {
            let Some(items) = platform.select(&|| self.check())? else {
                self.check()?;
                reply.send(Value::Null).map_err(|_| FAILED)?;
                return Ok(());
            };
            self.check_names(&items)?;
            prepare["items"] = json!(items);
            local = Some(items);
        }
        platform.initiating()?;
        self.send(platform, "fileClipboardPrepare", prepare)?;
        let Message::Prepared(mut p) = self.wait(platform, Instant::now() + TIMEOUT)? else {
            return Err(FAILED);
        };
        let until = Instant::now() + Duration::from_secs(60);
        if !p["items"]
            .as_array()
            .is_some_and(|v| v.len() <= 64 && v.iter().all(Value::is_object))
        {
            return Err(FAILED);
        }
        let items: Vec<Item> = serde_json::from_value(p["items"].take()).map_err(|_| FAILED)?;
        let total = self.check_names(&items)?;
        if local.as_ref().is_some_and(|v| *v != items) {
            return Err(FAILED);
        }
        platform.verify()?;
        platform.check()?;
        self.receipt(
            platform,
            reply,
            json!({"offerId":self.id,"count":items.len(),"bytesTotal":total,
            "names":items.iter().map(|i|&i.name).collect::<Vec<_>>()}),
            Phase::Review,
            until,
        )?;
        let Message::Confirm(reply, deadline) = self.wait(platform, until)? else {
            return Err(FAILED);
        };
        let expires = Instant::now() + Duration::from_secs(300);
        platform.verify()?;
        self.trusted()?;
        platform.initiating()?;
        self.send(platform, "fileClipboardCommit", payload)?;
        if !matches!(
            self.wait(platform, deadline.min(Instant::now() + TIMEOUT))?,
            Message::Accepted
        ) {
            return Err(FAILED);
        }
        if !outbound {
            self.trusted()?;
        }
        let delayed = !outbound && platform.advertise(&|| self.check())?;
        if !outbound && !delayed {
            self.receive(platform, &items, deadline)?;
            self.trusted()?;
            platform.publish(&|| self.check())?;
        }
        platform.verify()?;
        platform.check()?;
        if Instant::now() >= deadline {
            return Err(EXPIRED);
        }
        self.receipt(
            platform,
            reply,
            json!({"offerId":self.id,"direction":self.direction,
            "status":if outbound {"offered"} else {"clipboardReady"}}),
            Phase::Live,
            expires,
        )?;
        if delayed {
            platform.render(&|| self.check(), &mut |target| {
                self.receive(
                    target,
                    &items,
                    expires.min(Instant::now() + Duration::from_secs(25)),
                )
            })?;
        }
        let mut budget = Budget::default();
        loop {
            let Message::Read(mut q) = self.wait(platform, expires)? else {
                return Err(FAILED);
            };
            let (index, offset, len) = budget.request(&q, &items)?;
            let until = Instant::now() + TIMEOUT;
            let mut bytes = platform.read(index, offset, len)?;
            if bytes.len() != len || Instant::now() >= until {
                return Err(FAILED);
            }
            q["data"] = STANDARD.encode(&bytes).into();
            bytes.fill(0);
            platform.check()?;
            self.send(platform, "fileClipboardData", q)?;
        }
    }

    fn receive(
        &self,
        platform: &mut dyn Platform,
        items: &[Item],
        deadline: Instant,
    ) -> Result<()> {
        self.check()?;
        platform.stage(items)?;
        let mut budget = Budget::default();
        for (index, item) in items.iter().enumerate() {
            if item.kind == ItemKind::Directory {
                continue;
            }
            let mut offset = 0;
            loop {
                let length = (item.size - offset).min(u64::from(CHUNK)) as u32;
                budget.charge(budget.last + 1, length)?;
                let q = json!({"epoch":self.epoch,"offerId":self.id,"requestId":budget.last,
                    "index":index,"offset":offset,"length":length});
                platform.check()?;
                self.send(platform, "fileClipboardRead", q.clone())?;
                let Message::Data(p) =
                    self.wait(platform, deadline.min(Instant::now() + TIMEOUT))?
                else {
                    return Err(FAILED);
                };
                let mut bytes = decode(p, &q)?;
                self.check()?;
                platform.check()?;
                let written = platform.write(index, offset, &bytes);
                bytes.fill(0);
                written?;
                self.check()?;
                platform.check()?;
                offset += u64::from(length);
                if offset == item.size {
                    break;
                }
            }
        }
        Ok(())
    }
}
