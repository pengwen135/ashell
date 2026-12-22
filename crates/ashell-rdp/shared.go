package main

import (
	"hash/crc32"
	"time"
)

// Private side channel exists only after validating an inherited Unix socket.
// The control pipe cannot choose a local descriptor or open a path.
type frameChannel interface {
	bind(command) (*surface, error)
	close()
}

// One slot per native binding, independently fenced from presentation ACK.
// Only the protocol thread touches this view. A refresh may discard pending
// presentation, but cannot reuse the slot while Rust is still copying it.
type surface struct {
	id         uint64
	epoch, seq uint32
	data       []byte
	unmap      func()
	store      func([]byte) error
}

func (d *desktop) closeShared() {
	if m := d.shared; m != nil {
		d.shared = nil
		m.unmap()
	}
	d.paused = false
}

func (s *session) publishShared(src []byte, stride int) bool {
	d := &s.screen
	m := d.shared
	if m.seq != 0 {
		return true
	}
	start := time.Now()
	b, err := d.captureInto(src, stride, m.data)
	if err != nil {
		return false
	}
	if b == nil {
		return true
	}
	elapsed := time.Since(start).Microseconds()
	ranges := make([][6]int, 0, len(b.parts))
	used := 0
	for _, p := range b.parts {
		ranges = append(ranges, [6]int{p.x, p.y, p.w, p.h, used, p.w * 4})
		used += len(p.data)
	}
	if m.store != nil {
		if err := m.store(m.data[:used]); err != nil {
			// captureInto reserved a sequence, but no notice was published.
			// Recover the pipe watermark before the parent requests a full frame.
			d.seq--
			d.closeShared()
			d.paused, d.enabled, d.pending, d.ahead = true, false, 0, 0
			return s.emit("sharedFailed", payload{"id": m.id})
		}
		elapsed = time.Since(start).Microseconds()
	}
	// Marshal only the descriptor. The channel send orders all writes before
	// the pipe notification, including on ARM64.
	m.epoch, m.seq = b.epoch, b.seq
	notice := payload{
		"id": m.id, "slot": 0, "epoch": b.epoch, "seq": b.seq, "base": b.base, "full": b.full,
		"bytes": used, "crc32": crc32.ChecksumIEEE(m.data[:used]), "parts": ranges, "copyMicros": elapsed,
	}
	if d.pipeline {
		notice["merged"] = d.merged
		if d.queueMetrics && !d.queued.IsZero() {
			notice["queueMicros"] = max(int64(0), start.Sub(d.queued).Microseconds())
		}
	}
	return s.emit("sharedFrame", notice)
}
