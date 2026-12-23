package main

import (
	"math/bits"
	"time"
)

// One deadline covers SDK recovery and full surface redraw, even across resizes.
// A bit per pixel costs at most 2 MiB at the desktop limit. Overlapping
// invalidations and disjoint rectangles cannot fill a hole by double counting.
type repaintGuard struct {
	deadline time.Time
	seen     []uint64
	missing  int
}

func (r *repaintGuard) active() bool { return !r.deadline.IsZero() }

func (r *repaintGuard) withinDeadline(now time.Time) bool { return now.Before(r.deadline) }

func (r *repaintGuard) start(now time.Time) bool {
	if r.active() {
		return false
	}
	r.deadline = now.Add(5 * time.Second)
	return true
}

func (r *repaintGuard) begin(w, h int) {
	r.missing = w * h
	r.seen = make([]uint64, (r.missing+63)/64)
}

func (r *repaintGuard) cover(width, height, x, y, w, h int) {
	if r.seen == nil || r.missing == 0 || w <= 0 || h <= 0 {
		return
	}
	left, right := max(0, x), min(width, x+w)
	for row, last := max(0, y), min(height, y+h); row < last; row++ {
		for i, end := row*width+left, row*width+right; i < end; {
			n := min(end-i, 64-i%64)
			mask := (^uint64(0) >> (64 - n)) << (i % 64)
			word := &r.seen[i/64]
			r.missing -= bits.OnesCount64(mask &^ *word)
			*word |= mask
			i += n
		}
	}
}

// More damage while fenced must not restart the deadline or the epoch.
func (s *session) ensureRecovery(dev input, now time.Time) bool {
	r := &s.screen.recovery
	if !r.active() && !s.resetForRecovery(dev, now) {
		return false
	}
	return r.withinDeadline(now)
}

func (s *session) resetForRecovery(dev input, now time.Time) bool {
	d := &s.screen
	if !d.recovery.start(now) {
		return false
	}
	s.pasteFence.Add(1)
	s.publishFence.Add(1)
	if !s.release(dev) || (s.paste.id != 0 && !s.endPaste(dev, false)) || !d.reset(d.w, d.h) {
		return false
	}
	// Same-size resize is the existing epoch barrier for all consumers.
	return s.emit("resize", payload{"width": d.w, "height": d.h})
}

func (d *desktop) recoveryReady(now time.Time) bool {
	r := &d.recovery
	return r.withinDeadline(now) && r.seen != nil && r.missing == 0
}

func (d *desktop) resumeRecovery(now time.Time) bool {
	if !d.recoveryReady(now) {
		return false
	}
	d.recovery = repaintGuard{}
	d.mark(0, 0, d.w, d.h)
	return true
}
