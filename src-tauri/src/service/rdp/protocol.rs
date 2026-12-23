use super::{denied, host, invalid, ipc::Packet, Frame, FrameConsumer, Session};
use crate::errors::AppResult;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;

fn malformed() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Envelope {
    #[serde(skip, default = "std::time::Instant::now")]
    received: std::time::Instant,
    version: u8,
    sid: String,
    view_id: String,
    generation: u64,
    request_id: Value,
    #[serde(rename = "type")]
    kind: String,
    #[serde(deserialize_with = "unique_payload")]
    payload: Value,
}

impl Envelope {
    pub(crate) fn paste_decision(&self) -> bool {
        matches!(self.kind.as_str(), "textPasteCancel" | "textPasteCommit")
    }
}

// Value normally keeps the last duplicate. A repeated id or confirm must
// never turn a malformed request into a valid grant.
fn unique_payload<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Value, D::Error> {
    struct Payload;
    impl<'de> serde::de::Visitor<'de> for Payload {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an input payload with unique fields")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
            let mut fields = serde_json::Map::new();
            while let Some((key, value)) = map.next_entry::<String, Value>()? {
                if fields.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate input field"));
                }
            }
            Ok(Value::Object(fields))
        }
    }
    d.deserialize_map(Payload)
}

fn number(payload: &Value, key: &str) -> Option<u32> {
    u32::try_from(payload.get(key)?.as_u64()?).ok()
}

fn size(payload: &Value) -> Option<(u32, u32)> {
    let width = number(payload, "width")?;
    let height = number(payload, "height")?;
    host::validate_size(width.into(), height.into()).ok()?;
    Some((width, height))
}

// Check the original tuple before normalizing the prompt. A missing or
// malformed negative flag must never become an affirmative IP exception.
fn ip_pin_eligible(cert: &Value) -> bool {
    cert["ipPinEligible"] == true
        && cert["pinEligible"] == false
        && cert["pinReason"] == "name"
        && cert["changed"].is_boolean()
        && cert["host"]
            .as_str()
            .is_some_and(|host| host.parse::<std::net::IpAddr>().is_ok())
        && invalid_pin_fields(cert).is_none()
}

fn pin_eligible(cert: &Value) -> bool {
    pin_reason(cert).is_none() || ip_pin_eligible(cert)
}

fn invalid_pin_fields(cert: &Value) -> Option<&'static str> {
    let parse = |key: &str| {
        let value = cert[key].as_str()?;
        if value.len() != 20 || !value.ends_with('Z') {
            return None;
        }
        let date = chrono::DateTime::parse_from_rfc3339(value).ok()?;
        (date.to_rfc3339_opts(chrono::SecondsFormat::Secs, true) == value).then_some(date)
    };
    let (Some(start), Some(end)) = (parse("validFrom"), parse("validTo")) else {
        return Some("invalid");
    };
    let now = chrono::Utc::now();
    if now < start || now >= end {
        return Some("time");
    }
    if !["subject", "issuer"].iter().all(|key| {
        cert[*key]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
    }) {
        return Some("invalid");
    }
    None
}

fn pin_reason(cert: &Value) -> Option<&'static str> {
    if let Some(reason) = invalid_pin_fields(cert) {
        return Some(reason);
    }
    if cert["pinEligible"] != true || cert.get("pinReason").is_some() {
        return Some(match cert["pinReason"].as_str() {
            Some("name") => "name",
            Some("time") => "time",
            Some("issuer") => "issuer",
            _ => "invalid",
        });
    }
    None
}

fn pointer(flags: u32) -> bool {
    matches!(
        flags,
        0x800 | 0x1000 | 0x2000 | 0x4000 | 0x9000 | 0xa000 | 0xc000
    ) || (matches!(flags & !0x1ff, 0x200 | 0x400) && flags & 0x1ff != 0)
}

fn allowed(kind: &str, p: &Value, screen: (u32, u32), clipboard: bool) -> bool {
    let Some(fields) = p.as_object() else {
        return false;
    };
    match kind {
        "mouse" => {
            fields.len() == 3
                && number(p, "x").is_some_and(|x| x < screen.0)
                && number(p, "y").is_some_and(|y| y < screen.1)
                && number(p, "flags").is_some_and(pointer)
        }
        "key" => {
            fields.len() == 3
                && matches!(number(p, "scanCode"), Some(1..=255))
                && p["extended"].is_boolean()
                && p["down"].is_boolean()
        }
        "text" | "clipboard" => {
            fields.len() == 1
                && (kind != "clipboard" || clipboard)
                && p["text"].as_str().is_some_and(|s| {
                    !s.contains('\0') && s.len() <= if kind == "text" { 4096 } else { 128 * 1024 }
                })
        }
        "resize" => fields.len() == 2 && size(p).is_some(),
        _ => false,
    }
}

#[derive(Clone, Copy)]
struct RemoteText {
    offer: u64,
    sequence: u32,
    owner: u64,
    generation: u64,
    body: RemoteBody,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RemoteBody {
    Awaiting,
    Received(u64),
    SourceOnly,
}

struct TextFrameWait {
    lease: u64,
    generation: u64,
    socket: String,
    until: std::time::Instant,
    notice: Option<String>,
}

#[derive(Default)]
pub(super) struct Paste {
    frame_wait: Option<TextFrameWait>,
    supported: bool,
    pub(super) sync: bool,
    pub(super) latest_offer: u64,
    remote_socket: Option<String>,
    resume_lease: Option<u64>,
    replay: Option<(String, std::time::Instant, bool)>,
    remote: Option<RemoteText>,
    #[cfg(all(windows, feature = "desktop"))]
    pub(super) activity_order: u64,
    read: Option<((u64, u32), u64)>,
    published: Option<(u64, u32)>,
    notices: std::sync::Mutex<std::collections::VecDeque<(String, (u64, u32))>>,
    #[cfg(test)]
    pub(super) simulated_focus: Option<(u64, u32)>,
    reset: u64,
    resetting: bool,
    last: u32,
    pending: Option<Pending>,
    terminal: Option<(String, u32)>,
}
struct Pending {
    id: u32,
    key: String,
    generation: u64,
    epoch: Option<u32>,
    started: std::time::Instant,
    confirm: bool,
    publication: Option<(u64, u32)>,
    phase: Phase,
}
#[derive(PartialEq, Eq)]
enum Phase {
    Queued,
    Preparing,
    ReadyQueued,
    AwaitingConfirmation,
    CommitQueued,
    Committed,
    Cancelling,
}
impl Pending {
    fn expired(&self) -> bool {
        self.started.elapsed() >= std::time::Duration::from_secs(3)
    }

