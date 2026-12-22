package main

import (
	"encoding/json"
	"time"
)

type cursorState struct {
	revision   uint64
	positioned bool
	x, y       uint32
}

type cursorSource interface {
	cursor(previous uint64, full bool) (cursorState, payload)
}

type cursorStream struct {
	enabled bool
	epoch   uint32
	last    cursorState
	next    time.Time
}

// A private parent opt-in keeps both the strict connect schema and the
// complete output of a new helper launched by an old parent unchanged.
func (c *cursorStream) ready(d *desktop) payload {
	p := payload{"width": d.w, "height": d.h}
	if sharedSupported {
		p["sharedFrames"] = 1
	}
	if c.enabled {
		p["cursor"] = 1
	}
	return p
}

// Sample after input. Keep at most one optional event in the FIFO and
// retry from current state on pressure, without cancelling the session.
func (c *cursorStream) publish(s *session, source cursorSource, now time.Time) {
	d := &s.screen
	if !c.enabled || d.paused || d.epoch == 0 || now.Before(c.next) || len(s.out) != 0 {
		return
	}
	full := d.epoch != c.epoch
	state, shape := source.cursor(c.last.revision, full)
	if !full && state == c.last {
		return
	}
	p := payload{"epoch": d.epoch, "position": nil}
	if state.positioned {
		p["position"] = payload{"x": state.x, "y": state.y}
	}
	if shape != nil {
		p["shape"] = shape
	}
	b, err := json.Marshal(payload{"type": "cursor", "payload": p})
	if err != nil || len(b) > maxJSON {
		return
	}
	select {
	case s.out <- output{event: b}:
		interval := 20 * time.Millisecond
		if d.pipeline && d.shared != nil {
			interval = 8 * time.Millisecond
		}
		c.last, c.epoch, c.next = state, d.epoch, now.Add(interval)
	default:
	}
}
