package main

import (
	"sync/atomic"
	"time"
)

// The SDK thread polls the mailbox. Channel callbacks never wait for the
// parent or call the input API. No clipboard contents survive in this state.
type pasteDevice interface {
	input
	pasteBegin([]byte, bool) bool
	pasteStatus(action int) int
}
type pasteState struct {
	last, id, fence uint64
	epoch           uint32
	deadline        time.Time
	ready, publish  bool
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

// A click opening the paste menu and ordinary typing do not cancel a copy.
func (c command) cancelsTransfer(publish bool) bool {
	return c.cancelsPaste() && (!publish || (c.Type != "key" && c.Type != "mouse" && c.Type != "text"))
}

func (s *session) transferFence(publish bool) *atomic.Uint64 {
	if publish {
		return &s.publishFence
	}
	return &s.pasteFence
}

func (s *session) pasteResult(id uint64, ok, publish bool) bool {
	kind := "textPasteResult"
	if publish {
		kind = "textPublished"
		offer := s.clipOffer.Load()
		if offer != nil && s.currentOffer(offer) {
			ok = false
			if !s.reportOffer(offer) {
				return false
			}
		}
	}
	return s.emit(kind, payload{"id": id, "ok": ok})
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
	publish := c.Type == "textPublish"
	// A menu copy owns the source from its format list, even while its
	// anonymous body is outstanding. The channel repeats this under lock.
	if offer := s.clipOffer.Load(); publish && (c.staleCopy || c.fence != s.publishFence.Load() ||
		(offer != nil && s.currentOffer(offer))) {
		return s.pasteResult(c.ID, false, true)
	}
	if publish && p.publish && p.id != 0 && !s.endPaste(dev, false) {
		return false
	}
	if !ok || c.fence != s.transferFence(publish).Load() || !now.Before(deadline) || p.id != 0 || !s.textToRemote || !s.screen.enabled || s.ctx.Err() != nil ||
		len(c.Text) == 0 || len(c.Text) > maxClipboard {
		return s.pasteResult(c.ID, false, publish)
	}
	data := clipboardBytes(c.Text)
	started := d.pasteBegin(data, publish)
	clear(data)
	if !started {
		return s.pasteResult(c.ID, false, publish)
	}
	p.publish = publish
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
	return s.pasteResult(id, ok, s.paste.publish)
}

func (s *session) pasteCurrent(now time.Time) bool {
	p := &s.paste
	return p.id != 0 && p.fence == s.transferFence(p.publish).Load() && s.textToRemote && s.screen.enabled &&
		s.screen.epoch == p.epoch && s.ctx.Err() == nil && now.Before(p.deadline)
}

func (s *session) pollPaste(dev input, now time.Time, commit uint64) bool {
	p := &s.paste
	if p.id == 0 || commit != 0 && (commit != p.id || p.publish) {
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
			if p.publish {
				// Claim the real format ACK, keeping the data for later
				// server requests. No Ready, Commit or synthetic input.
				if d.pasteStatus(1) != 2 {
					return s.endPaste(dev, false)
				}
				if !s.pasteCurrent(time.Now()) {
					// The claim consumed the status but retained the text.
					// A concurrent reset must also retire that retained data.
					d.pasteStatus(-2)
					return s.endPaste(dev, false)
				}
				return s.endPaste(dev, true)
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