    fn sent(&self) -> bool {
        matches!(self.phase, Phase::Committed | Phase::Cancelling)
    }
}
// A boundary read authorizes one copy for the same foreground controller
// and sequence. Keep a process-keyed comparison value, never the text.
fn text_tag(text: &str) -> u64 {
    use std::hash::{BuildHasher, RandomState};
    static KEY: std::sync::LazyLock<RandomState> = std::sync::LazyLock::new(RandomState::new);
    KEY.hash_one(text)
}

impl Session {
    fn text_controller(&self, state: &super::State) -> Option<u64> {
        if !state.paste.sync
            || !state.text_allowed()
            || state.paste.resetting
            || state.closed
            || state.revoked
            || state.detached.is_some()
            || state.moving()
            || state.certificate.is_some()
            || *self.stop.borrow()
        {
            return None;
        }
        #[cfg(test)]
        if let Some((owner, _)) = state.paste.simulated_focus {
            return Some(owner);
        }
        #[cfg(all(windows, feature = "desktop"))]
        return super::file_clipboard::desktop::focused(self, state);
        #[cfg(not(all(windows, feature = "desktop")))]
        None
    }

    pub(super) fn sync_active(&self, state: &super::State) -> Option<u64> {
        if !state.flow.interactive() {
            return None;
        }
        self.text_controller(state)
    }

    // Registration and first ACK share the session lock. No clipboard API
    // (including sequence lookup) is needed to wait for the renderer.
    #[cfg(any(test, all(windows, feature = "desktop")))]
    pub(super) fn wait_text_frame(
        &self,
        state: &mut super::State,
        view_id: &str,
        order: u64,
    ) -> Option<Value> {
        let lease = self.text_controller(state)?;
        let view = state.view.as_ref()?;
        let grant = self.sharing.for_view(state.guest);
        if state.flow.interactive()
            || lease >= order
            || !grant.explicit
            || !grant.text()
            || view.id != view_id
            || view.tx.is_closed()
        {
            return None;
        }
        state.paste.frame_wait = Some(TextFrameWait {
            lease,
            generation: state.authority.generation,
            socket: view.key.clone(),
            until: std::time::Instant::now() + std::time::Duration::from_secs(5),
            notice: None,
        });
        Some(json!({"pendingFrame":true}))
    }

    pub(super) fn cancel_text_frame(&self, state: &mut super::State) {
        state.paste.frame_wait = None;
    }

    #[cfg(test)]
    pub(super) fn expire_text_frame(&self, state: &mut super::State) {
        state.paste.frame_wait.as_mut().unwrap().until = std::time::Instant::now();
    }

    fn frame_wait_current(&self, state: &super::State, wait: &TextFrameWait) -> bool {
        let grant = self.sharing.for_view(state.guest);
        grant.explicit
            && grant.text()
            && wait.generation == state.authority.generation
            && std::time::Instant::now() < wait.until
            && state
                .view
                .as_ref()
                .is_some_and(|v| v.key == wait.socket && !v.tx.is_closed())
            && self.sync_active(state) == Some(wait.lease)
    }

    pub(super) fn text_frame_current(&self, state: &super::State, event: &Value) -> bool {
        state.paste.frame_wait.as_ref().is_some_and(|wait| {
            wait.notice
                .as_ref()
                .is_some_and(|id| event["requestId"].as_str() == Some(id.as_str()))
                && event["payload"]["generation"] == wait.generation
                && self.frame_wait_current(state, wait)
        })
    }

    // Both notifications share one FIFO producer and one absolute deadline.
    // Only the unsent suffix waits for capacity, outside the session lock.
    fn send_text_resume(
        view: &super::View,
        until: std::time::Instant,
        source: Option<super::Output>,
        ready: Option<super::Output>,
    ) {
        use tokio::sync::mpsc::error::TrySendError;
        let mut events = source.into_iter().chain(ready);
        while let Some(event) = events.next() {
            match view.tx.try_send(event) {
                Ok(()) => {}
                Err(TrySendError::Closed(_)) => return,
                Err(TrySendError::Full(first)) => {
                    let tx = view.tx.clone();
                    tokio::spawn(async move {
                        for event in std::iter::once(first).chain(events) {
                            let Ok(Ok(slot)) =
                                tokio::time::timeout_at(until.into(), tx.reserve()).await
                            else {
                                return;
                            };
                            if std::time::Instant::now() >= until {
                                return;
                            }
                            slot.send(event);
                        }
                    });
                    return;
                }
            }
        }
    }

    fn local_version(&self, state: &super::State) -> Option<(u64, u32)> {
        let owner = self.sync_active(state)?;
        #[cfg(test)]
        if let Some(version) = state.paste.simulated_focus {
            return Some(version);
        }
        #[cfg(all(windows, feature = "desktop"))]
        return Some((owner, super::file_clipboard::desktop::text_sequence()?));
        #[cfg(not(all(windows, feature = "desktop")))]
        {
            let _ = owner;
            None
        }
    }

    fn publish_version(&self, state: &super::State) -> Option<(u64, u32)> {
        let version = self.local_version(state)?;
        // Switching panes does not make the pre-offer local copy new.
        (!state.paste.remote.is_some_and(|r| r.sequence == version.1)).then_some(version)
    }

    #[cfg(any(test, all(windows, feature = "desktop")))]
    pub(super) fn record_read(&self, state: &mut super::State, sequence: u32, text: &str) {
        state.paste.read = self
            .publish_version(state)
            .filter(|v| v.1 == sequence && sequence != 0)
            .map(|v| (v, text_tag(text)));
    }

    fn remote_version(&self, state: &super::State, remote: RemoteText) -> bool {
        if !self.remote_text_current(state)
            || state.view.as_ref().map(|v| v.key.as_str()) != state.paste.remote_socket.as_deref()
            || remote.generation != state.authority.generation
            || remote.offer != state.paste.latest_offer
            || remote.sequence == 0
        {
            return false;
        }
        self.local_version(state) == Some((remote.owner, remote.sequence))
    }

