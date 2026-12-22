//! One presentable frame. Negotiated native bindings may additionally hold
//! one owned successor, invisible to ACK and input until its base commits.
#[cfg(any(test, feature = "desktop"))]
use super::frame::Frame;
#[cfg(any(test, feature = "desktop"))]
use std::time::Instant;

#[cfg(any(test, feature = "desktop"))]
struct Successor {
    frame: Frame,
    queued: Instant,
    merged: Option<u64>,
    helper_wait: std::time::Duration,
}

#[cfg(any(test, feature = "desktop"))]
#[derive(Default)]
struct Timing {
    queued: Option<Instant>,
    started: Option<Instant>,
    merged: Option<u64>,
    helper_wait: std::time::Duration,
}

#[derive(Clone, Copy)]
pub(crate) struct Header {
    pub epoch: u32,
    pub seq: u32,
    pub base: u32,
    pub full: bool,
}

#[derive(Default)]
pub(crate) struct Flow {
    pub(super) cursor: Option<super::cursor::Cursor>,
    epoch: Option<u32>,
    last: Option<u32>,
    pending: Option<u32>,
    #[cfg(any(test, feature = "desktop"))]
    successor: Option<Successor>,
    #[cfg(any(test, feature = "desktop"))]
    timing: Timing,
    delivered: bool,
    highest: u32,
    refresh: bool,
}

impl Flow {
    // Keep helper negotiation across a rebase, never the old overlay.
    fn reset_cursor(&mut self) {
        if let Some(cursor) = &mut self.cursor {
            *cursor = Default::default();
        }
    }

    pub fn reset(&mut self, advance_epoch: bool) {
        self.reset_cursor();
        if advance_epoch {
            // The helper starts at epoch 1 and advances on resize and refresh,
            // even if the old full frame is still in the pipe.
            self.epoch = Some(self.epoch.unwrap_or(1).saturating_add(1));
        }
        self.pending = None;
        #[cfg(any(test, feature = "desktop"))]
        {
            self.successor = None;
            self.timing = Timing::default();
        }
        self.last = None;
        self.refresh = false;
    }

    pub fn waiting_for_full(&self) -> bool {
        self.last.is_none() && self.pending.is_none()
    }

    pub fn caught_up(&self, seq: u32) -> bool {
        self.last == Some(seq) && self.pending.is_none()
    }

    pub fn interactive(&self) -> bool {
        self.last.is_some()
    }

    pub fn stale(&self, bytes: &[u8]) -> bool {
        matches!(bytes.get(4..8), Some(epoch) if self.epoch.is_some_and(|min|
            u32::from_le_bytes(epoch.try_into().unwrap()) < min))
    }

    pub fn offer_header(&mut self, frame: Header) -> bool {
        if self.epoch.is_some_and(|e| frame.epoch < e) || frame.seq <= self.highest {
            return false;
        }
        if self.pending.is_some() {
            self.refresh = true;
            return false;
        }
        if !frame.full
            && (self.epoch != Some(frame.epoch)
                || self.last != Some(frame.base)
                || frame.seq != frame.base.wrapping_add(1))
        {
            self.last = None;
            self.refresh = true;
            return false;
        }
        if frame.full {
            self.last = None;
        }
        if self.epoch.unwrap_or(1) != frame.epoch {
            self.reset_cursor();
        }
        self.epoch = Some(frame.epoch);
        self.highest = frame.seq;
        self.pending = Some(frame.seq);
        #[cfg(any(test, feature = "desktop"))]
        {
            self.timing = Timing {
                queued: Some(Instant::now()),
                ..Timing::default()
            };
        }
        self.delivered = false;
        true
    }
}

#[cfg(any(test, feature = "desktop"))]
impl Flow {
    pub(super) fn discard_successor(&mut self) {
        self.successor = None;
    }

    pub(super) fn stage(&mut self, frame: Frame, merged: Option<u64>) -> bool {
        if self.successor.is_some()
            || self.refresh
            || frame.full
            || self.epoch != Some(frame.epoch)
            || self.pending != Some(frame.base)
            || frame.base.checked_add(1) != Some(frame.seq)
        {
            return false;
        }
        self.successor = Some(Successor {
            frame,
            queued: Instant::now(),
            merged,
            helper_wait: Default::default(),
        });
        true
    }

