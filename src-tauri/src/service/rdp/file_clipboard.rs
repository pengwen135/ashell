//! A file clipboard lease belongs to one direct controller, independently
//! of the renderer epoch, text clipboard, and redirected drives.
use super::{capabilities::Status, files, Session, Sharing, State};
use serde::Deserialize;
use serde_json::{json, Value};
#[cfg(feature = "desktop")]
use std::time::Instant;
use std::{collections::VecDeque, io, sync::Arc, time::Duration};
use tokio::sync::Notify;

// A Value would silently keep the last copy of a duplicated permission
// or item field. Check the original wire object before consuming evidence.
pub(super) fn check_packet(bytes: &[u8]) -> io::Result<()> {
    use serde::de::{IgnoredAny, MapAccess, Visitor};
    struct Fields;
    impl<'de> Visitor<'de> for Fields {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unique clipboard fields")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            let mut keys = std::collections::HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                let items = key == "items";
                if !keys.insert(key) || keys.len() > 32 {
                    return Err(serde::de::Error::custom("invalid fields"));
                }
                if items {
                    let _: Vec<Entry> = map.next_value()?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(())
        }
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        #[serde(rename = "name")]
        _name: IgnoredAny,
        #[serde(rename = "size")]
        _size: IgnoredAny,
        #[serde(default, rename = "kind")]
        _kind: Option<IgnoredAny>,
    }
    fn fields<'de, D: serde::Deserializer<'de>>(d: D) -> Result<(), D::Error> {
        d.deserialize_map(Fields)
    }
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "payload", deserialize_with = "fields")]
        _payload: (),
    }
    if bytes.len() > 96 * 1024 || serde_json::from_slice::<Envelope>(bytes).is_err() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

#[cfg(feature = "desktop")]
pub mod desktop;
#[cfg(feature = "desktop")]
pub use desktop::{install, window_destroyed};
#[cfg(all(feature = "desktop", target_os = "linux"))]
mod linux;
#[cfg(all(feature = "desktop", target_os = "linux"))]
pub(super) use linux::wait_ready;
#[cfg(all(
    feature = "desktop",
    any(target_os = "macos", all(test, target_os = "linux"))
))]
mod macos;
#[cfg(all(feature = "desktop", target_os = "macos"))]
pub(super) use macos::wait_ready;
#[cfg(test)]
#[path = "tests/file_clipboard.rs"]
mod tests;
#[cfg(all(feature = "desktop", any(target_os = "macos", target_os = "linux")))]
pub(super) mod unix;
#[cfg(all(feature = "desktop", windows))]
mod windows;
#[cfg(feature = "desktop")]
mod worker;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Directions {
    pub(super) to: bool,
    pub(super) from: bool,
}

impl Directions {
    // HTTP presentation only. This hint never enters Sharing, the private
    // handshake, or the controller's evidence about the remote channel.
    pub(super) fn advertise(self, result: &mut Value) {
        result["fileClipboardVersion"] = 1.into();
        result["fileClipboardToRemote"] = self.to.into();
        result["fileClipboardFromRemote"] = self.from.into();
        #[cfg(all(feature = "desktop", target_os = "macos"))]
        if self.from {
            result["fileClipboardNativeCopyConfirmation"] = true.into();
        }
    }

    pub(super) fn covers(self, sharing: Sharing) -> bool {
        (!sharing.file_to_remote || self.to) && (!sharing.file_from_remote || self.from)
    }

    #[cfg(feature = "desktop")]
    fn supports(self, direction: Direction) -> bool {
        match direction {
            Direction::ToRemote => self.to,
            Direction::FromRemote => self.from,
        }
    }
}

pub(super) fn directions(desktop: bool) -> Directions {
    #[cfg(feature = "desktop")]
    if desktop && files::enabled() && desktop::installed() {
        #[cfg(windows)]
        return Directions {
            to: true,
            from: true,
        };
        #[cfg(target_os = "macos")]
        return macos::directions();
        #[cfg(target_os = "linux")]
        return linux::directions();
    }
    let _ = desktop;
    Directions::default()
}

