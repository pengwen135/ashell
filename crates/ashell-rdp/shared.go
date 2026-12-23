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
type textureWriter interface {
	write([]byte, int, [][6]uint32, uint32) bool
	close()
}

func (m *surface) closeTexture() {
	if m.texture != nil {
		m.texture.close()
		m.texture = nil
	}
	m.uploaded = false
}

type surface struct {
	stage, status uint32 // Numeric DX diagnostics, never handles or pixel data.
	texture       textureWriter
	uploaded      bool
	degraded      string
	luid          uint64
	generation    uint32
	id            uint64
	epoch, seq    uint32
	data          []byte
	unmap         func()
	store         func([]byte) error
}

func (d *desktop) closeShared() {
	if m := d.shared; m != nil {
		d.shared = nil
		m.closeTexture()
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
	ranges := make([][6]uint32, 0, len(b.parts))
	used := 0
	for _, p := range b.parts {
		ranges = append(ranges, [6]uint32{uint32(p.x), uint32(p.y), uint32(p.w), uint32(p.h), uint32(used), uint32(p.w * 4)})
		used += p.w * p.h * 4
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
		"bytes": used, "parts": ranges, "copyMicros": elapsed,
	}
	if d.pipeline {
		notice["merged"] = d.merged
		if d.queueMetrics && !d.queued.IsZero() {
			notice["queueMicros"] = max(int64(0), start.Sub(d.queued).Microseconds())
		}
	}
	if m.texture != nil {
		if !m.texture.write(src, stride, ranges, b.seq) {
			m.closeTexture()
			m.degraded = "device"
			d.seq--
			d.paused, d.enabled, d.pending, m.seq = true, false, 0, 0
			return s.emit("textureFailed", payload{"id": m.id, "epoch": b.epoch})
		}
		m.uploaded = true
		notice["crc32"] = 0 // The GPU fence replaces the CPU payload checksum.
		notice["copyMicros"] = time.Since(start).Microseconds()
		return s.emit("textureFrame", payload{"frame": notice, "width": d.w, "height": d.h, "generation": m.generation, "format": "rgba8", "luid": m.luid, "fenceValue": uint64(b.seq)*2 - 1})
	}
	notice["crc32"] = crc32.ChecksumIEEE(m.data[:used])
	return s.emit("sharedFrame", notice)
}
