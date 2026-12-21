//! Shared Unix host rules. A helper binding number is session-local. A
//! native pane token is process-unique, even across two sessions in one view.
use super::{geometry::Rect, State, WindowKey};
use std::time::{Duration, Instant};

#[cfg(all(
    feature = "desktop",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use super::linux as platform;

#[cfg(all(
    feature = "desktop",
    target_os = "macos",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use super::macos as platform;
#[cfg(all(
    feature = "desktop",
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod host;
#[cfg(all(
    feature = "desktop",
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod worker;
#[cfg(all(
    feature = "desktop",
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use host::{available, register, window_event};
#[cfg(all(
    feature = "desktop",
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(crate) use host::{detach, layout, obscured, Lease};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    pub rect: Rect,
    pub scale: f64,
    pub zoom: f64,
    pub bounds: [f64; 4],
    pub flipped: bool,
}

impl Placement {
    pub(crate) fn physical(
        css: [f64; 4],
        bounds: [f64; 4],
        scale: f64,
        zoom: f64,
        flipped: bool,
    ) -> Option<Self> {
        let [_, _, w, h] = bounds;
        if !bounds.into_iter().all(f64::is_finite)
            || !scale.is_finite()
            || scale <= 0.
            || zoom <= 0.
            || w <= 0.
            || h <= 0.
            || w * scale > i32::MAX as f64
            || h * scale > i32::MAX as f64
        {
            return None;
        }
        let rect = super::geometry::physical(
            css,
            scale * zoom,
            [0, 0, (w * scale).floor() as i32, (h * scale).floor() as i32],
        )?;
        Some(Self {
            rect,
            scale,
            zoom,
            bounds,
            flipped,
        })
    }

    pub(crate) fn points(self) -> [f64; 4] {
        let [x, y, _, height] = self.bounds;
        let r = self.rect;
        let top = r.y as f64 / self.scale;
        let h = r.height as f64 / self.scale;
        [
            x + r.x as f64 / self.scale,
            y + if self.flipped { top } else { height - top - h },
            r.width as f64 / self.scale,
            h,
        ]
    }

    pub(crate) fn overlaps(self, other: Self) -> bool {
        let [x, y, w, h] = self.points();
        let [a, b, c, d] = other.points();
        x < a + c && a < x + w && y < b + d && b < y + h
    }
}

#[derive(Clone)]
pub(crate) struct Route {
    pub key: WindowKey,
    pub socket: String,
    pub label: String,
    pub view: String,
    pub generation: u64,
    pub source: (u32, u32),
}

impl Route {
    pub(crate) fn owns(&self, state: &State) -> bool {
        state.started
            && state.detached.is_none()
            && state.certificate.is_none()
            && !state.moving()
            && state.size == Some(self.source)
            && state.owns_window(&self.label, &self.view, self.generation)
            && state.view.as_ref().is_some_and(|v| v.key == self.socket)
    }
    pub(crate) fn pending(&self, state: &State, revision: u64) -> bool {
        self.owns(state) && state.revision == revision && state.layout_pending == Some(self.key)
    }
    pub(crate) fn bound(&self, state: &State, id: u64) -> bool {
        self.owns(state)
            && state.layout_pending.is_none()
            && state
                .native
                .as_ref()
                .is_some_and(|b| b.id == id && b.window == self.key)
    }
}

// Field order is part of the lifetime contract. Cancellation drops the GPU
// object (or the future consuming it) before retiring the UI pin.
pub(crate) struct Pinned<G, P> {
    pub gpu: G,
    pub pin: P,
}

impl<G, P> Pinned<G, P> {
    pub(crate) fn map<T>(self, op: impl FnOnce(G) -> Option<T>) -> Option<Pinned<T, P>> {
        let pin = self.pin;
        let gpu = op(self.gpu)?;
        Some(Pinned { gpu, pin })
    }
}

#[derive(Default)]
pub(crate) struct Recovery(Option<Instant>);
impl Recovery {
    pub(crate) fn attempt(&mut self, now: Instant) -> bool {
        if self
            .0
            .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(30))
        {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

pub(crate) fn enabled(shared: Option<&str>, native: Option<&str>) -> bool {
    shared == Some("1") && native != Some("0")
}