    #[cfg(any(test, all(windows, feature = "desktop")))]
    pub(super) fn activate_text(&self, state: &mut super::State, lease: u64) {
        // A new activation never inherits queued events, reads or body grants.
        state.paste.replay = None;
        self.cancel_text_frame(state);
        state.paste.notices.lock().unwrap().clear();
        state.paste.read = None;
        state.paste.published = None;
        state.paste.resume_lease = None;
        if let Some(remote) = state.paste.remote.as_mut() {
            remote.body = RemoteBody::SourceOnly;
            state.paste.resume_lease = Some(lease);
            if state.flow.interactive() {
                self.resume_text_source(state);
            }
        }
    }

    pub(super) fn resume_text_source(&self, state: &mut super::State) {
        let lease = state.paste.resume_lease.take();
        if lease.is_none() && state.paste.frame_wait.is_none() {
            return;
        }
        let Some(view) = state.view.as_ref() else {
            return;
        };
        let generation = state.authority.generation;
        let mut until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut ready = None;
        if let Some(mut wait) = state.paste.frame_wait.take() {
            if wait.notice.is_some() || !self.frame_wait_current(state, &wait) {
                return;
            }
            until = wait.until;
            let event = self.event(
                generation,
                view,
                "textFrameReady",
                json!({"generation":generation}),
            );
            if let super::Output::Json(value) = &event {
                wait.notice = value["requestId"].as_str().map(str::to_owned);
            }
            state.paste.frame_wait = Some(wait);
            ready = Some(event);
        }
        let mut source = None;
        if let (Some(owner), Some(mut remote)) = (lease, state.paste.remote) {
            remote.owner = owner;
            if remote.body == RemoteBody::SourceOnly && self.remote_version(state, remote) {
                state.paste.remote = Some(remote);
                let event = self.event(
                    generation,
                    view,
                    "remoteTextOffer",
                    json!({"sequence":remote.sequence}),
                );
                if let super::Output::Json(value) = &event {
                    state.paste.replay = value["requestId"]
                        .as_str()
                        .map(|id| (id.to_owned(), until, ready.is_some()));
                }
                source = Some(event);
            }
        }
        Self::send_text_resume(view, until, source, ready);
    }

    fn remote_offer(&self, p: Value) -> io::Result<()> {
        let offer = p["offer"]
            .as_u64()
            .filter(|v| *v != 0)
            .ok_or_else(malformed)?;
        let sequence = number(&p, "sequence").ok_or_else(malformed)?;
        if p.as_object().map(|o| o.len()) != Some(2) {
            return Err(malformed());
        }
        let mut state = self.lock();
        if !state.paste.sync || offer <= state.paste.latest_offer {
            return Ok(());
        }
        state.paste.latest_offer = offer;
        state.paste.resume_lease = None;
        state.paste.remote = None;
        if sequence == 0 || !self.remote_text_current(&state) {
            return Ok(());
        }
        let Some((owner, current)) = self.local_version(&state) else {
            return Ok(());
        };
        if current != sequence {
            return Ok(());
        }
        state.paste.remote_socket = state.view.as_ref().map(|v| v.key.clone());
        state.paste.remote = Some(RemoteText {
            offer,
            sequence,
            owner,
            generation: state.authority.generation,
            body: RemoteBody::Awaiting,
        });
        state.paste.read = None;
        state.paste.published = None;
        // Retire the frontend publication before delivering its negative result.
        self.emit(&state, "remoteTextOffer", json!({"sequence":sequence}));
        // Never send textReset here: it would discard the new anonymous response.
        if state
            .paste
            .pending
            .as_ref()
            .is_some_and(|p| p.publication.is_some())
        {
            self.paste_result(&mut state, Some(false));
        }
        Ok(())
    }

    #[cfg(any(test, all(windows, feature = "desktop")))]
    pub(super) fn remote_write_allowed(
        &self,
        state: &super::State,
        owner: u64,
        offer: u64,
        sequence: u32,
        text: &str,
    ) -> bool {
        let Some(remote) = state.paste.remote else {
            return false;
        };
        remote.owner == owner
            && remote.offer == offer
            && remote.sequence == sequence
            && remote.body == RemoteBody::Received(text_tag(text))
            && self.remote_version(state, remote)
    }

    #[cfg(any(test, all(windows, feature = "desktop")))]
    pub(super) fn take_remote_write(
        &self,
        state: &mut super::State,
        owner: u64,
        offer: u64,
        sequence: u32,
        text: &str,
    ) -> bool {
        if !self.remote_write_allowed(state, owner, offer, sequence, text) {
            return false;
        }
        // Consume the socket authorization once across both write actions.
        // Keep the source fence even if EmptyClipboard subsequently fails.
        state.paste.remote_socket = None;
        true
    }

    pub(super) fn remember_text(&self, state: &super::State, event: &Value) -> bool {
        if event["type"] == "clipboard" || event["type"] == "remoteTextOffer" {
            let Some(remote) = state.paste.remote else {
                return false;
            };
            if !self.remote_version(state, remote) {
                return false;
            }
            return Self::remember_version(state, event, (remote.offer, remote.sequence));
        }
        let version = if event["type"] == "localClipboardChanged" {
            self.sync_active(state).map(|owner| (owner, 0))
        } else {
            self.local_version(state)
        };
        let Some(version) = version else {
            return false;
        };
        if event["type"] == "textPublished" && state.paste.published != Some(version) {
            return false;
        }
        Self::remember_version(state, event, version)
    }

    fn remember_version(state: &super::State, event: &Value, version: (u64, u32)) -> bool {
        let mut notices = state.paste.notices.lock().unwrap();
        // The 16-slot view FIFO and one in-flight write. Never cache the payload.
        if notices.len() >= 17 {
            notices.pop_front();
        }
        notices.push_back((event["requestId"].as_str().unwrap().to_owned(), version));
        true
    }

