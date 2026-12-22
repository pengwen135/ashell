//! Each binding owns one latest-value wakeup. No frame or input queue is used.
//! Start with legacy Layout. Only after nativePresented.cursorVersion == 1
//! for this binding and epoch may a newer Layout opt in. Supply a pointer
//! in desktop pixels on enter/move and null on leave. The WebView keeps
//! its local cursor until a matching nativeCursor
//! completion with hideLocal=true. Invalidate it on leave, blur, fallback,
//! refresh, layout disable, socket loss or authority change.
use super::super::cursor::{Cursor, Shape};
use super::{Layout, Session, State, WindowKey};
use tokio::sync::watch;

pub(crate) struct Link {
    window: WindowKey,
    binding: u64,
    socket: String,
    view: String,
    generation: u64,
    // A completed full frame allows negotiation. Only a subsequent v1
    // layout enables composition. A pending STA callback cannot opt in.
    ready_epoch: Option<u32>,
    pointer_after: u64,
    enabled: bool,
    position: Option<(u32, u32)>,
    changed: watch::Sender<u64>,
    shown: Option<(u64, bool)>,
    feedback_after: u64,
}

impl Link {
    pub(crate) fn bind(state: &mut State) -> Option<watch::Receiver<u64>> {
        let binding = state.native.as_ref()?;
        let (changed, rx) = watch::channel(0);
        state.native_cursor = Some(Self {
            window: binding.window,
            binding: binding.id,
            socket: state.view.as_ref()?.key.clone(),
            view: state.view.as_ref()?.id.clone(),
            generation: state.authority.generation,
            ready_epoch: None,
            pointer_after: state.revision,
            enabled: false,
            position: None,
            changed,
            shown: None,
            feedback_after: 0,
        });
        Some(rx)
    }

    fn bound(&self, state: &State, window: WindowKey, id: u64) -> bool {
        self.window == window
            && self.binding == id
            && state
                .native
                .as_ref()
                .is_some_and(|b| b.id == id && b.window == window)
            && state.authority.generation == self.generation
            && state
                .view
                .as_ref()
                .is_some_and(|v| v.key == self.socket && v.id == self.view)
    }

    fn ready(&self, state: &State) -> bool {
        self.ready_epoch.is_some()
            && self.ready_epoch == state.flow.epoch()
            && state.flow.cursor.is_some()
            && !state.moving()
            && self.bound(state, self.window, self.binding)
    }

    pub(crate) fn current(&self, state: &State) -> bool {
        self.enabled && self.ready(state) && state.layout_pending.is_none()
    }

    pub(crate) fn confirmed(&self, hide: bool) -> bool {
        self.shown
            .is_some_and(|(serial, value)| serial >= self.feedback_after && value == hide)
    }

    fn signal(&self) {
        self.changed
            .send_modify(|serial| *serial = serial.wrapping_add(1));
    }

    // Only remote movement may overtake a fence without changing whether
    // the local cursor should be hidden. Shape, layout and focus are barriers.
    pub(crate) fn invalidate_feedback(&mut self) {
        self.feedback_after = self.changed.borrow().saturating_add(1);
        self.shown = None;
    }

    pub(crate) fn wake(&self) {
        if self.enabled && (self.position.is_some() || self.shown.is_none()) {
            self.signal();
        }
    }

    pub(crate) fn remote_position(&mut self, pos: (u32, u32)) {
        // Server warps may move an active pointer, never re-enter a pane.
        if self.position.is_some() {
            self.position = Some(pos);
        }
    }

    pub(crate) fn leave(&mut self) {
        if !self.enabled {
            return;
        }
        self.position = None;
        self.invalidate_feedback();
        self.signal();
    }

    pub(crate) fn reset(&mut self) {
        self.leave();
        self.enabled = false;
        self.ready_epoch = None;
    }
}

impl State {
    // Called only after the full frame's GPU fence and successful helper ACK.
    // A full frame can also advance the epoch without an explicit refresh.
    pub(super) fn native_full_ack(&mut self, epoch: u32) {
        if self.flow.cursor.is_none()
            || !self
                .native_cursor
                .as_ref()
                .is_some_and(|link| link.bound(self, link.window, link.binding))
        {
            return;
        }
        if let Some(link) = self
            .native_cursor
            .as_mut()
            .filter(|l| l.ready_epoch != Some(epoch))
        {
            link.reset();
            link.ready_epoch = Some(epoch);
            link.pointer_after = self.revision;
        }
    }

