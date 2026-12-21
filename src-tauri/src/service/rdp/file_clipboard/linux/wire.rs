use super::{
    bounded,
    display::{peer, Site},
    formats::{self, Copies},
    newer, Direction, Duration, Instant, Lease, PathBuf, Phase, Result, Version, CHANGED, FAILED,
};
use std::{
    collections::{HashSet, VecDeque},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{mpsc, Arc, Mutex},
};
use x11rb::{
    connection::Connection,
    protocol::{
        xfixes,
        xproto::{
            AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Property,
            PropertyNotifyEvent, SelectionNotifyEvent, SelectionRequestEvent, WindowClass,
            SELECTION_NOTIFY_EVENT, SELECTION_REQUEST_EVENT,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, NONE,
};

const ROUND: Duration = Duration::from_secs(2);
const MAX_EVENTS: usize = 256;
const MAX_PENDING: usize = 32;
const MAX_REQUESTS: u32 = 4096;
static CONNECTING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

fn x<T, E>(v: std::result::Result<T, E>) -> Result<T> {
    v.map_err(|_| FAILED)
}

// An unresponsive X server must not hold an offer indefinitely. Only shut
// down this dedicated socket. Never close an fd borrowed from GTK or signal
// another selection owner. The worker permit bounds the number of watches.
struct Client {
    conn: RustConnection,
    deadline: Arc<Mutex<Instant>>,
    _stop: mpsc::Sender<()>,
}
impl Client {
    fn connect(site: &Site, lease: Option<Lease>) -> Result<Self> {
        let until = Instant::now() + ROUND;
        // Explicit local transport. Never use connect(None) or host fallback.
        let name = format!("unix/{}", site.name);
        // The socket isn't accessible for shutdown during X11 setup.
        // Cap outstanding handshakes separately. A late connection cannot
        // select, claim or inspect the clipboard. The handshake thread may
        // survive a stuck server but drops any late connection immediately.
        let permit = CONNECTING.try_acquire().map_err(|_| FAILED)?;
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("rdp-x11-connect".into())
            .spawn(move || {
                let _permit = permit;
                let _ = tx.try_send(x(RustConnection::connect(Some(name.as_str()))));
            })
            .map_err(|_| FAILED)?;
        let (conn, index) = rx
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .map_err(|_| "expired")??;
        bounded(until)?;
        let fd = conn.stream().as_raw_fd();
        if peer(fd) != Some(site.peer)
            || index != site.screen
            || conn.setup().roots.get(index).map(|s| s.root) != Some(site.root)
        {
            return Err(FAILED);
        }
        let deadline = Arc::new(Mutex::new(until));
        let expires = deadline.clone();
        let (stop, rx) = mpsc::channel();
        // SAFETY: the watchdog owns the duplicate until exit, so numeric
        // fd reuse on a later offer cannot affect a different connection.
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        if copy < 0 {
            return Err(FAILED);
        }
        let copy = unsafe { OwnedFd::from_raw_fd(copy) };
        std::thread::Builder::new()
            .name("rdp-x11-deadline".into())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_millis(100))
                {
                    if Instant::now() >= *expires.lock().unwrap()
                        || lease.as_ref().is_some_and(|l| l.live().is_err())
                    {
                        unsafe {
                            libc::shutdown(copy.as_raw_fd(), libc::SHUT_RDWR);
                        }
                        return;
                    }
                }
            })
            .map_err(|_| FAILED)?;
        Ok(Self {
            conn,
            deadline,
            _stop: stop,
        })
    }
    fn version(&self) -> Result<u32> {
        if x(x(self.conn.query_extension(b"XWAYLAND"))?.reply())?.present {
            return Err(FAILED);
        }
        let reply = x(x(xfixes::query_version(&self.conn, 5, 0))?.reply())?;
        if reply.major_version < 1 || reply.major_version > 5 {
            return Err(FAILED);
        }
        Ok(reply.major_version)
    }
    fn renew(&self) -> Result<()> {
        let mut until = self.deadline.lock().unwrap();
        bounded(*until)?;
        *until = Instant::now() + Duration::from_secs(10);
        Ok(())
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        // Closing the connection destroys its sole private window. No
        // SetSelectionOwner(None), CLIPBOARD_MANAGER, or SAVE_TARGETS.
        unsafe {
            libc::shutdown(self.conn.stream().as_raw_fd(), libc::SHUT_RDWR);
        }
    }
}