    pub(super) fn text_notice_current(&self, state: &super::State, event: &Value) -> bool {
        if !state.paste.sync {
            return true;
        }
        if event["type"] == "remoteTextOffer" {
            if let Some(remote) = state
                .paste
                .remote
                .filter(|r| r.body == RemoteBody::SourceOnly)
            {
                return state
                    .paste
                    .replay
                    .as_ref()
                    .is_some_and(|(id, until, paired)| {
                        event["requestId"].as_str() == Some(id.as_str())
                            && std::time::Instant::now() < *until
                            && (!paired
                                || state
                                    .paste
                                    .frame_wait
                                    .as_ref()
                                    .is_some_and(|wait| self.frame_wait_current(state, wait)))
                            && self.remote_version(state, remote)
                    });
            }
        }
        let version = state
            .paste
            .notices
            .lock()
            .unwrap()
            .iter()
            .find(|(id, _)| event["requestId"].as_str() == Some(id.as_str()))
            .map(|(_, version)| *version);
        version.is_some_and(|v| {
            if event["type"] == "clipboard" || event["type"] == "remoteTextOffer" {
                state.paste.remote.is_some_and(|remote| {
                    v == (remote.offer, remote.sequence) && self.remote_version(state, remote)
                })
            } else if event["type"] == "localClipboardChanged" {
                self.sync_active(state) == Some(v.0)
            } else {
                self.local_version(state) == Some(v)
                    && (event["type"] != "textPublished" || state.paste.published == Some(v))
            }
        })
    }

    pub(super) fn remote_text_current(&self, state: &super::State) -> bool {
        !state.revoked
            && !state.moving()
            && !state.paste.resetting
            && !state.text_denied()
            && self.sharing.for_view(state.guest).text_from_remote
            && (!state.paste.sync
                || (state.text_allowed()
                    && !state.closed
                    && state.detached.is_none()
                    && state.certificate.is_none()
                    && state.flow.interactive()
                    && state.view.as_ref().is_some_and(|v| !v.tx.is_closed())
                    && !*self.stop.borrow()))
    }

    pub(super) fn local_change_current(&self, state: &super::State) -> bool {
        self.can_paste(state) && self.sync_active(state).is_some()
    }

    #[cfg(any(test, all(windows, feature = "desktop")))]
    pub(super) fn local_change(&self) {
        let state = self.lock();
        if self.local_change_current(&state) {
            if let Some(view) = state.view.as_ref().filter(|v| v.tx.capacity() > 2) {
                self.notify(&state, view, "localClipboardChanged", json!({}));
            }
        }
    }

    #[cfg(test)]
    pub(super) fn age_paste(&self) {
        self.lock().paste.pending.as_mut().unwrap().started -= std::time::Duration::from_secs(4);
    }
    // Drain the previous owner's queued clipboard messages and outstanding
    // anonymous format-data response before accepting data for this view.
    pub(super) fn reset_text(&self, state: &mut super::State) -> AppResult<()> {
        self.cancel_text_frame(state);
        state.paste.read = None;
        state.paste.remote = None;
        state.paste.remote_socket = None;
        state.paste.resume_lease = None;
        state.paste.published = None;
        state.paste.notices.lock().unwrap().clear();
        if !state.paste.pending.as_ref().is_some_and(Pending::sent) {
            state.paste.pending = None;
        }
        if !state.paste.supported {
            return Ok(());
        }
        state.paste.reset = state.paste.reset.checked_add(1).ok_or_else(invalid)?;
        state.paste.resetting = true;
        self.command("textReset", json!({"id":state.paste.reset}))
    }
    fn can_paste(&self, state: &super::State) -> bool {
        state.paste.supported
            && !state.paste.resetting
            && state.text_allowed()
            && self.sharing.for_view(state.guest).text_to_remote
            && !state.closed
            && !state.revoked
            && state.detached.is_none()
            && !state.moving()
            && state.certificate.is_none()
            && state.size.is_some()
            && state.flow.interactive()
            && !*self.stop.borrow()
    }
    #[cfg(all(windows, feature = "desktop"))]
    pub(super) fn boundary_text_allowed(&self, state: &super::State) -> bool {
        !state.paste.resetting && state.text_allowed()
    }

    fn paste_current(&self, state: &super::State, id: u32) -> bool {
        self.can_paste(state)
            && state.paste.pending.as_ref().is_some_and(|p| {
                p.id == id
                    && p.generation == state.authority.generation
                    && p.epoch == state.flow.epoch()
                    && state
                        .view
                        .as_ref()
                        .is_some_and(|v| v.key == p.key && !v.tx.is_closed())
                    && !p.expired()
            })
    }
    pub(super) fn paste_ready_current(&self, state: &super::State, payload: &Value) -> bool {
        state.paste.pending.as_ref().is_some_and(|p| {
            p.phase == Phase::ReadyQueued
                && number(payload, "id") == Some(p.id)
                && self.paste_current(state, p.id)
        })
    }

    pub(crate) fn paste_ready_sent(&self, key: &str, payload: &Value) {
        let mut state = self.lock();
        if self.paste_ready_current(&state, payload) {
            let pending = state.paste.pending.as_mut().unwrap();
            if pending.key == key {
                pending.phase = Phase::AwaitingConfirmation;
            }
        }
    }

    fn commit_paste(&self, state: &mut super::State, id: u32) -> AppResult<()> {
        self.command("textPasteCommit", json!({"id":id}))?;
        state.paste.pending.as_mut().unwrap().phase = Phase::CommitQueued;
        Ok(())
    }

    // Local retirement must invalidate queued IPC and notify even a v1 helper.
    // Its textReset fences the pump without consuming the anonymous format ACK.
    pub(super) fn finish_paste(&self, state: &mut super::State, ok: bool) {
        let Some(p) = state.paste.pending.as_mut() else {
            return;
        };
        if p.phase == Phase::Cancelling {
            return;
        }
        let reset = p.confirm || p.sent() || p.publication.is_some();
        if p.sent() {
            // The writer may already have handed bytes to the pipe. Reset is
            // best effort. Only the helper can say which operation won.
            p.phase = Phase::Cancelling;
        } else {
            self.paste_result(state, Some(ok));
        }
        if reset && self.reset_text(state).is_err() {
            self.stop.send_replace(true);
        }
    }

    pub(super) fn paste_pipe_closed(&self, state: &mut super::State) {
        if state.paste.pending.as_ref().is_some_and(Pending::sent) {
            self.paste_result(state, None);
        } else {
            state.paste.pending = None;
        }
    }

    pub(super) fn terminal_paste(state: &super::State, key: &str, event: &Value) -> bool {
        state
            .paste
            .terminal
            .as_ref()
            .is_some_and(|(owner, id)| owner == key && number(&event["payload"], "id") == Some(*id))
    }