#[cfg(any(feature = "desktop", test))]
pub(super) fn available(desktop: bool) -> bool {
    let d = directions(desktop);
    d.to || d.from
}

#[cfg(any(feature = "desktop", test))]
#[derive(Clone, Copy, Deserialize, serde::Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
enum Direction {
    ToRemote,
    FromRemote,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Evidence {
    revision: u32,
    to: Status,
    from: Status,
    attempt: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Snapshot {
    epoch: u32,
    revision: u32,
    file_clipboard_to_remote: Status,
    file_clipboard_from_remote: Status,
    offer_transport_ready: bool,
}

impl Evidence {
    fn parse(p: Value, grant: Sharing, epoch: u32, floor: u32) -> Option<Self> {
        p["fileClipboardToRemote"].as_str()?;
        p["fileClipboardFromRemote"].as_str()?;
        let s = serde_json::from_value::<Snapshot>(p).ok()?;
        if s.epoch != epoch || s.revision < floor {
            return None;
        }
        let to = if grant.file_to_remote {
            s.file_clipboard_to_remote
        } else {
            Status::Unknown
        };
        let from = if grant.file_from_remote {
            s.file_clipboard_from_remote
        } else {
            Status::Unknown
        };
        if (to == Status::Allowed && !s.offer_transport_ready)
            || (s.revision == 0 && (to == Status::Allowed || from == Status::Allowed))
        {
            return None;
        }
        Some(Self {
            revision: s.revision,
            to,
            from,
            attempt: grant.file_to_remote
                && s.revision > 0
                && s.offer_transport_ready
                && to == Status::Unknown,
        })
    }

    #[cfg(any(feature = "desktop", test))]
    fn permits(self, direction: Direction) -> bool {
        self.revision > 0
            && match direction {
                Direction::ToRemote => self.to == Status::Allowed || self.attempt,
                Direction::FromRemote => self.from == Status::Allowed,
            }
    }

    fn append(self, p: &mut Value) {
        p["fileClipboardToRemote"] = json!(self.to);
        p["fileClipboardFromRemote"] = json!(self.from);
        p["fileClipboardCanAttemptToRemote"] = self.attempt.into();
    }
}

#[derive(Default)]
pub(super) struct Link {
    epoch: u32,
    media_version: u32,
    evidence: Evidence,
    retired_socket: Option<String>,
    // Coalesced reset and at most one already transmitted offer to cancel.
    // A replacement cannot pass the cancel in the private writer.
    barrier: Option<Value>,
    outgoing: Option<Value>,
    #[cfg(all(
        feature = "desktop",
        any(target_os = "macos", target_os = "linux", test)
    ))]
    dispatch: worker::Dispatch,
    #[cfg(all(windows, feature = "desktop"))]
    sequence: Option<u32>,
    wake: Arc<Notify>,
    notices: Arc<Notify>,
    dirty: bool,
    ended: VecDeque<Value>,
    ended_owner: Option<(String, u64)>,
    // The WS envelope stays unchanged. Its random request IDs bind queued
    // notices to this lease, even across a same-socket, same-value lease change.
    queued: std::sync::Mutex<VecDeque<String>>,
    #[cfg(feature = "desktop")]
    owner: Option<super::save::Window>,
    #[cfg(feature = "desktop")]
    active: Option<desktop::Active>,
    #[cfg(feature = "desktop")]
    issued: u32,
}

impl Link {
    pub(super) fn remember_notice(&self, event: &Value) {
        let Some(id) = event["requestId"].as_str() else {
            return;
        };
        let mut queued = self.queued.lock().unwrap();
        // One 16-slot output FIFO plus the in-progress send.
        if queued.len() >= 17 {
            queued.pop_front();
        }
        queued.push_back(id.to_owned());
    }
    pub(super) fn notice_current(&self, event: &Value) -> bool {
        event["requestId"]
            .as_str()
            .is_some_and(|id| self.queued.lock().unwrap().iter().any(|s| s == id))
    }

