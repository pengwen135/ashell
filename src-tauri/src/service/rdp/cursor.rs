//! The helper may send a position delta. Each canvas message is a complete
//! snapshot so a slow reader can skip any number of intermediate updates.
use super::{secret, Output, Session, State, View};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Shape {
    #[default]
    Default,
    Hidden,
    /// Top-down, tightly packed RGBA8. Draw at (pointer - hotspot) in
    /// desktop pixels, clipping the result before the view transform.
    Rgba {
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
        pixels: Bytes,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub shape: Shape,
    /// Last server hint, independent of local input. None means unknown.
    pub position: Option<(u32, u32)>,
}

fn number(p: &Value, k: &str) -> Option<u32> {
    p.get(k)?.as_u64()?.try_into().ok()
}

fn shape(p: &Value) -> Option<Shape> {
    match (p.get("kind")?.as_str()?, p.as_object()?.len()) {
        ("default", 1) => Some(Shape::Default),
        ("hidden", 1) => Some(Shape::Hidden),
        ("rgba", 6) => {
            let width = number(p, "width")?;
            let height = number(p, "height")?;
            let hot_x = number(p, "hotX")?;
            let hot_y = number(p, "hotY")?;
            if width > 96 || height > 96 || hot_x >= width || hot_y >= height {
                return None;
            }
            let n = (width * height * 4) as usize;
            let data = p.get("pixels")?.as_str()?;
            if data.len() != n.div_ceil(3) * 4 {
                return None;
            }
            let pixels = STANDARD.decode(data).ok()?;
            (pixels.len() == n).then(|| Shape::Rgba {
                width,
                height,
                hot_x,
                hot_y,
                pixels: pixels.into(),
            })
        }
        _ => None,
    }
}

struct Update {
    shape: Option<Shape>,
    position: Option<(u32, u32)>,
}

impl Update {
    fn parse(p: &Value) -> Option<Self> {
        let shape = match p.get("shape") {
            Some(s) if p.as_object()?.len() == 3 => Some(shape(s)?),
            None if p.as_object()?.len() == 2 => None,
            _ => return None,
        };
        let pos = p.get("position")?;
        let position = if pos.is_null() {
            None
        } else {
            let (x, y) = (number(pos, "x")?, number(pos, "y")?);
            if pos.as_object()?.len() != 2 {
                return None;
            }
            Some((x, y))
        };
        Some(Self { shape, position })
    }
}

#[derive(Clone)]
pub(super) struct Notice {
    sid: String,
    view: String,
    generation: u64,
    request: String,
    epoch: u32,
    body: Body,
}

#[derive(Clone)]
enum Body {
    Canvas(Cursor),
    #[cfg(any(
        test,
        all(windows, feature = "desktop"),
        all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    Native {
        revision: u64,
        hide_local: bool,
    },
}

impl Notice {
    // Called only by the socket reader, outside the session and watch locks.
    fn output(self) -> Output {
        let (kind, payload) = match self.body {
            Body::Canvas(cursor) => {
                let shape = match cursor.shape {
                    Shape::Default => json!({"kind":"default"}),
                    Shape::Hidden => json!({"kind":"hidden"}),
                    Shape::Rgba {
                        width,
                        height,
                        hot_x,
                        hot_y,
                        pixels,
                    } => json!({
                        "kind":"rgba","width":width,"height":height,"hotX":hot_x,"hotY":hot_y,
                        "pixels":STANDARD.encode(pixels)
                    }),
                };
                let position = cursor.position.map(|(x, y)| json!({"x":x,"y":y}));
                (
                    "cursor",
                    json!({"epoch":self.epoch,"shape":shape,"position":position}),
                )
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
            Body::Native {
                revision,
                hide_local,
            } => (
                "nativeCursor",
                json!({
                    "epoch":self.epoch,"revision":revision,"hideLocal":hide_local
                }),
            ),
        };
        Output::Json(json!({
            "version":1,"type":kind,"sid":self.sid,"viewId":self.view,
            "generation":self.generation,"requestId":self.request,
            "payload":payload
        }))
    }
}

/// One latest-value slot per attachment, separate from the bounded FIFO.
/// A slow socket cannot consume a control or frame slot with cursor data.
pub struct CanvasOutput {
    pub(super) queue: mpsc::Receiver<Output>,
    updates: watch::Receiver<Option<Notice>>,
}

impl CanvasOutput {
    pub(super) fn new(
        queue: mpsc::Receiver<Output>,
        updates: watch::Receiver<Option<Notice>>,
    ) -> Self {
        Self { queue, updates }
    }

    pub async fn recv(&mut self) -> Option<Output> {
        loop {
            tokio::select! {
                biased;
                item = self.queue.recv() => return item,
                changed = self.updates.changed() => {
                    if changed.is_err() {
                        return self.queue.recv().await;
                    }
                    let notice = self.updates.borrow_and_update().clone();
                    // Ownership may have been queued between the two polls.
                    if !self.queue.is_empty() {
                        self.updates.mark_changed();
                        continue;
                    }
                    if let Some(notice) = notice {
                        return Some(notice.output());
                    }
                }
            }
        }
    }
}

impl State {
    // Drop unread snapshots as soon as the old desktop is invalidated.
    // Already encoded messages still go through event_current.
    pub(super) fn clear_cursor_notice(&self) {
        if let Some(view) = &self.view {
            view.cursor.send_if_modified(|slot| slot.take().is_some());
        }
    }

    pub(super) fn reset_flow(&mut self, advance: bool) {
        #[cfg(all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        if let Some(pane) = &self.unix_pane {
            pane.hide();
        }
        self.clear_cursor_notice();
        #[cfg(any(
            test,
            all(windows, feature = "desktop"),
            all(
                feature = "desktop",
                any(target_os = "linux", target_os = "macos"),
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        ))]
        if let Some(link) = self.native_cursor.as_mut() {
            link.reset();
        }
        self.flow.reset(advance);
    }

    pub(super) fn cursor_owner(&self) -> Option<&View> {
        self.view.as_ref().filter(|v| {
            !self.closed
                && !self.revoked
                && self.certificate.is_none()
                && self.detached.is_none()
                && self.size.is_some()
                && self.flow.interactive()
                && !v.tx.is_closed()
        })
    }
}