    fn paste_result(&self, state: &mut super::State, ok: Option<bool>) {
        if let Some(p) = state.paste.pending.take() {
            if state.view.as_ref().is_some_and(|v| v.key == p.key)
                && state.authority.generation == p.generation
                && !state.closed
                && !state.revoked
            {
                if p.publication.is_some() {
                    state.paste.published = p.publication.filter(|_| ok == Some(true));
                    self.emit(
                        state,
                        "textPublished",
                        json!({"id":p.id,"ok":ok.unwrap_or(false)}),
                    );
                    return;
                }
                let result = match ok {
                    Some(ok) => json!({"id":p.id,"ok":ok}),
                    None => json!({"id":p.id,"unknown":true,"retryable":false}),
                };
                state.paste.terminal = Some((p.key, p.id));
                self.emit(state, "textPasteResult", result);
            }
        }
    }
    // The drive audit can stall independently of the IPC deadline.
    pub(super) async fn paste_timer(&self) {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            self.expire_paste();
        }
    }

    pub(super) fn expire_paste(&self) {
        let mut state = self.lock();
        if state
            .paste
            .pending
            .as_ref()
            .is_some_and(|p| p.sent() && p.expired())
        {
            self.finish_paste(&mut state, false);
            self.paste_result(&mut state, None);
            return;
        }
        if state
            .paste
            .pending
            .as_ref()
            .is_some_and(|p| !self.paste_current(&state, p.id))
        {
            self.finish_paste(&mut state, false);
        }
    }
    pub(super) fn paste_write_allowed(&self, command: &Value) -> bool {
        if !matches!(
            command["type"].as_str(),
            Some("textPaste" | "textPasteCommit" | "textPublish")
        ) {
            return true;
        }
        let Some(id) = number(&command["payload"], "id") else {
            return false;
        };
        let mut state = self.lock();
        if !self.paste_current(&state, id) {
            return false;
        }
        let publication = state.paste.pending.as_ref().unwrap().publication;
        if (command["type"] == "textPublish") != publication.is_some() {
            return false;
        }
        if publication.is_some() && state.paste.pending.as_ref().unwrap().phase != Phase::Queued {
            return false;
        }
        if publication.is_some() && self.publish_version(&state) != publication {
            self.paste_result(&mut state, Some(false));
            return false;
        }
        let pending = state.paste.pending.as_mut().unwrap();
        match pending.phase {
            Phase::Queued if publication.is_some() || command["type"] == "textPaste" => {
                pending.phase = Phase::Preparing;
                true
            }
            Phase::CommitQueued if command["type"] == "textPasteCommit" => {
                pending.phase = Phase::Committed;
                true
            }
            _ => false,
        }
    }

    pub fn input(&self, key: &str, event: Envelope) -> AppResult<()> {
        let mut state = self.lock();
        self.expire_preview(&mut state);
        if event.version != 1
            || event.sid != self.sid
            || !state.matches_socket(key, &event.view_id)
            || event.generation != state.authority.generation
            || state.closed
            || !(event.request_id.is_u64()
                || event.request_id.as_str().is_some_and(super::valid_id))
        {
            return Err(denied());
        }
        let p = event.payload;
        let fields = p.as_object().ok_or_else(invalid)?.len();
        let kind = event.kind.as_str();
        if state.preview.as_ref().is_some_and(|p| p.target.key == key) {
            if kind == "ack" && fields == 1 {
                return self.preview_ack(&mut state, number(&p, "seq").ok_or_else(invalid)?);
            }
            return Err(denied());
        }
        if state.home.as_ref().is_some_and(|v| v.key == key) {
            return if kind == "reclaim" && fields == 0 {
                self.request_return(&mut state)
            } else {
                Err(denied())
            };
        }
        match kind {
            "frameMode" => {
                let mode = super::pacing::mode(&p).ok_or_else(invalid)?;
                if !state.pacing.enabled
                    || state.revoked
                    || state.moving()
                    || state.detached.is_some()
                    || state.certificate.is_some()
                    || *self.stop.borrow()
                {
                    return Err(denied());
                }
                self.commands
                    .try_send(json!({"type":kind,"payload":{"mode":mode}}))
                    .map_err(|_| denied())
            }
            "audioVolume" => {
                let volume = number(&p, "volume")
                    .filter(|v| fields == 1 && *v <= 100)
                    .ok_or_else(invalid)?;
                if state.audio.is_none()
                    || state.revoked
                    || state.moving()
                    || state.detached.is_some()
                    || state.certificate.is_some()
                    || *self.stop.borrow()
                {
                    return Err(denied());
                }
                self.commands
                    .try_send(json!({"type":kind,"payload":{"volume":volume}}))
                    .map_err(|_| denied())
            }
            "return" if fields == 0 => self.request_return(&mut state),
            "certificateDecision" if fields == 2 => {
                let accept = p["accept"].as_bool().ok_or_else(invalid)?;
                let remember = p["remember"].as_bool().ok_or_else(invalid)?;
                let cert = state.certificate.take().ok_or_else(denied)?;
                // Only an explicit decision by the current owner can stage a pin.
                self.command(kind, json!({"accept":accept,"remember":false}))?;
                if accept && remember && pin_eligible(&cert) {
                    state.remember = Some(cert);
                }
                Ok(())
            }
            "releaseAll" if fields == 0 => {
                self.finish_paste(&mut state, false);
                self.command(kind, p)
            }
            "textPaste" | "textPublish" => {
                let id = number(&p, "id")
                    .filter(|id| *id > state.paste.last)
                    .ok_or_else(invalid)?;
                let publish = kind == "textPublish";
                let confirm = !publish && p["confirm"] == true;
                let publication = if publish {
                    state.paste.read.and_then(|(version, tag)| {
                        (self.publish_version(&state) == Some(version)
                            && p["text"]
                                .as_str()
                                .is_some_and(|s| s.len() <= 131072 && text_tag(s) == tag))
                        .then_some(version)
                    })
                } else {
                    None
                };
                if !((fields == 2 && p.get("confirm").is_none()) || (fields == 3 && confirm))
                    || !p["text"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && s.len() <= 131072 && !s.contains('\0'))
                    || !self.can_paste(&state)
                    || event.received.elapsed() >= std::time::Duration::from_secs(3)
                    || (publish && publication.is_none())
                    || state.paste.pending.as_ref().is_some_and(|old| {
                        !publish || old.publication.is_none() || old.publication == publication
                    })
                {
                    let reply = if publish {
                        "textPublished"
                    } else {
                        "textPasteResult"
                    };
                    self.emit(&state, reply, json!({"id":id,"ok":false}));
                    return Ok(());
                }
                if publish {
                    // A newer sequence supersedes the old publication. The
                    // helper drains its anonymous ACK before advertising again.
                    self.paste_result(&mut state, Some(false));
                    state.paste.notices.lock().unwrap().clear();
                    state.paste.remote = None;
                    state.paste.read = None;
                }
                state.paste.last = id;
                state.paste.pending = Some(Pending {
                    id,
                    key: key.to_owned(),
                    generation: state.authority.generation,
                    epoch: state.flow.epoch(),
                    started: event.received,
                    confirm,
                    publication,
                    phase: Phase::Queued,
                });
                let queued = self.command(kind, json!({"id":id,"text":p["text"]}));
                if queued.is_err() {
                    self.paste_result(&mut state, Some(false));
                }
                queued
            }
            "textPasteCommit" | "textPasteCancel" => {
                let id = number(&p, "id")
                    .filter(|id| *id != 0 && fields == 1)
                    .ok_or_else(invalid)?;
                let Some(pending) = state
                    .paste
                    .pending
                    .as_ref()
                    .filter(|a| a.confirm && a.id == id)
                else {
                    return Ok(());
                };
                if kind == "textPasteCancel" || !self.paste_current(&state, id) {
                    self.finish_paste(&mut state, false);
                } else if pending.phase == Phase::AwaitingConfirmation {
                    self.commit_paste(&mut state, id)?;
                }
                Ok(())
            }
            "refresh" if fields == 0 && state.size.is_some() && state.certificate.is_none() => {
                // Rebase pixels only. Replay current evidence under the same
                // owner without retiring Explorer's outstanding paste.
                if !state.moving() && (state.has_snapshot() || self.files_current(&state)) {
                    if let Some(view) = &state.view {
                        self.notify(&state, view, "capabilities", self.owner_caps(&state));
                    }
                }
                // A preview already requested the next full frame. Do not
                // invalidate it again on visibility or native fallback events.
                if state.preview.is_some() && state.flow.waiting_for_full() {
                    return Ok(());
                }
                self.refresh(&mut state)
            }
            "ack" if fields == 1 => {
                let seq = number(&p, "seq").ok_or_else(invalid)?;
                if state.native.is_none() {
                    self.acknowledge(&mut state, seq)?;
                }
                Ok(())
            }
            _ => {
                let screen = state.size.ok_or_else(denied)?;
                if state.certificate.is_some()
                    || !state.flow.interactive()
                    || (kind == "resize" && !state.can_resize())
                    || (kind == "clipboard" && state.text_denied())
                    || !allowed(
                        kind,
                        &p,
                        screen,
                        self.sharing.for_view(state.guest).text_to_remote,
                    )
                {
                    return Err(denied());
                }
                let input_cancels = kind == "text"
                    || (kind == "key" && p["down"] == true && p["scanCode"] != 29)
                    || (kind == "mouse" && p["flags"] != 2048);
                if matches!(kind, "clipboard" | "resize")
                    || (input_cancels
                        && state
                            .paste
                            .pending
                            .as_ref()
                            .is_some_and(|p| p.publication.is_none()))
                {
                    self.finish_paste(&mut state, false);
                }
                self.command(kind, p)
            }
        }
    }