    fn changed(&mut self) {
        self.dirty = true;
        self.notices.notify_one();
    }

    fn invalidate(&mut self, reason: &str, cancel: bool) {
        self.outgoing = None;
        #[cfg(all(
            feature = "desktop",
            any(target_os = "macos", target_os = "linux", test)
        ))]
        {
            self.dispatch = worker::Dispatch::default();
        }
        #[cfg(all(windows, feature = "desktop"))]
        {
            self.sequence = None;
        }
        #[cfg(not(feature = "desktop"))]
        let _ = (reason, cancel);
        #[cfg(feature = "desktop")]
        if let Some(a) = self.active.take() {
            if reason == "failed" {
                a.trace_failure(cancel);
            }
            if cancel && a.sent {
                self.barrier = Some(json!({"type":"fileClipboardCancel",
                    "payload":{"epoch":self.epoch,"offerId":a.id}}));
                self.wake.notify_one();
            }
            // Unsent terminal events are fenced to this control lease.
            let origin = (a.socket, a.generation);
            if self.ended_owner.as_ref() != Some(&origin) {
                self.ended.clear();
                self.ended_owner = Some(origin);
            }
            if self.ended.len() < 8 {
                self.ended
                    .push_back(json!({"offerId":a.id,"reason":reason}));
                self.notices.notify_one();
            }
        }
    }

    fn update(&mut self, p: Value, grant: Sharing) {
        if p["epoch"]
            .as_u64()
            .is_some_and(|v| v != u64::from(self.epoch))
            || p["revision"]
                .as_u64()
                .is_some_and(|v| v > 0 && v < u64::from(self.evidence.revision))
        {
            return;
        }
        // A malformed current packet (including isolated transport=true)
        // invalidates permission, without rolling the revision floor back.
        let mut next =
            Evidence::parse(p, grant, self.epoch, self.evidence.revision).unwrap_or(Evidence {
                revision: self.evidence.revision,
                ..Default::default()
            });
        // The helper advances revision on a new channel / owner. A delayed
        // transport-only observation cannot undo a denial on this revision.
        if next.revision == self.evidence.revision {
            if self.evidence.to == Status::Denied {
                next.to = Status::Denied;
                next.attempt = false;
            }
            if self.evidence.from == Status::Denied {
                next.from = Status::Denied;
            }
        }
        if self.evidence == next {
            return;
        }
        #[cfg(feature = "desktop")]
        if self.active.as_ref().is_some_and(|a| {
            next.revision != self.evidence.revision
                || !next.permits(a.direction)
                || (a.direction == Direction::ToRemote
                    && self.evidence.to == Status::Allowed
                    && next.attempt)
        }) {
            self.invalidate("changed", true);
        }
        self.evidence = next;
        self.changed();
    }

    fn next(&mut self) -> Option<Value> {
        if self.barrier.is_some() {
            if self.outgoing.is_some() {
                self.wake.notify_one();
            }
            return self.barrier.take();
        }
        #[cfg(feature = "desktop")]
        if self.outgoing.is_some() {
            let a = self.active.as_mut()?;
            if Instant::now() >= a.deadline() {
                self.invalidate("expired", true);
                return self.barrier.take();
            }
            #[cfg(any(target_os = "macos", target_os = "linux", test))]
            match self.dispatch {
                worker::Dispatch::Checking => return None,
                worker::Dispatch::Checked(t) if t.elapsed() < worker::FRESH => {
                    self.dispatch = worker::Dispatch::Direct;
                }
                worker::Dispatch::Queued(t) | worker::Dispatch::Checked(t) => {
                    // Version checks can require an OS round trip. Ask the
                    // owning worker once and let the control pump continue.
                    self.dispatch = worker::Dispatch::Checking;
                    let sources = t.elapsed() >= worker::FRESH;
                    if a.tx.try_send(worker::Message::Recheck { sources }).is_err() {
                        self.invalidate("failed", true);
                        return self.barrier.take();
                    }
                    return None;
                }
                worker::Dispatch::Direct => {}
            }
            a.sent = true;
            a.dispatched(self.outgoing.as_ref()?);
        }
        self.outgoing.take()
    }
}

