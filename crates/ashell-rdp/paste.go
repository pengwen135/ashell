package main

import "time"

// The SDK thread polls the mailbox. Channel callbacks never wait for the
// parent or call the input API. No clipboard contents survive in this state.
type pasteDevice interface {
	input
	pasteBegin([]byte) bool
	pasteStatus(action int) int
}
type pasteState struct {
	last, id, fence uint64
	epoch           uint32
	deadline        time.Time
	ready           bool
}

func (c command) cancelsPaste() bool {
	switch c.Type {
	case "textReset", "releaseAll", "refresh", "sharedBind", "textureBind", "sharedRefresh", "sharedStop", "clipboard", "resize", "text":
		return true
	case "key":
		return c.Down && c.ScanCode != 0x1d
	case "mouse":
		return c.Flags != 0x800
	}
	return false
}

func (s *session) pasteResult(id uint64, ok bool) bool {
	return s.emit("textPasteResult", payload{"id": id, "ok": ok})
}
func (s *session) startPaste(dev input, c command, now time.Time) bool {
	p := &s.paste
	if c.ID <= p.last || c.ID > 0xffffffff {
		return true
	}
	p.last = c.ID
	if c.queued.IsZero() {
		c.queued = now
	}
	deadline := c.queued.Add(2 * time.Second)
	d, ok := dev.(pasteDevice)
	if !ok || c.fence != s.pasteFence.Load() || !now.Before(deadline) || p.id != 0 || !s.textToRemote || !s.screen.enabled || s.ctx.Err() != nil ||
		len(c.Text) == 0 || len(c.Text) > maxClipboard {
		return s.pasteResult(c.ID, false)
	}
	data := clipboardBytes(c.Text)
	started := d.pasteBegin(data)
	clear(data)
	if !started {
		return s.pasteResult(c.ID, false)
	}
	p.id, p.epoch, p.deadline, p.ready, p.fence = c.ID, s.screen.epoch, deadline, false, c.fence
	return true
}

func (s *session) endPaste(dev input, ok bool) bool {
	id := s.paste.id
	s.pasteReady.Store(0)
	if !ok {
		dev.(pasteDevice).pasteStatus(-1)
	}
	s.paste.id = 0
	return s.pasteResult(id, ok)
}

func (s *session) pasteCurrent(now time.Time) bool {
	p := &s.paste
	return p.id != 0 && p.fence == s.pasteFence.Load() && s.textToRemote && s.screen.enabled &&
		s.screen.epoch == p.epoch && s.ctx.Err() == nil && now.Before(p.deadline)
}

func (s *session) pollPaste(dev input, now time.Time, commit uint64) bool {
	p := &s.paste
	if p.id == 0 || commit != 0 && commit != p.id {
		return true
	}
	d := dev.(pasteDevice)
	if !s.pasteCurrent(now) {
		return s.endPaste(dev, false)
	}
	if commit == 0 {
		switch d.pasteStatus(0) {
		case 1:
			return true
		case 2:
			if !s.pasteCurrent(time.Now()) {
				return s.endPaste(dev, false)
			}
			if p.ready {
				return true
			}
			p.ready = true
			s.pasteReady.Store(p.id)
			return s.emit("textPasteReady", payload{"id": p.id})
		default:
			return s.endPaste(dev, false)
		}
	}
	// Never release a physical modifier owned by the user or paste with a
	// different chord. A held Ctrl is already sufficient for Ctrl+V.
	if !p.ready || s.keys[0x2f] || s.keys[0x2a] || s.keys[0x36] || s.keys[0x38] || s.keys[0x138] ||
		s.keys[0x15b] || s.keys[0x15c] || d.pasteStatus(0) != 2 || !s.pasteCurrent(time.Now()) {
		return s.endPaste(dev, false)
	}
	ctrl := !s.keys[0x1d] && !s.keys[0x11d]
	if ctrl && !dev.key(0x1d, false, true) {
		return s.endPaste(dev, false)
	}
	// The SDK claim can reenter cancellation. Never hold a lock across it.
	// Only the pump changes screen/key state. Pipe resets and shutdown race
	// the same CAS. Winning it irrevocably commits exactly one V-down.
	if !s.pasteCurrent(time.Now()) || d.pasteStatus(1) != 2 ||
		!s.pasteCurrent(time.Now()) || !s.pasteFence.CompareAndSwap(p.fence, p.fence+1) {
		released := !ctrl || dev.key(0x1d, false, false)
		return s.endPaste(dev, false) && released
	}
	ok := dev.key(0x2f, false, true)
	released := dev.key(0x2f, false, false)
	if ctrl {
		released = dev.key(0x1d, false, false) && released
	}
	// A failed release stops the session but cannot undo an accepted V-down.
	return s.endPaste(dev, ok) && released
}