    async fn certificate(&self, p: Value) -> io::Result<()> {
        let fingerprint = p["fingerprint"].as_str().ok_or_else(malformed)?;
        if p["host"].as_str() != Some(self.host.as_str())
            || number(&p, "port") != Some(self.port.into())
            || fingerprint.len() != 64
            || !fingerprint.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(malformed());
        }
        let known: Option<String> =
            sqlx::query_scalar("SELECT fingerprint FROM rdp_certificates WHERE host=? AND port=?")
                .bind(&self.host)
                .bind(i64::from(self.port))
                .fetch_optional(&self.db)
                .await
                .map_err(|_| malformed())?;
        let fingerprint = fingerprint.to_ascii_uppercase();
        let remembered = known
            .as_ref()
            .is_some_and(|s| s.eq_ignore_ascii_case(&fingerprint));
        let changed = p["changed"] == true || (known.is_some() && !remembered);
        let mut cert = json!({
            "host":self.host,"port":self.port,"fingerprint":fingerprint,
            "subject":p["subject"].as_str().unwrap_or_default(),
            "issuer":p["issuer"].as_str().unwrap_or_default(),
            "validFrom":p["validFrom"].as_str(),
            "validTo":p["validTo"].as_str(),
            "changed":changed, "remembered":remembered,
            "pinEligible":p["pinEligible"]==true && p["changed"].is_boolean()
                && p.get("ipPinEligible").is_none()
        });
        if ip_pin_eligible(&p) {
            cert["ipPinEligible"] = true.into();
        }
        if let Some(reason) = p.get("pinReason") {
            cert["pinReason"] = reason.clone();
        }
        if let Some(reason) = pin_reason(&cert) {
            cert["pinEligible"] = false.into();
            cert["pinReason"] = reason.into();
        }
        let mut state = self.lock();
        if state.closed || state.revoked || state.certificate.is_some() {
            return Err(malformed());
        }
        self.fail_preview(&mut state);
        self.reset_files(&mut state);
        state.reset_flow(false);
        state.flow.cursor = None;
        self.stop_native(&mut state);
        state.remember = None;
        if remembered
            && !changed
            && pin_eligible(&cert)
            && state.started
            && state.detached.is_none()
            && state
                .view
                .as_ref()
                .is_some_and(|owner| !owner.tx.is_closed())
        {
            return self
                .command(
                    "certificateDecision",
                    json!({"accept":true,"remember":false}),
                )
                .map_err(|_| malformed());
        }
        state.certificate = Some(cert.clone());
        self.emit(&state, "certificate", cert);
        Ok(())
    }

    pub(super) async fn receive(&self, packet: Packet) -> io::Result<()> {
        let event = match packet {
            Packet::Binary(bytes) => {
                let mut state = self.lock();
                #[cfg(any(
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                ))]
                let _ = state.shared.observe_frame();
                self.expire_preview(&mut state);
                if (state.view.is_none() && state.preview.is_none()) || state.flow.stale(&bytes) {
                    return Ok(());
                }
                // PNG batches still in the pipe at the switch cannot appear
                // on the new native surface, even before its first full frame.
                #[cfg(any(
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                ))]
                if state.shared.active() {
                    // Old PNGs were filtered by stale() above. A current
                    // canvas batch here means the Unix producer left shared
                    // mode without a receipt. Rebase instead of waiting on it.
                    #[cfg(unix)]
                    self.fallback(&mut state, "shared_transport");
                    return Ok(());
                }
                let (width, height) = state.size.ok_or_else(malformed)?;
                if state.certificate.is_some() {
                    return Err(malformed());
                }
                let frame = Frame::parse(bytes, width, height)?;
                if state.flow.offer(&frame) {
                    if frame.full {
                        // A full batch can advance epoch without a resize event.
                        // Keep the new helper state for ACK, discard queued output.
                        state.clear_cursor_notice();
                    }
                    if let Some(binding) = &state.native {
                        if binding.submit(frame).is_err() {
                            self.fallback(&mut state, "native_busy");
                        }
                    } else {
                        if let Some(preview) = state
                            .preview
                            .as_mut()
                            .filter(|p| p.seq.is_none() && frame.full)
                        {
                            preview.seq = Some(frame.seq);
                            if preview.target.submit(frame.clone()).is_err() {
                                self.fail_preview(&mut state);
                            }
                        }
                        if let Some(owner) = &state.view {
                            if let Err(e) = owner.submit(frame) {
                                if !owner.tx.is_closed() && state.preview.is_none() {
                                    return Err(e);
                                }
                            }
                        }
                    }
                } else if state.flow.needs_refresh() {
                    self.refresh(&mut state).map_err(|_| malformed())?;
                }
                return Ok(());
            }
            Packet::Event(event) => event,
        };
        let p = event.payload;
        let kind = event.kind.as_str();
        match kind {
            #[cfg(any(
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            "sharedFrame" | "sharedBound" | "sharedFailed" => self.receive_shared(kind, p).await?,
            #[cfg(all(windows, feature = "desktop"))]
            "textureFrame" | "textureFailed" => self.receive_texture(kind, p)?,
            "certificate" => self.certificate(p).await?,
            "cursor" => self.receive_cursor(p),
            #[cfg(feature = "desktop")]
            name if name.starts_with("directoryMapping") => self.receive_mapping(name, p)?,
            #[cfg(not(feature = "desktop"))]
            name if name.starts_with("directoryMapping") => return Err(malformed()),
            name if name.starts_with("fileClipboard") => self.receive_files(name, p),
            "ready" | "resize" => {
                let (width, height) = size(&p).ok_or_else(malformed)?;
                let remember = {
                    let mut state = self.lock();
                    if state.closed || state.revoked || state.certificate.is_some() {
                        return Err(malformed());
                    }
                    // A geometry update is not proof of a successful login.
                    if kind == "ready" {
                        #[cfg(feature = "desktop")]
                        state.mapping.ready(&p)?;
                        #[cfg(not(feature = "desktop"))]
                        if p.get("directoryMapping").is_some() {
                            return Err(malformed());
                        }
                        state.remember.take().filter(pin_eligible)
                    } else {
                        None
                    }
                };
                if let Some(cert) = remember {
                    let fingerprint = cert["fingerprint"].as_str().ok_or_else(malformed)?;
                    sqlx::query("INSERT OR REPLACE INTO rdp_certificates(host,port,fingerprint) VALUES(?,?,?)")
                        .bind(&self.host).bind(i64::from(self.port)).bind(fingerprint)
                        .execute(&self.db).await.map_err(|_| malformed())?;
                }
                let mut state = self.lock();
                if kind == "ready" {
                    state.pacing.enabled = p["framePacingV1"] == super::ipc::PACING;
                    state.audio = (state.audio_requested
                        && p["audioPlaybackV1"] == super::ipc::AUDIO_V1)
                        .then(|| {
                            if p["audioInitV1"] == super::ipc::AUDIO_INIT {
                                json!({"volume":state.initial_volume.unwrap_or(100),"available":false,"waiting":true})
                            } else {
                                json!({"volume":100,"available":false})
                            }
                        });
                    state.paste.supported = p["textPasteV1"] == super::ipc::PASTE_V1;
                    state.paste.sync = state.text_listener
                        && self.sharing.explicit
                        && state.paste.supported
                        && p["textClipboardSyncV1"] == super::ipc::SYNC_V1;
                    self.files_ready(&mut state, &p)?;
                }
                #[cfg(any(
                    all(windows, feature = "desktop"),
                    all(
                        feature = "desktop",
                        any(target_os = "linux", target_os = "macos"),
                        any(target_arch = "x86_64", target_arch = "aarch64")
                    )
                ))]
                if kind == "ready" {
                    state.shared.negotiate(&p);
                }
                // Re-arm the read-only client's one ACK for the new geometry.
                if let Some(preview) = &mut state.preview {
                    preview.seq = None;
                    preview.delivered = false;
                }
                if let Some(preview) = &state.preview {
                    if !self.notify(
                        &state,
                        &preview.target,
                        "ready",
                        json!({"width":width,"height":height,"preview":true}),
                    ) {
                        self.fail_preview(&mut state);
                    }
                }
                self.finish_paste(&mut state, false);
                state.reset_flow(kind == "resize");
                if kind == "ready" {
                    state.flow.cursor = (p["cursor"].as_u64() == Some(1)).then(Default::default);
                    #[cfg(unix)]
                    if let Some(drive) = &self.drive {
                        drive.negotiate_close(p["driveClose"].as_u64());
                    }
                }
                state.drop_native();
                state.size = Some((width, height));
                self.emit(&state, kind, json!({"width":width,"height":height}));
                if kind == "ready" {
                    self.publish_audio(&mut state);
                }
                #[cfg(feature = "desktop")]
                if kind == "ready" && state.mapping.bound() {
                    self.emit(&state, "capabilities", self.owner_caps(&state));
                }
            }
            "capabilities" => {
                let mut state = self.lock();
                if let Some(caps) = state.update_caps(&p)? {
                    if !state.text_allowed() {
                        self.cancel_text_frame(&mut state);
                        self.finish_paste(&mut state, false);
                        state.paste.read = None;
                        state.paste.remote = None;
                        if state.paste.published.is_some() {
                            self.reset_text(&mut state).map_err(|_| malformed())?;
                        }
                    }
                    self.emit(&state, kind, self.owner_caps(&state));
                    if let Some(preview) = &state.preview {
                        self.notify(
                            &state,
                            &preview.target,
                            kind,
                            caps.payload(self.sharing.for_view(!state.guest)),
                        );
                    }
                }
            }
            "frameState" => {
                let mut state = self.lock();
                if state.pacing.enabled {
                    if let Some(snapshot) = super::pacing::snapshot(p) {
                        state.pacing.snapshot = Some(snapshot);
                        self.publish_pacing(&mut state);
                    }
                }
            }
            "audioState" => {
                let mut state = self.lock();
                if state.audio.is_some()
                    && !state.closed
                    && !state.revoked
                    && p.as_object().is_some_and(|o| {
                        o.len() == 2
                            || (o.len() == 3
                                && p["waiting"].is_boolean()
                                && !(p["waiting"] == true && p["available"] == true))
                    })
                    && p["available"].is_boolean()
                    && number(&p, "volume").is_some_and(|v| v <= 100)
                    && state.audio.as_ref() != Some(&p)
                {
                    state.audio = Some(p);
                    self.publish_audio(&mut state);
                }
            }
            "textResetDone" => {
                if p.as_object().map(|o| o.len()) != Some(1)
                    || !p["id"].as_u64().is_some_and(|id| id > 0)
                {
                    return Err(malformed());
                }
                let mut state = self.lock();
                if state.paste.resetting && p["id"].as_u64() == Some(state.paste.reset) {
                    state.paste.resetting = false;
                }
            }
            "textPasteReady" | "textPasteResult" | "textPublished" => {
                let id = number(&p, "id")
                    .filter(|id| *id != 0)
                    .ok_or_else(malformed)?;
                let ready = kind == "textPasteReady";
                if p.as_object().map(|o| o.len()) != Some(if ready { 1 } else { 2 })
                    || (!ready && !p["ok"].is_boolean())
                {
                    return Err(malformed());
                }
                let mut state = self.lock();
                let Some(pending) = state.paste.pending.as_ref().filter(|a| a.id == id) else {
                    return Ok(());
                };
                if (kind == "textPublished") != pending.publication.is_some() {
                    return Ok(());
                }
                let current = self.paste_current(&state, id);
                if let Some(version) = pending.publication {
                    if pending.phase == Phase::Preparing {
                        let ok = p["ok"] == true
                            && current
                            && self.publish_version(&state) == Some(version);
                        self.paste_result(&mut state, Some(ok));
                    }
                } else if pending.sent() && pending.expired() {
                    self.finish_paste(&mut state, false);
                    self.paste_result(&mut state, None);
                } else if !ready {
                    let ok = pending.sent() && p["ok"] == true;
                    self.paste_result(&mut state, Some(ok));
                } else if !current {
                    self.finish_paste(&mut state, false);
                } else if pending.phase == Phase::Preparing {
                    if pending.confirm {
                        state.paste.pending.as_mut().unwrap().phase = Phase::ReadyQueued;
                        self.emit(&state, "textPasteReady", json!({"id":id}));
                    } else {
                        self.commit_paste(&mut state, id).map_err(|_| malformed())?;
                    }
                }
            }
            "clipboardOffer" => self.remote_offer(p)?,
            "clipboard" => {
                let mut state = self.lock();
                let p = if state.paste.sync {
                    let Some(mut remote) = state.paste.remote else {
                        return Ok(());
                    };
                    if p.as_object().map(|o| o.len()) != Some(3)
                        || p["offer"].as_u64() != Some(remote.offer)
                        || number(&p, "sequence") != Some(remote.sequence)
                        || remote.body != RemoteBody::Awaiting
                        || !self.remote_version(&state, remote)
                    {
                        return Ok(());
                    }
                    let body = json!({"text":p["text"]});
                    if !allowed(kind, &body, (0, 0), true) {
                        return Ok(());
                    }
                    remote.body = RemoteBody::Received(text_tag(
                        body["text"].as_str().ok_or_else(malformed)?,
                    ));
                    state.paste.remote = Some(remote);
                    body
                } else {
                    p
                };
                if !state.closed
                    && self.remote_text_current(&state)
                    && allowed(kind, &p, (0, 0), true)
                {
                    self.emit(&state, kind, p);
                }
            }
            "fileWarning" if self.sharing.drive && p["code"] == "RDP_DRIVE_LIMIT" => {
                let state = self.lock();
                if let Some(view) = &state.view {
                    if view.tx.capacity() > 2 {
                        self.notify(&state, view, kind, json!({"code":"RDP_DRIVE_LIMIT"}));
                    }
                }
            }
            "error" => {
                let mut state = self.lock();
                state.remember = None;
                // Never relay a raw helper diagnostic, it may contain a private path.
                let code = p["code"]
                    .as_str()
                    .filter(|s| {
                        s.len() <= 64
                            && !s.is_empty()
                            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
                    .unwrap_or("RDP_HELPER_ERROR");
                let mut message = "RDP connection or operation failed";
                if code == "RDP_AVC_RECOVERY_FAILED"
                    && !state.closed
                    && !state.revoked
                    && state.size.is_some()
                {
                    if let Some(key) = state.pacing.retry.take() {
                        key.arm();
                        message = "Graphics recovery failed. Reconnect within 10 minutes to try once without AVC.";
                    }
                }
                self.emit(&state, kind, json!({"code":code,"message":message}));
            }
            "closed" => self.finish(),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rdp_validates_inputs_and_grants() {
        let screen = (1280, 720);
        assert!(allowed(
            "mouse",
            &json!({"x":0,"y":719,"flags":0x9000}),
            screen,
            false
        ));
        assert!(!allowed(
            "mouse",
            &json!({"x":1280,"y":0,"flags":0x800}),
            screen,
            false
        ));
        assert!(!allowed(
            "mouse",
            &json!({"x":0,"y":0,"flags":0xffff}),
            screen,
            false
        ));
        assert!(!allowed(
            "clipboard",
            &json!({"text":"test"}),
            screen,
            false
        ));
        assert!(allowed("clipboard", &json!({"text":"test"}), screen, true));
        assert!(!allowed(
            "key",
            &json!({"scanCode":0,"extended":false,"down":true}),
            screen,
            false
        ));
        assert!(!allowed("connect", &json!({}), screen, true));
    }
}