impl Session {
    pub(super) fn publish_cursor(&self, state: &State) {
        if state.native.is_some() {
            #[cfg(any(
                test,
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            if let Some(link) = state
                .native_cursor
                .as_ref()
                .filter(|_| state.flow.interactive())
            {
                link.wake();
            }
            return;
        }
        let (Some(owner), Some(epoch), Some(cursor)) =
            (state.cursor_owner(), state.flow.epoch(), &state.flow.cursor)
        else {
            return;
        };
        owner.cursor.send_replace(Some(Notice {
            sid: self.sid.clone(),
            view: owner.id.clone(),
            generation: state.authority.generation,
            request: secret(),
            epoch,
            body: Body::Canvas(cursor.clone()),
        }));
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
    pub(super) fn native_feedback(&self, state: &State, epoch: u32, hide_local: bool) {
        let Some(owner) = state.cursor_owner() else {
            return;
        };
        owner.cursor.send_replace(Some(Notice {
            sid: self.sid.clone(),
            view: owner.id.clone(),
            generation: state.authority.generation,
            request: secret(),
            epoch,
            body: Body::Native {
                revision: state.revision,
                hide_local,
            },
        }));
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
    pub(super) fn native_cursor_current(&self, state: &State, event: &Value) -> bool {
        let (Some(owner), Some(link)) = (state.cursor_owner(), &state.native_cursor) else {
            return false;
        };
        event["sid"] == self.sid
            && link.current(state)
            && owner.cursor.borrow().as_ref().is_some_and(|n| {
                matches!(n.body, Body::Native { revision, hide_local }
                if revision == state.revision && event["payload"]["revision"] == revision
                && event["payload"]["hideLocal"] == hide_local
                && link.confirmed(hide_local))
                    && event["requestId"] == n.request
                    && event["payload"]["epoch"] == n.epoch
                    && state.flow.epoch() == Some(n.epoch)
            })
    }

    // event_current has already checked the socket, view and generation.
    // Check the request ID again after encoding to reject superseded shapes.
    pub(super) fn cursor_current(&self, state: &State, key: &str, event: &Value) -> bool {
        let Some(owner) = state.cursor_owner() else {
            return false;
        };
        state.native.is_none()
            && state.flow.cursor.is_some()
            && owner.key == key
            && event["sid"] == self.sid
            && state.flow.epoch().map(u64::from) == event["payload"]["epoch"].as_u64()
            && owner.cursor.borrow().as_ref().is_some_and(|n| {
                matches!(n.body, Body::Canvas(_))
                    && event["requestId"] == n.request
                    && event["viewId"] == n.view
                    && event["generation"] == n.generation
                    && event["payload"]["epoch"] == n.epoch
            })
    }

    pub(super) fn receive_cursor(&self, p: Value) {
        // Validate and decode outside the input/ACK lock.
        let update = Update::parse(&p);
        let mut state = self.lock();
        if state.closed
            || state.revoked
            || state.certificate.is_some()
            || (state.view.is_none() && state.preview.is_none())
        {
            return;
        }
        let Some(size) = state.size else { return };
        let expected = state.flow.epoch().unwrap_or(1);
        let Some(cursor) = &mut state.flow.cursor else {
            return;
        };
        let epoch = number(&p, "epoch").filter(|e| *e != 0);
        if epoch.is_some_and(|e| e != expected) {
            return;
        }
        let next = if let Some(update) = update
            .filter(|u| epoch.is_some() && u.position.is_none_or(|(x, y)| x < size.0 && y < size.1))
        {
            Cursor {
                position: update.position,
                shape: update.shape.unwrap_or_else(|| cursor.shape.clone()),
            }
        } else {
            Cursor::default()
        };
        if *cursor != next {
            #[cfg(any(
                test,
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            let moved = (cursor.position != next.position)
                .then_some(next.position)
                .flatten();
            #[cfg(any(
                test,
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            let shape_changed = cursor.shape != next.shape;
            *cursor = next;
            #[cfg(any(
                test,
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            if let Some(link) = state.native_cursor.as_mut() {
                if shape_changed {
                    link.invalidate_feedback();
                }
                if let Some(position) = moved {
                    link.remote_position(position);
                }
            }
            self.publish_cursor(&state);
        }
    }

    /// Pull again on ownership change and redraw. None means discard the
    /// overlay. Never reuse a snapshot for a different socket or generation.
    #[cfg(test)]
    pub(crate) fn cursor_snapshot(&self, key: &str, generation: u64, epoch: u32) -> Option<Cursor> {
        self.lock().cursor_snapshot(key, generation, epoch)
    }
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
impl State {
    pub(super) fn cursor_snapshot(&self, key: &str, generation: u64, epoch: u32) -> Option<Cursor> {
        if self.cursor_owner()?.key != key
            || self.authority.generation != generation
            || self.flow.epoch() != Some(epoch)
        {
            return None;
        }
        self.flow.cursor.clone()
    }
}
