//! One serialized renderer per pane. The async owner can retire a stalled
//! worker without dropping its layer out from under nextDrawable or poll().
use super::super::super::shared::UnixFrames;
use super::super::{
    cursor::{self, Draw},
    Frame, Session, State,
};
use super::{
    host::{open, ui, Canvas, Lease, LIMIT},
    platform, Placement, Recovery, Route,
};
use rdp_renderer::Tile;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Weak,
    },
    time::{Duration, Instant},
};
use tauri::WebviewWindow;
use tokio::{sync::watch, time::timeout};

#[derive(Clone)]
pub(super) struct Worker {
    pub win: WebviewWindow,
    pub session: Weak<Session>,
    pub route: Route,
    pub id: u64,
    pub place: Placement,
}

enum Job {
    Frame(Frame),
    Cursor(u64, Draw),
    Health,
}

impl Worker {
    fn bound(&self, state: &State, token: u64) -> bool {
        self.route.bound(state, self.id)
            && state.shared.active()
            && state.unix_pane.as_ref().is_some_and(|p| {
                p.token == token && p.place == self.place && p.revision == state.revision
            })
    }

    fn current(&self, token: u64) -> bool {
        self.session.upgrade().is_some_and(|s| {
            let state = s.lock();
            self.bound(&state, token) && !*s.stop.borrow()
        })
    }

    async fn visible(&self, token: u64, job: &Job) -> bool {
        let worker = self.clone();
        #[cfg(target_os = "linux")]
        let full = match job {
            Job::Frame(f) if f.full => Some((f.epoch, f.seq)),
            _ => None,
        };
        #[cfg(target_os = "macos")]
        let _ = job;
        ui(&self.win, move |target| {
            if target.key != worker.route.key
                || !target.valid(token, worker.place)
                || !worker.current(token)
            {
                return None;
            }
            #[cfg(target_os = "linux")]
            if let Some((epoch, seq)) = full {
                let session = worker.session.upgrade()?;
                {
                    let state = session.lock();
                    if !worker.bound(&state, token)
                        || state.flow.epoch() != Some(epoch)
                        || !state.flow.pending(seq)
                    {
                        return Some(());
                    }
                }
                if !target.prepare_full(token, worker.place) {
                    return None;
                }
            }
            Some(())
        })
        .await
        .is_some()
    }

    fn submit(
        &self,
        screen: &mut rdp_renderer::Screen,
        token: u64,
        job: Job,
        live: &AtomicBool,
    ) -> Option<bool> {
        let key = self.route.key;
        let fence = match job {
            Job::Health => {
                screen.check().ok()?;
                return Some(true);
            }
            Job::Frame(frame) => {
                let h = frame.header();
                let tiles = frame
                    .parts
                    .into_iter()
                    .map(|p| Tile::decode(p.x, p.y, p.width, p.height, p.codec, p.data))
                    .collect::<rdp_renderer::Result<Vec<_>>>()
                    .ok()?;
                {
                    let session = self.session.upgrade()?;
                    let mut state = session.lock();
                    if *session.stop.borrow()
                        || !live.load(Ordering::Acquire)
                        || !self.bound(&state, token)
                        || state.flow.epoch() != Some(h.epoch)
                        || !state.flow.pending(h.seq)
                    {
                        return Some(false);
                    }
                    state.flow.start_draw(h.seq);
                }
                Some(
                    screen
                        .present(h.epoch, h.seq, h.base, h.full, &tiles)
                        .ok()?,
                )
            }
            Job::Cursor(serial, draw) => {
                {
                    let session = self.session.upgrade()?;
                    let state = session.lock();
                    if *session.stop.borrow()
                        || !live.load(Ordering::Acquire)
                        || !self.bound(&state, token)
                        || (state.cursor_draw(key, self.id, serial).as_ref() != Some(&draw)
                            && !matches!((&draw,state.feedback_draw(key,self.id,serial)),(Draw::Present{epoch,..},Some(Draw::Present{epoch:current,..})) if *epoch==current))
                    {
                        return Some(false);
                    }
                }
                match draw {
                    Draw::Clear => screen.clear_cursor().ok()?,
                    Draw::Present { epoch, cursor } => {
                        Some(screen.cursor(epoch, cursor::sprite(cursor)).ok()?)
                    }
                }
            }
        };
        if let Some(fence) = fence {
            log::trace!(
                "RDP native {} upload={:?}",
                screen.backend_name(),
                fence.upload_time()
            );
            fence.wait().ok()?;
        }
        Some(true)
    }