// The existing supervisor remains the only writer. Control/frame traffic
// has priority over descriptors and data. Revocation barriers never wait
// behind a backlog of file data.
pub(super) struct Writer<'a> {
    session: &'a Session,
    control: &'a mut crate::service::rdp::commands::Receiver,
    wake: Arc<Notify>,
    #[cfg(feature = "desktop")]
    directory: Option<Arc<Notify>>,
}

impl<'a> Writer<'a> {
    pub(super) fn new(
        session: &'a Session,
        control: &'a mut crate::service::rdp::commands::Receiver,
    ) -> Self {
        let state = session.lock();
        Self {
            session,
            control,
            wake: state.clips.wake.clone(),
            #[cfg(feature = "desktop")]
            directory: state.mapping.wake(),
        }
    }

    pub(super) async fn recv(&mut self) -> Option<Value> {
        #[cfg(feature = "desktop")]
        if let Some(directory) = self.directory.clone() {
            loop {
                tokio::select! {
                    biased;
                    packet=self.control_or_clipboard()=>return packet,
                    _=directory.notified()=>{
                        if let Some(packet)=self.session.lock().mapping.take(){return Some(packet)}
                    }
                }
            }
        }
        self.control_or_clipboard().await
    }

    async fn control_or_clipboard(&mut self) -> Option<Value> {
        if !self.session.sharing.clips() {
            return self.control.recv().await;
        }
        loop {
            if let Some(barrier) = self.session.lock().clips.barrier.take() {
                self.wake.notify_one();
                return Some(barrier);
            }
            tokio::select! {
                biased;
                command = self.control.recv() => return command,
                _ = self.wake.notified() => {
                    // The system version may have changed during control
                    // backpressure. Never open the clipboard on this pump.
                    #[cfg(all(windows,feature="desktop"))]
                    let pending = self.session.lock().clips.sequence;
                    #[cfg(all(windows,feature="desktop"))]
                    let version = pending.and_then(|_| windows::sequence().ok());
                    let mut state = self.session.lock();
                    #[cfg(all(windows,feature="desktop"))]
                    if state.clips.outgoing.is_some() && state.clips.sequence.is_some() {
                        if pending != state.clips.sequence {
                            self.wake.notify_one();
                            continue;
                        }
                        if version != pending {
                            state.clips.invalidate("changed",true);
                        }
                    }
                    if state.clips.barrier.is_some() || self.session.files_current(&state) {
                        if let Some(packet) = state.clips.next() {return Some(packet);}
                    }
                }
            }
        }
    }
}

impl Session {
    pub(super) fn files_ready(&self, state: &mut State, p: &Value) -> io::Result<()> {
        if !self.sharing.clips() {
            return Ok(());
        }
        if p["fileClipboardVersion"].as_u64() != Some(1)
            || p["fileClipboardToRemote"].as_bool() != Some(self.sharing.file_to_remote)
            || p["fileClipboardFromRemote"].as_bool() != Some(self.sharing.file_from_remote)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let media_version = p["fileClipboardMediaVersion"].as_u64().unwrap_or(0);
        if media_version != 0 && media_version != 2 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        state.clips.media_version = media_version as u32;
        if state.clips.epoch == 0 {
            state.clips.epoch = 1;
            state.clips.changed();
        } else {
            self.reset_files(state);
        }
        Ok(())
    }

    pub(super) fn reset_files(&self, state: &mut State) {
        let link = &mut state.clips;
        if link.epoch == 0 {
            return;
        }
        link.invalidate("changed", false);
        // The retiring socket can still consume its own terminal events.
        // Never replay them to a new owner or forward stale capability grants.
        link.queued.get_mut().unwrap().clear();
        link.evidence = Default::default();
        #[cfg(feature = "desktop")]
        {
            link.owner = None;
        }
        let Some(epoch) = link.epoch.checked_add(1) else {
            self.stop.send_replace(true);
            return;
        };
        link.epoch = epoch;
        link.barrier = Some(json!({"type":"fileClipboardReset","payload":{"epoch":epoch}}));
        link.wake.notify_one();
        link.changed();
        self.flush_ended(state);
    }