    pub(super) fn promote(&mut self) -> Option<Frame> {
        let next = self.successor.as_ref()?;
        if !self.caught_up(next.frame.base) {
            return None;
        }
        let next = self.successor.take()?;
        if !self.offer_header(next.frame.header()) {
            self.refresh = true;
            return None;
        }
        self.timing.queued = Some(next.queued);
        self.timing.merged = next.merged;
        self.timing.helper_wait = next.helper_wait;
        Some(next.frame)
    }

    pub(super) fn helper_wait(&mut self, seq: u32, micros: u64) {
        let wait = std::time::Duration::from_micros(micros);
        if self.pending(seq) {
            self.timing.helper_wait = wait;
        } else if let Some(next) = self.successor.as_mut().filter(|n| n.frame.seq == seq) {
            next.helper_wait = wait;
        }
    }
    pub(super) fn set_merged(&mut self, merged: Option<u64>) {
        self.timing.merged = merged;
    }

    pub(super) fn start_draw(&mut self, seq: u32) {
        if self.pending(seq) {
            self.timing.started = Some(Instant::now());
        }
    }

    pub(super) fn perf(&self) -> Option<serde_json::Value> {
        let started = self.timing.started?;
        let queued = self.timing.queued?;
        let mut perf = serde_json::json!({
            "queueMs": started.saturating_duration_since(queued).saturating_add(self.timing.helper_wait).as_secs_f64() * 1000.0,
            "drawMs": started.elapsed().as_secs_f64() * 1000.0,
        });
        if let Some(count) = self.timing.merged {
            perf["merged"] = count.into();
        }
        Some(perf)
    }
}

impl Flow {
    pub fn needs_refresh(&mut self) -> bool {
        self.pending.is_none() && std::mem::take(&mut self.refresh)
    }

    pub fn epoch(&self) -> Option<u32> {
        self.epoch
    }

    pub fn pending(&self, seq: u32) -> bool {
        self.pending == Some(seq)
    }

    pub fn delivered(&mut self, seq: u32) {
        if self.pending == Some(seq) {
            self.delivered = true;
        }
    }

    pub fn ack(&mut self, seq: u32) -> bool {
        if !self.delivered || self.pending != Some(seq) {
            return false;
        }
        self.pending = None;
        self.last = Some(seq);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full(epoch: u32, seq: u32) -> Header {
        Header {
            epoch,
            seq,
            base: 0,
            full: true,
        }
    }

    #[test]
    fn refresh_before_first_batch_and_late_delivery() {
        let mut f = Flow::default();
        f.reset(true);
        f.reset(true);
        assert!(f.stale(&[1, 0, 0, 0, 2, 0, 0, 0]));
        assert!(!f.offer_header(full(2, 1)));
        assert!(f.offer_header(full(3, 2)));
        assert_eq!(f.epoch(), Some(3));
        assert!(f.pending(2));
        assert!(!f.ack(2));
        f.reset(true);
        f.delivered(2);
        assert!(!f.ack(2));
        assert!(!f.interactive());
        assert!(f.offer_header(full(4, 3)));
        f.delivered(3);
        assert!(f.ack(3));
        assert!(!f.ack(3));
        assert!(f.interactive());
    }

    #[test]
    fn stale_delta_cannot_enable_input_after_switch() {
        let mut f = Flow::default();
        assert!(f.offer_header(full(1, 1)));
        f.delivered(1);
        assert!(f.ack(1));
        f.reset(true);
        assert!(!f.offer_header(Header {
            epoch: 2,
            seq: 2,
            base: 1,
            full: false
        }));
        assert!(f.needs_refresh());
        assert!(!f.interactive());
        assert!(f.offer_header(full(3, 3)));
        assert!(!f.offer_header(full(4, 4)));
        assert!(!f.needs_refresh());
        f.delivered(3);
        assert!(f.ack(3));
        assert!(f.needs_refresh());
        assert!(!f.needs_refresh());
    }

    #[test]
    fn resize_rejects_old_epoch_and_replayed_sequence() {
        let mut f = Flow::default();
        assert!(f.offer_header(full(5, 50)));
        f.reset(true);
        assert!(!f.offer_header(full(5, 51)));
        assert!(!f.offer_header(full(6, 50)));
        assert!(f.offer_header(full(6, 51)));
        f.delivered(50);
        assert!(!f.ack(51));
        f.delivered(51);
        assert!(f.ack(51));
    }
}
