package main

import (
	"bytes"
	"encoding/binary"
	"image"
	"image/png"
	"time"
)

const tile = 128

type desktop struct {
	recovery                      repaintGuard
	pace                          pacing
	shared                        *surface
	pipeline                      bool
	ahead                         uint32
	merged                        uint64
	hasPaint, queueMetrics        bool
	queued                        time.Time
	paused                        bool
	w, h, cols                    int
	epoch, seq, base, pending     uint32
	dirty                         []bool
	painted, valid, full, enabled bool
}

func (d *desktop) reset(w, h int) bool {
	if !dimensions(w, h) || d.epoch == ^uint32(0) {
		return false
	}
	d.closeShared()
	d.w, d.h, d.cols = w, h, (w+tile-1)/tile
	d.dirty = make([]bool, d.cols*((h+tile-1)/tile))
	d.valid = false
	if d.recovery.seen != nil {
		d.recovery.begin(w, h)
	}
	d.refresh()
	return true
}
func (d *desktop) refresh() {
	// seq stays globally unique because the parent ACK has no epoch field.
	d.epoch++
	d.pace.next, d.pace.last, d.pace.previous = time.Time{}, time.Time{}, time.Time{}
	d.base, d.pending, d.ahead = 0, 0, 0
	d.painted = d.valid
	d.hasPaint = false
	d.queued = time.Time{}
	if d.painted && d.queueMetrics {
		d.queued = time.Now()
	}
	d.enabled, d.full = false, true
}

// Count additional EndPaint batches folded into the same capture, not
// individual rectangles. Preserve the session counter across a rebase.
func (d *desktop) paint(x, y, w, h int, first bool) {
	if d.recovery.active() {
		// EndPaint may already be coalesced by the SDK. Only a verified
		// whole-surface blit can count toward recovery.
		return
	}
	if first && d.hasPaint && d.merged < (1<<53)-1 {
		d.merged++
	}
	d.mark(x, y, w, h)
}
func (d *desktop) mark(x, y, w, h int) {
	x1, y1 := min(x+w, d.w), min(y+h, d.h)
	x, y = max(x, 0), max(y, 0)
	if x >= x1 || y >= y1 {
		return
	}
	if !d.painted && d.queueMetrics {
		d.queued = time.Now()
	}
	d.painted, d.valid, d.hasPaint = true, true, true
	if d.full {
		return
	}
	for j := y / tile; j <= (y1-1)/tile; j++ {
		for i := x / tile; i <= (x1-1)/tile; i++ {
			d.dirty[j*d.cols+i] = true
		}
	}
}
func (d *desktop) ack(seq uint32) {
	if seq != 0 && seq == d.pending {
		d.pending, d.ahead = d.ahead, 0
		d.base = seq
		d.enabled = true
	}
}

type part struct {
	x, y, w, h int
	data       []byte
}
type batch struct {
	epoch, seq, base uint32
	full             bool
	parts            []part
}

// Only the protocol thread touches GDI. The encoder owns an immutable copy of
// changed tiles. While waiting for ACK we retain a bitmap, never a frame queue.
func (d *desktop) capture(src []byte, stride int) (*batch, error) {
	return d.captureInto(src, stride, nil)
}

// A second publication needs both a free slot and negotiated staging.
func (d *desktop) canCapture() bool {
	if d.recovery.active() || !d.painted || d.paused || d.ahead != 0 {
		return false
	}
	if d.shared == nil {
		return d.pending == 0
	}
	return d.shared.seq == 0 && (d.pending == 0 || (d.pipeline && d.shared.texture == nil))
}

// Copy directly to the leased slot or independent pipe encoder tiles.
func (d *desktop) captureInto(src []byte, stride int, dst []byte) (*batch, error) {
	if !d.canCapture() {
		return nil, nil
	}
	if stride < d.w*4 || stride > 1<<20 || len(src) < stride*(d.h-1)+d.w*4 || d.seq == ^uint32(0) {
		return nil, invalid
	}
	b := &batch{epoch: d.epoch, seq: d.seq + 1, base: d.base, full: d.full}
	if d.pending != 0 {
		// Only this delta may depend on an unconfirmed predecessor.
		b.base = d.pending
	}
	used := 0
	for n := 0; n < len(d.dirty); n++ {
		if !d.dirty[n] && !d.full {
			continue
		}
		x, y := (n%d.cols)*tile, (n/d.cols)*tile
		w, h := min(tile, d.w-x), min(tile, d.h-y)
		var out []byte
		if dst != nil {
			// An initial full texture requires just one GPU upload.
			if d.full {
				w, h = d.w, d.h
			} else if d.pipeline {
				// One upload per contiguous run. Preserve the legacy tile grid on the pipe.
				for x+w < d.w && d.dirty[n+1] {
					n++
					w += min(tile, d.w-x-w)
				}
			}
			if d.shared != nil && d.shared.texture != nil {
				// UpdateSubresource consumes the GDI rows before the next poll.
				// The desktop shader forces alpha to 1 for RGBX.
				b.parts = append(b.parts, part{x: x, y: y, w: w, h: h})
				if d.full {
					break
				}
				continue
			}
			size := w * h * 4
			if size > len(dst)-used {
				return nil, invalid
			}
			out = dst[used : used+size : used+size]
			used += size
		} else {
			out = make([]byte, w*h*4)
		}
		for row := 0; row < h; row++ {
			start := (y+row)*stride + x*4
			line := out[row*w*4 : (row+1)*w*4]
			copy(line, src[start:start+w*4])
			// Normalize RGBX while the destination row is still hot.
			for i := 3; i < len(line); i += 4 {
				line[i] = 255
			}
		}
		b.parts = append(b.parts, part{x, y, w, h, out})
		if dst != nil && d.full {
			break
		}
	}
	if len(b.parts) == 0 {
		return nil, nil
	}
	d.seq = b.seq
	if d.pending == 0 {
		d.pending = b.seq
	} else {
		d.ahead = b.seq
	}
	d.full, d.painted, d.hasPaint = false, false, false
	clear(d.dirty)
	return b, nil
}

type pngPool struct{ buf *png.EncoderBuffer }

func (p *pngPool) Get() *png.EncoderBuffer  { return p.buf }
func (p *pngPool) Put(b *png.EncoderBuffer) { p.buf = b }

func (b *batch) encode() ([]byte, error) {
	var data []byte
	put := func(n uint32) { data = binary.LittleEndian.AppendUint32(data, n) }
	put(1)
	put(b.epoch)
	put(b.seq)
	put(b.base)
	if b.full {
		put(1)
	} else {
		put(0)
	}
	put(uint32(len(b.parts)))
	enc := png.Encoder{CompressionLevel: png.BestSpeed, BufferPool: &pngPool{}}
	var buf bytes.Buffer
	for _, p := range b.parts {
		put(uint32(p.x))
		put(uint32(p.y))
		put(uint32(p.w))
		put(uint32(p.h))
		buf.Reset()
		img := &image.RGBA{Pix: p.data, Stride: p.w * 4, Rect: image.Rect(0, 0, p.w, p.h)}
		if err := enc.Encode(&buf, img); err != nil {
			return nil, err
		}
		payload := p.data
		if buf.Len() < len(payload) {
			put(1)
			payload = buf.Bytes()
		} else {
			put(0)
		}
		put(uint32(len(payload)))
		data = append(data, payload...)
	}
	return data, nil
}