    async fn rebuild(&self, old: u64, frames: &mut UnixFrames) -> Option<Canvas> {
        let session = self.session.upgrade()?;
        {
            let mut state = session.lock();
            if !self.bound(&state, old) || *session.stop.borrow() {
                return None;
            }
            // Invalidate any pending receipt, pointer, and input baseline
            // before waiting. The bounded queue can hold the new full frame.
            frames.discard_queued();
            session.refresh(&mut state).ok()?;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        let check = self.clone();
        let screen = open(
            &self.win,
            self.route.key,
            self.place,
            self.route.source,
            false,
            move || check.current(old),
        )
        .await?;
        let token = screen.token;
        let worker = self.clone();
        ui(&self.win, move |target| {
            if target.key != worker.route.key || !target.valid(token, worker.place) {
                return None;
            }
            let mut state = session.lock();
            if !worker.bound(&state, old) || *session.stop.borrow() {
                return None;
            }
            state.unix_pane = Some(Lease {
                token,
                place: worker.place,
                revision: state.revision,
            });
            Some(())
        })
        .await?;
        Some(screen)
    }

    // Completion is committed on the UI thread, after the fence, with a
    // fresh lookup of the live webview and its exact child. Never re-show a
    // previous epoch on an obsolete callback.
    async fn commit(
        &self,
        token: u64,
        backend: &'static str,
        mut frames: UnixFrames,
        frame: Option<Frame>,
        cursor: Option<(u64, u32)>,
    ) -> Option<UnixFrames> {
        let worker = self.clone();
        ui(&self.win, move |target| {
            let session = worker.session.upgrade()?;
            if target.key != worker.route.key || !target.valid(token, worker.place)
                || !worker.current(token) {
                return None;
            }
            if let Some(frame) = frame {
                {
                    let state = session.lock();
                    if state.flow.epoch() != Some(frame.epoch) || !state.flow.pending(frame.seq) {
                        return Some(frames);
                    }
                }
                if (frame.full && !target.show(token, worker.place))
                    || (!frame.full && !target.shown(token)) {
                    return None;
                }
                if !frames.complete_on(&frame, Some(backend)) {
                    platform::hide(token);
                    // A refresh can race the fence. Its successor is already
                    // queued, and must establish a new full baseline.
                    let state = session.lock();
                    if state.flow.epoch() == Some(frame.epoch) {
                        return None;
                    }
                }
            } else if let Some((serial, epoch)) = cursor {
                if !target.shown(token) {
                    // Refresh invalidates a pending overlay, even when the
                    // GPU finishes the old submission a moment later.
                    if session.lock().flow.epoch() != Some(epoch) {
                        return Some(frames);
                    }
                    return None;
                }
                if target.focused() {
                    session.cursor_completed(worker.route.key, worker.id, serial, epoch);
                } else {
                    let mut state = session.lock();
                    let draw = state.cursor_draw(worker.route.key, worker.id, serial);
                    if matches!(draw, Some(Draw::Present { cursor, .. }) if cursor.position.is_some()) {
                        state.blur_pointer(worker.route.key);
                    }
                }
            }
            Some(frames)
        }).await
    }

    pub(super) async fn run(
        self,
        mut screen: Canvas,
        mut frames: UnixFrames,
        mut changes: watch::Receiver<u64>,
    ) {
        let mut recovery = Recovery::default();
        let mut health = tokio::time::interval(Duration::from_secs(1));
        health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_frame = Instant::now();
        loop {
            let token = screen.token;
            let job = tokio::select! {
                frame = frames.next() => match frame {
                    Some(f) => Job::Frame(f),
                    None => break,
                },
                _ = health.tick() => Job::Health,
                change = changes.changed() => {
                    if change.is_err() { break; }
                    let serial = *changes.borrow_and_update();
                    let Some(s) = self.session.upgrade() else { break };
                    let draw = s.lock().cursor_draw(self.route.key, self.id, serial);
                    let Some(draw) = draw else { continue };
                    Job::Cursor(serial, draw)
                }
            };
            if !self.visible(token, &job).await {
                break;
            }
            let (frame, cursor) = match &job {
                Job::Frame(f) => (Some(f.clone()), None),
                Job::Cursor(serial, Draw::Present { epoch, .. }) => (None, Some((*serial, *epoch))),
                Job::Health => {
                    let Some(s) = self.session.upgrade() else {
                        break;
                    };
                    if !s.lock().flow.waiting_for_full() {
                        last_frame = Instant::now()
                    }
                    if last_frame.elapsed() > LIMIT + LIMIT {
                        break;
                    }
                    (None, None)
                }
                _ => (None, None),
            };
            let worker = self.clone();
            let live = screen.live.clone();
            match screen
                .execute(move |gpu| worker.submit(gpu, token, job, &live))
                .await
            {
                Some(false) => continue,
                Some(true) => {
                    if frame.is_some() {
                        last_frame = Instant::now()
                    }
                    if frame.is_some() || cursor.is_some() {
                        let Some(receipts) = self
                            .commit(token, screen.backend, frames, frame, cursor)
                            .await
                        else {
                            break;
                        };
                        frames = receipts;
                    }
                }
                None => {
                    let active = screen.live.load(Ordering::Acquire);
                    drop(screen);
                    if !active || !self.current(token) || !recovery.attempt(Instant::now()) {
                        break;
                    }
                    let Ok(Some(next)) = timeout(LIMIT, self.rebuild(token, &mut frames)).await
                    else {
                        break;
                    };
                    screen = next;
                    last_frame = Instant::now();
                }
            }
        }
        if let Some(s) = self.session.upgrade() {
            let mut state = s.lock();
            if state.bound(self.id) {
                s.fallback(&mut state, "unix_surface")
            }
        }
    }
}