    pub(crate) fn offers_native_cursor(&self) -> bool {
        self.cursor_owner().is_some() && self.native_cursor.as_ref().is_some_and(|l| l.ready(self))
    }

    // Called after committing the geometry, on the owning STA.
    pub(crate) fn apply_pointer(&mut self, layout: &Layout, focused: bool) {
        if self.revision != layout.revision
            || self.layout_pending.is_some()
            || self.view.as_ref().is_none_or(|v| v.id != layout.view_id)
        {
            return;
        }
        let enabled = layout.cursor_version == Some(1)
            && self
                .native_cursor
                .as_ref()
                .is_some_and(|link| link.ready(self) && layout.revision > link.pointer_after);
        let Some(link) = self.native_cursor.as_mut() else {
            return;
        };
        if !enabled && !link.enabled {
            return;
        }
        link.enabled = enabled;
        link.position = layout
            .pointer
            .filter(|p| {
                enabled
                    && focused
                    && layout.visible
                    && Some(p.epoch) == self.flow.epoch()
                    && self.size.is_some_and(|(w, h)| p.x < w && p.y < h)
            })
            .map(|p| (p.x, p.y));
        link.invalidate_feedback();
        link.signal();
        self.clear_cursor_notice();
    }

    pub(crate) fn blur_pointer(&mut self, window: WindowKey) {
        if let Some(link) = self.native_cursor.as_mut().filter(|l| l.window == window) {
            // A layout reserved before blur can commit after focus returns.
            link.pointer_after = self.revision;
            link.leave();
            self.clear_cursor_notice();
        }
    }

    pub(crate) fn feedback_draw(&self, window: WindowKey, id: u64, serial: u64) -> Option<Draw> {
        let link = self.native_cursor.as_ref()?;
        let latest = *link.changed.borrow();
        if serial < link.feedback_after || serial > latest {
            return None;
        }
        self.cursor_draw(window, id, latest)
    }

    // Recheck identity on the STA, immediately before accessing the pane.
    // None rejects stale work. Clear also handles refresh before the next ACK.
    pub(crate) fn cursor_draw(&self, window: WindowKey, id: u64, serial: u64) -> Option<Draw> {
        let link = self.native_cursor.as_ref()?;
        if !link.bound(self, window, id) || *link.changed.borrow() != serial {
            return None;
        }
        let Some(epoch) = self.flow.epoch() else {
            return Some(Draw::Clear);
        };
        let Some(mut cursor) = self
            .cursor_snapshot(&link.socket, link.generation, epoch)
            .filter(|_| link.current(self))
        else {
            return Some(Draw::Clear);
        };
        cursor.position = link.position;
        if cursor.position.is_none() {
            cursor.shape = Shape::Default;
        }
        Some(Draw::Present { epoch, cursor })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Draw {
    Clear,
    Present { epoch: u32, cursor: Cursor },
}

impl Session {
    // Commit feedback only after present, platform commit and the GPU fence.
    pub(in super::super) fn cursor_completed(
        &self,
        window: WindowKey,
        id: u64,
        serial: u64,
        epoch: u32,
    ) {
        let mut state = self.lock();
        let Some(Draw::Present {
            epoch: current,
            cursor,
        }) = state.feedback_draw(window, id, serial)
        else {
            return;
        };
        if current != epoch {
            return;
        }
        let hide = !matches!(cursor.shape, Shape::Default);
        let Some(link) = state.native_cursor.as_mut() else {
            return;
        };
        if link.confirmed(hide) {
            return;
        }
        link.shown = Some((serial, hide));
        self.native_feedback(&state, epoch, hide);
    }
}

#[cfg(any(
    all(windows, feature = "desktop"),
    all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
pub(crate) fn sprite(cursor: Cursor) -> Option<rdp_renderer::Sprite> {
    let Shape::Rgba {
        width,
        height,
        hot_x,
        hot_y,
        pixels,
    } = cursor.shape
    else {
        return None;
    };
    Some(rdp_renderer::Sprite {
        position: cursor.position?,
        hotspot: (hot_x, hot_y),
        size: (width, height),
        pixels,
    })
}