pub(super) fn probe(site: &Site) -> Result<u32> {
    Client::connect(site, None)?.version()
}

#[derive(Clone, Copy)]
pub(super) struct Atoms {
    pub(super) clipboard: u32,
    pub(super) targets: u32,
    pub(super) stamp: u32,
    pub(super) uri: u32,
    pub(super) gnome: u32,
    pub(super) kde: u32,
    pub(super) cut: u32,
    pub(super) marker: u32,
    pub(super) clock: u32,
    pub(super) result: u32,
}
impl Atoms {
    fn load(c: &RustConnection) -> Result<Self> {
        let atom = |s: &[u8]| -> Result<u32> { Ok(x(x(c.intern_atom(false, s))?.reply())?.atom) };
        Ok(Self {
            clipboard: atom(b"CLIPBOARD")?,
            targets: atom(b"TARGETS")?,
            stamp: atom(b"TIMESTAMP")?,
            uri: atom(b"text/uri-list")?,
            gnome: atom(b"x-special/gnome-copied-files")?,
            kde: atom(b"application/x-kde4-urilist")?,
            cut: atom(b"application/x-kde-cutselection")?,
            marker: atom(b"application/x-ashell-rdp-files-v1")?,
            clock: atom(b"_ASHELL_RDP_CLOCK")?,
            result: atom(b"_ASHELL_RDP_FILES")?,
        })
    }

    pub(super) fn targets(self) -> [u32; 7] {
        [
            self.targets,
            self.stamp,
            self.uri,
            self.gnome,
            self.kde,
            self.cut,
            self.marker,
        ]
    }
    pub(super) fn property(self, v: &Version, e: &SelectionRequestEvent) -> u32 {
        if e.response_type != SELECTION_REQUEST_EVENT
            || e.selection != self.clipboard
            || !v.request(e.owner, e.time)
            || !self.targets().contains(&e.target)
        {
            return NONE;
        }
        if e.property == NONE {
            e.target
        } else {
            e.property
        }
    }
    pub(super) fn valid_reply(
        self,
        e: &SelectionNotifyEvent,
        win: u32,
        target: u32,
        time: u32,
    ) -> bool {
        e.response_type & 0x7f == SELECTION_NOTIFY_EVENT
            && e.requestor == win
            && e.selection == self.clipboard
            && e.target == target
            && e.time == time
            && e.property == self.result
    }
    pub(super) fn lists(self, targets: &[u32]) -> Result<HashSet<u32>> {
        let types: HashSet<_> = targets.iter().copied().collect();
        if targets.is_empty()
            || targets.len() > formats::COUNT
            || types.len() != targets.len()
            || types.contains(&NONE)
            || types.contains(&self.marker)
        {
            return Err(FAILED);
        }
        Ok(types)
    }
}

// Never reuse a previous property's bytes on a late or premature notify.
// The server must report exactly one change for this conversion before
// the owner sends SelectionNotify. GetProperty(delete=true) consumes it.
#[derive(Default)]
pub(super) struct Conversion(bool);
impl Conversion {
    pub(super) fn written(
        &mut self,
        e: &PropertyNotifyEvent,
        window: u32,
        atom: u32,
        time: u32,
    ) -> Result<()> {
        if self.0
            || e.response_type & 0x80 != 0
            || e.window != window
            || e.atom != atom
            || e.state != Property::NEW_VALUE
            || (e.time != time && !newer(e.time, time))
        {
            return Err(CHANGED);
        }
        self.0 = true;
        Ok(())
    }

    pub(super) fn consume(self) -> Result<()> {
        self.0.then_some(()).ok_or(CHANGED)
    }
}