    // Only the original socket can receive an end, even if a different
    // controller attaches before the writer has drained its FIFO.
    fn flush_ended(&self, state: &mut State) {
        let view = state.view.as_ref().filter(|v| {
            state
                .clips
                .ended_owner
                .as_ref()
                .is_some_and(|(key, g)| v.key == *key && *g == state.authority.generation)
        });
        let Some(view) = view else {
            state.clips.ended.clear();
            state.clips.ended_owner = None;
            return;
        };
        while let Some(p) = state.clips.ended.front() {
            if !self.notify(state, view, "fileClipboardEnded", p.clone()) {
                return;
            }
            state.clips.ended.pop_front();
        }
        state.clips.ended_owner = None;
    }

    fn direct(&self, state: &State) -> bool {
        self.sharing.clips()
            && state.clips.epoch > 0
            && files::enabled()
            && !state.closed
            && !state.revoked
            && !*self.stop.borrow()
            && !state.moving()
            && state.started
            && state.size.is_some()
            && state.detached.is_none()
            && state.certificate.is_none()
            && state.view.as_ref().is_some_and(|v| {
                !v.tx.is_closed() && state.clips.retired_socket.as_ref() != Some(&v.key)
            })
    }

    pub(super) fn files_current(&self, state: &State) -> bool {
        #[cfg(feature = "desktop")]
        return self.direct(state)
            && state
                .clips
                .owner
                .as_ref()
                .is_some_and(|w| super::save::owner(state, w, state.authority.generation).is_ok());
        #[cfg(not(feature = "desktop"))]
        {
            let _ = state;
            false
        }
    }

    pub(super) fn owner_caps(&self, state: &State) -> Value {
        let mut p = state
            .capabilities
            .unwrap_or_default()
            .payload(self.sharing.for_view(state.guest));
        if self.files_current(state) {
            state.clips.evidence.append(&mut p);
        }
        p
    }

    pub(super) fn receive_files(&self, kind: &str, p: Value) {
        let mut state = self.lock();
        if !self.direct(&state) {
            return;
        }
        if kind == "fileClipboardState" {
            state.clips.update(p, self.sharing);
        } else if self.files_current(&state) {
            #[cfg(feature = "desktop")]
            state.clips.route(kind, p);
        }
    }

    pub(super) async fn file_notices(&self) {
        if !self.sharing.clips() {
            return std::future::pending().await;
        }
        let signal = self.lock().clips.notices.clone();
        loop {
            #[cfg(feature = "desktop")]
            {
                let deadline = self.lock().clips.active.as_ref().map(|a| a.deadline());
                if let Some(until) = deadline {
                    tokio::select! {
                        _=signal.notified()=>{},
                        _=tokio::time::sleep_until(until.into())=>{},
                    }
                } else {
                    signal.notified().await;
                }
            }
            #[cfg(not(feature = "desktop"))]
            signal.notified().await;
            #[cfg(feature = "desktop")]
            desktop::bind(self).await;
            loop {
                let retry = {
                    let mut state = self.lock();
                    #[cfg(feature = "desktop")]
                    if state
                        .clips
                        .active
                        .as_ref()
                        .is_some_and(|a| a.deadline() <= Instant::now())
                    {
                        state.clips.invalidate("expired", true);
                    }
                    self.flush_ended(&mut state);
                    let current = self.files_current(&state);
                    if let Some(view) = &state.view {
                        if current
                            && state.clips.dirty
                            && view.tx.capacity() + 1 >= view.tx.max_capacity()
                            && self.notify(&state, view, "capabilities", self.owner_caps(&state))
                        {
                            state.clips.dirty = false;
                        }
                    }
                    (current && state.clips.dirty) || !state.clips.ended.is_empty()
                };
                if !retry {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}