pub(super) fn complete(
    format: u8,
    actual: u32,
    expected: u32,
    remaining: u32,
    len: usize,
    limit: usize,
) -> Result<()> {
    if format == 0 || actual != expected || remaining != 0 || len == 0 || len > limit {
        return Err(FAILED);
    }
    Ok(())
}

pub(super) struct Wire {
    client: Client,
    root: u32,
    lease: Lease,
    a: Atoms,
    v: Version,
    last_time: u32,
    reviewed: Option<(Vec<PathBuf>, Option<u32>)>,
    copies: Option<Copies>,
    pending: VecDeque<SelectionRequestEvent>,
    served: u32,
}

impl Wire {
    pub(super) fn open(site: &Site, lease: Lease) -> Result<Self> {
        let client = Client::connect(site, Some(lease.clone()))?;
        client.version()?;
        let c = &client.conn;
        let a = Atoms::load(c)?;
        let window = x(c.generate_id())?;
        x(x(c.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            site.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::COPY_FROM_PARENT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        ))?
        .check())?;
        lease.live()?;
        // SetSelectionOwner, owner window destroyed, owner client gone.
        x(x(xfixes::select_selection_input(
            c,
            window,
            a.clipboard,
            xfixes::SelectionEventMask::from(7u32),
        ))?
        .check())?;
        let owner = x(x(c.get_selection_owner(a.clipboard))?.reply())?.owner;
        if owner == window {
            return Err(CHANGED);
        }
        let mut wire = Self {
            client,
            root: site.root,
            lease,
            a,
            v: Version {
                owner,
                window,
                time: 0,
                phase: Phase::Snapshot,
            },
            last_time: 0,
            reviewed: None,
            copies: None,
            pending: VecDeque::new(),
            served: 0,
        };
        let until = Instant::now() + ROUND;
        let time = wire.tick(until)?;
        wire.v.time = time;
        // Advance beyond the claim millisecond before exposing the review.
        // SetSelectionOwner will reject a claim older than a later copy.
        wire.tick(until)?;
        wire.check()?;
        Ok(wire)
    }

    fn observe(&mut self, event: Event) -> Result<()> {
        match event {
            Event::XfixesSelectionNotify(e)
                if e.window == self.v.window
                    && e.selection == self.a.clipboard
                    && e.response_type & 0x80 == 0 =>
            {
                self.v.observed(e.owner, e.selection_timestamp)
            }
            Event::SelectionRequest(e)
                if e.response_type == SELECTION_REQUEST_EVENT
                    && e.owner == self.v.window
                    && e.selection == self.a.clipboard
                    && e.requestor != NONE
                    && e.requestor != self.v.window
                    && e.requestor != self.root
                    && self.v.phase == Phase::Owned
                    && self.pending.len() < MAX_PENDING =>
            {
                self.pending.push_back(e);
                Ok(())
            }
            Event::PropertyNotify(e)
                if e.window == self.v.window
                    && e.atom == self.a.result
                    && e.state == Property::DELETE
                    && e.response_type & 0x80 == 0 =>
            {
                Ok(())
            }
            // Also stop on SelectionClear, X errors, duplicate/late replies
            // and synthetic owner or property events.
            _ => Err(CHANGED),
        }
    }

    pub(super) fn check(&mut self) -> Result<()> {
        self.lease.live()?;
        self.client.renew()?;
        // A round trip places all preceding XFixes events in this client's
        // queue. Polling alone cannot establish that ownership is unchanged.
        let owner = x(x(self.client.conn.get_selection_owner(self.a.clipboard))?.reply())?.owner;
        for _ in 0..MAX_EVENTS {
            match x(self.client.conn.poll_for_event())? {
                Some(event) => self.observe(event)?,
                None => {
                    self.v.matches(owner)?;
                    return self.lease.live();
                }
            }
        }
        Err(FAILED)
    }

    fn event(&self, until: Instant) -> Result<Event> {
        loop {
            self.lease.live()?;
            bounded(until)?;
            if let Some(e) = x(self.client.conn.poll_for_event())? {
                return Ok(e);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn tick(&mut self, until: Instant) -> Result<u32> {
        for _ in 0..MAX_EVENTS {
            self.lease.live()?;
            bounded(until)?;
            x(self.client.conn.change_property8(
                PropMode::REPLACE,
                self.v.window,
                self.a.clock,
                AtomEnum::INTEGER,
                &[1],
            ))?;
            x(self.client.conn.flush())?;
            let mut t = None;
            for _ in 0..MAX_EVENTS {
                match self.event(until)? {
                    Event::PropertyNotify(e)
                        if e.window == self.v.window
                            && e.atom == self.a.clock
                            && e.state == Property::NEW_VALUE
                            && e.response_type & 0x80 == 0 =>
                    {
                        t = Some(e.time);
                        break;
                    }
                    e => self.observe(e)?,
                }
            }
            let t = t.ok_or(FAILED)?;
            if t != 0 && (self.last_time == 0 || newer(t, self.last_time)) {
                self.last_time = t;
                return Ok(t);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(FAILED)
    }

    // Conversions are strictly serial. INCR, truncated replies, wrong type,
    // a missing target and additional bytes all fail the entire selection.
    fn get(&mut self, target: u32, until: Instant) -> Result<Vec<u8>> {
        self.check()?;
        let time = self.tick(until)?;
        let win = self.v.window;
        let a = self.a;
        self.lease.live()?;
        x(self
            .client
            .conn
            .convert_selection(win, a.clipboard, target, a.result, time))?;
        x(self.client.conn.flush())?;
        let mut conversion = Conversion::default();
        for _ in 0..MAX_EVENTS {
            match self.event(until)? {
                Event::PropertyNotify(e) => conversion.written(&e, win, a.result, time)?,
                Event::SelectionNotify(e) => {
                    conversion.consume()?;
                    if !a.valid_reply(&e, win, target, time) {
                        return Err(CHANGED);
                    }
                    let (expected, format, limit) = if target == a.targets {
                        (u32::from(AtomEnum::ATOM), 32, formats::COUNT * 4)
                    } else if target == a.stamp {
                        (u32::from(AtomEnum::INTEGER), 32, 4)
                    } else {
                        (target, 8, formats::MAX)
                    };
                    let r = x(x(self.client.conn.get_property(
                        true,
                        win,
                        a.result,
                        expected,
                        0,
                        (limit / 4) as u32,
                    ))?
                    .reply())?;
                    complete(
                        r.format,
                        r.type_,
                        expected,
                        r.bytes_after,
                        r.value.len(),
                        limit,
                    )?;
                    if r.format != format
                        || r.value.len() != r.value_len as usize * (format as usize / 8)
                    {
                        return Err(FAILED);
                    }
                    self.check()?;
                    bounded(until)?;
                    return Ok(r.value);
                }
                e => self.observe(e)?,
            }
        }
        Err(FAILED)
    }

    pub(super) fn selection(&mut self, verify: bool) -> Result<Option<Vec<PathBuf>>> {
        if self.lease.direction != Direction::ToRemote
            || self.v.phase != Phase::Snapshot
            || self.reviewed.is_some() != verify
        {
            return Err(CHANGED);
        }
        self.check()?;
        if self.v.owner == NONE {
            return if verify { Err(CHANGED) } else { Ok(None) };
        }
        let until = Instant::now() + ROUND;
        let a = self.a;
        let targets = self
            .get(a.targets, until)?
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_ne_bytes)
            .collect::<Vec<_>>();
        let types = a.lists(&targets)?;
        if ![a.gnome, a.uri, a.kde].iter().any(|t| types.contains(t)) {
            return if verify { Err(CHANGED) } else { Ok(None) };
        }
        let stamp = if types.contains(&a.stamp) {
            let t = u32::from_ne_bytes(self.get(a.stamp, until)?.try_into().map_err(|_| FAILED)?);
            if t == 0 || newer(t, self.v.time) {
                return Err(CHANGED);
            }
            Some(t)
        } else {
            None
        };
        let cut = if types.contains(&a.cut) {
            Some(self.get(a.cut, until)?)
        } else {
            None
        };
        if cut.as_deref().is_some_and(|v| v != b"0") {
            return Err(FAILED);
        }
        let mut lists = Vec::new();
        for target in [a.gnome, a.uri, a.kde] {
            if types.contains(&target) {
                lists.push(formats::parse(
                    &self.get(target, until)?,
                    target == a.gnome,
                )?);
            }
        }
        let result = formats::combine(lists, cut.as_deref())?;
        if let Some(paths) = result.as_ref() {
            if let Some((old, version)) = &self.reviewed {
                if old != paths || *version != stamp {
                    return Err(CHANGED);
                }
            } else {
                self.reviewed = Some((paths.clone(), stamp));
            }
        }
        self.check()?;
        Ok(result)
    }

    pub(super) fn inbound(&self) -> Result<()> {
        if self.lease.direction != Direction::FromRemote
            || self.v.phase != Phase::Snapshot
            || self.copies.is_some()
        {
            return Err(CHANGED);
        }
        self.lease.live()
    }

    pub(super) fn publish(
        &mut self,
        files: &[PathBuf],
        guard: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        self.inbound()?;
        let copies = Copies::new(files)?;
        let limit = self.client.conn.setup().maximum_request_length as usize * 4;
        if copies.uris.len().max(copies.gnome.len()) + 32 > limit {
            return Err(FAILED);
        }
        self.check()?;
        let time = self.v.claim(guard)?;
        self.lease.live()?;
        // No CurrentTime, fresh replacement timestamp, server grab or retry.
        // Success requires our exact XFixes notification AND GetSelectionOwner.
        x(x(self
            .client
            .conn
            .set_selection_owner(self.v.window, self.a.clipboard, time))?
        .check())?;
        self.check()?;
        guard()?;
        self.copies = Some(copies);
        Ok(())
    }

    pub(super) fn serve(&mut self, verify: &dyn Fn() -> Result<()>) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        if self.copies.is_none() || self.lease.direction != Direction::FromRemote {
            return Err(CHANGED);
        }
        let until = Instant::now() + ROUND;
        for _ in 0..MAX_PENDING {
            let Some(e) = self.pending.pop_front() else {
                break;
            };
            if self.served >= MAX_REQUESTS {
                return Err(FAILED);
            }
            self.served += 1;
            verify()?;
            self.check()?;
            bounded(until)?;
            self.answer(e)?;
        }
        self.check()
    }

    fn answer(&self, e: SelectionRequestEvent) -> Result<()> {
        self.lease.live()?;
        let c = &self.client.conn;
        let a = self.a;
        let data = self.copies.as_ref().ok_or(FAILED)?;
        let property = a.property(&self.v, &e);
        // Unsupported conversions receive only SelectionNotify(None).
        if property != NONE && e.target == a.targets {
            x(c.change_property32(
                PropMode::REPLACE,
                e.requestor,
                property,
                AtomEnum::ATOM,
                &a.targets(),
            ))?;
        } else if property != NONE && e.target == a.stamp {
            x(c.change_property32(
                PropMode::REPLACE,
                e.requestor,
                property,
                AtomEnum::INTEGER,
                &[self.v.time],
            ))?;
        } else if property != NONE {
            let bytes: &[u8] = if e.target == a.marker {
                b"1"
            } else if e.target == a.cut {
                b"0"
            } else if e.target == a.gnome {
                &data.gnome
            } else if e.target == a.uri || e.target == a.kde {
                &data.uris
            } else {
                return Err(FAILED);
            };
            x(c.change_property8(PropMode::REPLACE, e.requestor, property, e.target, bytes))?;
        }
        self.lease.live()?;
        x(c.send_event(
            false,
            e.requestor,
            EventMask::NO_EVENT,
            SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: e.sequence,
                time: e.time,
                requestor: e.requestor,
                selection: e.selection,
                target: e.target,
                property,
            },
        ))?;
        x(c.flush())
    }
}
