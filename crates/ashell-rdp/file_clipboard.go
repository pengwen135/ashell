package main

import (
	"encoding/binary"
	"encoding/json"
	"io"
	"sync/atomic"
	"time"
)

const (
	gotList = iota + 1
	gotBytes
	needList
	needSize
	needRange
	fileFailed
	gotImage
	needImage
)
const (
	stopFiles = iota + 1
	resetFiles
	getList
	offerList
	getSize
	getRange
	answerFile
	rejectSource
	imageRange
	offerImage
)
const (
	waitingText = iota + 1
	fetching
	reviewing
	waitingLists
	offering
	active
)

type fileSnapshot struct {
	revision                     uint32
	to, from                     capability
	transport, published, failed bool
	event                        int
	index, offset, length        uint32
}
type fileWire interface {
	filePoll([]byte) fileSnapshot
	fileAction(rev uint32, op int, index, offset, length uint32, data []byte) int
}

type fileOffer struct {
	id, direction      string
	revision           uint32
	items              []clipItem
	stage              int
	expires, deadline  time.Time
	pending            *fileCommand
	response           []byte
	sized              [fileCount]bool
	lastRequest, calls uint32
	traffic            uint64
}
type filePacket struct {
	epoch uint32
	offer *fileOffer
	kind  string
	body  payload
}

// The reader never waits for the pump. A newer private epoch is an
// out-of-band barrier, even with a full data queue.
type fileClipboard struct {
	to, from bool
	enabled  atomic.Bool
	barrier  atomic.Uint32
	live     atomic.Uint32
	overflow atomic.Bool
	current  atomic.Pointer[fileOffer]
	in       chan *fileCommand
	out      chan filePacket

	// Pump only, including the descriptor and SIZE/RANGE correlation state.
	epoch            uint32
	seen             map[string]bool
	offer            *fileOffer
	scratch          []byte
	previous         fileSnapshot
	disabled         bool
	ended            payload
	negotiatingSince time.Time
	nextState        time.Time
}

func newFileClipboard(c connect) *fileClipboard {
	if !c.FileClipboard || c.FileVersion != 1 || !(c.FileToRemote || c.FileFromRemote) {
		return nil
	}
	return &fileClipboard{to: c.FileToRemote, from: c.FileFromRemote, epoch: 1, seen: make(map[string]bool),
		in: make(chan *fileCommand, 8), out: make(chan filePacket, 8), scratch: make([]byte, fileChunk)}
}
func (f *fileClipboard) ready(p payload) {
	p["fileClipboardVersion"] = 1
	p["fileClipboardMediaVersion"] = 2
	p["fileClipboardToRemote"] = f.to
	p["fileClipboardFromRemote"] = f.from
	f.barrier.Store(1)
	f.enabled.Store(true)
}
func (f *fileClipboard) enqueue(c *fileCommand) {
	if c.kind == "fileClipboardReset" {
		if c.epoch > f.barrier.Load() {
			f.barrier.Store(c.epoch)
		}
		return
	}
	if c.epoch != f.barrier.Load() {
		clear(c.data)
		return
	}
	// Suppress queued payloads even before the next SDK pump.
	if o := f.current.Load(); o != nil && c.kind == "fileClipboardCancel" && o.id == c.id {
		f.current.CompareAndSwap(o, nil)
	}
	select {
	case f.in <- c:
	default:
		clear(c.data)
		f.overflow.Store(true)
	}
}
func (f *fileClipboard) emit(kind string, p payload, o *fileOffer) bool {
	p["epoch"] = f.epoch
	if o != nil {
		p["offerId"] = o.id
	}
	select {
	case f.out <- filePacket{f.epoch, o, kind, p}:
		return true
	default:
		return false
	}
}
func (f *fileClipboard) write(w io.Writer, p filePacket) bool {
	if b, ok := p.body["data"].([]byte); ok {
		defer clear(b)
	}
	valid := func() bool {
		if !f.enabled.Load() || f.barrier.Load() != p.epoch || (p.offer != nil && f.overflow.Load()) {
			return false
		}
		rev := f.live.Load()
		if p.offer != nil {
			return p.offer == f.current.Load() && (rev == 0 || rev == p.offer.revision)
		}
		return p.kind != "fileClipboardState" || rev == 0 || p.body["revision"] == rev
	}
	if !valid() {
		return true
	}
	b, e := json.Marshal(payload{"type": p.kind, "payload": p.body})
	defer clear(b)
	return e == nil && len(b) <= maxJSON && (!valid() || writePacket(w, jsonKind, b) == nil)
}
func (f *fileClipboard) end(d fileWire, reason string) {
	o := f.offer
	if o == nil {
		return
	}
	f.current.Store(nil)
	f.offer = nil
	clear(o.response)
	o.response = nil
	op := stopFiles
	if reason == "failed" && o.direction == fromRemote && o.stage != 0 {
		op = rejectSource
	}
	d.fileAction(o.revision, op, 0, 0, 0, nil)
	p := payload{"offerId": o.id, "reason": reason}
	if !f.emit("fileClipboardEnded", p, nil) {
		// Keep the active offer's terminal event ahead of new work.
		f.ended = p
	}
}
func (f *fileClipboard) stop(d fileWire) {
	f.enabled.Store(false)
	f.current.Store(nil)
	if f.offer != nil {
		clear(f.offer.response)
		f.offer.response = nil
	}
	f.offer = nil
	// Teardown clears delayed data but must not start a negotiation.
	d.fileAction(0, resetFiles, 1, 0, 0, nil)
	clear(f.scratch)
}

func (f *fileClipboard) state(s fileSnapshot, now time.Time) fileSnapshot {
	if s.to == negotiating || s.from == negotiating {
		if f.negotiatingSince.IsZero() {
			f.negotiatingSince = now
		}
		if now.Sub(f.negotiatingSince) >= 10*time.Second {
			if s.to == negotiating {
				s.to = unknown
			}
			if s.from == negotiating {
				s.from = unknown
			}
		}
	} else {
		f.negotiatingSince = time.Time{}
	}
	if f.disabled || !f.to {
		s.to = unknown
		s.transport = false
	}
	if f.disabled || !f.from {
		s.from = unknown
	}
	// Coalesce ownership storms. Authorizations below always use the live revision.
	if (s.revision != f.previous.revision || s.to != f.previous.to || s.from != f.previous.from || s.transport != f.previous.transport) && !now.Before(f.nextState) {
		if f.emit("fileClipboardState", payload{"revision": s.revision, "fileClipboardToRemote": s.to, "fileClipboardFromRemote": s.from, "offerTransportReady": s.transport}, nil) {
			f.previous = s
			f.nextState = now.Add(50 * time.Millisecond)
		}
	}
	return s
}

func (f *fileClipboard) pump(d fileWire, now time.Time) {
	if epoch := f.barrier.Load(); epoch != f.epoch {
		f.end(d, "changed")
		d.fileAction(0, resetFiles, 0, 0, 0, nil)
		f.epoch = epoch
		f.ended = nil
		f.previous = fileSnapshot{}
		f.nextState = time.Time{}
		f.disabled = false
	}
	if f.overflow.Swap(false) {
		f.end(d, "failed")
		f.disabled = true
		f.nextState = time.Time{}
	}
	if f.ended != nil && f.emit("fileClipboardEnded", f.ended, nil) {
		f.ended = nil
	}
	s := f.state(d.filePoll(f.scratch), now)
	if s.event == gotList || s.event == gotBytes {
		defer clear(f.scratch[:s.length])
	}
	if o := f.offer; o != nil {
		switch {
		case o.revision != s.revision:
			if s.failed {
				f.end(d, "failed")
			} else {
				f.end(d, "changed")
			}
		case !now.Before(o.expires):
			f.end(d, "expired")
		case (!o.deadline.IsZero() && !now.Before(o.deadline)) || s.event == fileFailed ||
			(o.direction == toRemote && (!s.canOffer() || (o.stage == active && !s.published))) || (o.direction == fromRemote && s.from != allowed):
			f.end(d, "failed")
		}
	}
	// Process cancels and replacements before responding to peer requests.
	// At most eight commands are inspected and only one block can be sent.
	var next *fileCommand
drain:
	for i := 0; i < cap(f.in); i++ {
		select {
		case c := <-f.in:
			if c.epoch != f.epoch || f.disabled || f.ended != nil {
				clear(c.data)
				continue
			}
			if c.kind == "fileClipboardCancel" {
				if !f.reserve(c.id) {
					f.end(d, "failed")
					continue
				}
				if next != nil && next.id == c.id {
					clear(next.data)
					next = nil
				}
				if f.offer != nil && f.offer.id == c.id {
					f.end(d, "canceled")
				} else {
					f.emit("fileClipboardEnded", payload{"offerId": c.id, "reason": "canceled"}, nil)
				}
				continue
			}
			if c.kind == "fileClipboardPrepare" {
				if f.seen[c.id] {
					continue
				}
				if !f.reserve(c.id) {
					f.end(d, "failed")
					continue
				}
				if next != nil {
					clear(next.data)
				}
				f.end(d, "changed")
				next = c
				continue
			}
			if f.offer == nil || f.offer.id != c.id {
				clear(c.data)
				continue
			}
			if next == nil {
				next = c
			} else {
				// Pipelining a second operation without the first receipt is invalid.
				clear(c.data)
				clear(next.data)
				next = nil
				f.end(d, "failed")
				break drain
			}
		default:
			break drain
		}
	}
	if next != nil {
		defer clear(next.data)
	}
	if f.barrier.Load() != f.epoch || f.overflow.Load() || f.disabled || f.ended != nil || f.current.Load() != f.offer {
		return
	}
	if next != nil && next.kind == "fileClipboardPrepare" {
		f.prepare(d, next, s, now)
		return
	}
	o := f.offer
	if o == nil {
		return
	}
	if o.stage == offering && s.published && s.to == allowed {
		o.stage = active
		o.deadline = time.Time{}
		if !f.emit("fileClipboardOffered", payload{"direction": toRemote}, o) {
			f.end(d, "failed")
			return
		}
	}
	if s.event != 0 {
		if !f.event(d, s, now) {
			f.end(d, "failed")
		}
		return
	}
	if next != nil && o.id == next.id {
		if !f.command(d, next, now) {
			f.end(d, "failed")
			return
		}
	}
	if o.stage == waitingText || o.stage == waitingLists {
		if !f.begin(d) {
			f.end(d, "failed")
		}
	}
}

func (f *fileClipboard) reserve(id string) bool {
	if f.seen[id] {
		return true
	}
	if len(f.seen) >= 4096 {
		f.disabled = true
		f.emit("fileClipboardEnded", payload{"offerId": id, "reason": "failed"}, nil)
		return false
	}
	f.seen[id] = true
	return true
}

// The private protocol can attempt a user-confirmed offer after explicit
// file-stream negotiation. It cannot pre-authorize a server policy.
func (s fileSnapshot) canOffer() bool {
	return s.transport && (s.to == allowed || s.to == unknown)
}
func (f *fileClipboard) prepare(d fileWire, c *fileCommand, s fileSnapshot, now time.Time) {
	o := &fileOffer{id: c.id, direction: c.direction, revision: c.revision, items: c.items, expires: now.Add(time.Minute)}
	f.offer = o
	f.current.Store(o)
	if s.revision != c.revision || (c.direction == toRemote && !s.canOffer()) || (c.direction == fromRemote && s.from != allowed) {
		f.end(d, "failed")
		return
	}
	if c.direction == toRemote {
		if !validItems(c.items) || !f.review(now) {
			f.end(d, "failed")
		}
	} else {
		o.stage = waitingText
		o.deadline = now.Add(10 * time.Second)
		if !f.begin(d) {
			f.end(d, "failed")
		}
	}
}
func (f *fileClipboard) review(now time.Time) bool {
	o := f.offer
	o.stage = reviewing
	o.deadline = time.Time{}
	o.expires = now.Add(time.Minute)
	return f.emit("fileClipboardPrepared", payload{"revision": o.revision, "direction": o.direction, "items": o.items}, o)
}
func (f *fileClipboard) begin(d fileWire) bool {
	o := f.offer
	op, stage := getList, fetching
	if o.stage == waitingLists {
		op, stage = offerList, offering
		if len(o.items) == 1 && o.items[0].Kind == clipDIB {
			op = offerImage
		}
	}
	switch d.fileAction(o.revision, op, 0, 0, 0, nil) {
	case -1:
		return true
	case 1:
		o.stage = stage
		return true
	}
	return false
}

func (o *fileOffer) charge(n uint32) bool {
	o.calls++
	o.traffic += uint64(n)
	return o.calls <= 65536 && o.traffic <= 2*fileTotal
}

// A peer IStream read can span several private reads. Keep one deadline
// and one stream response, with a fresh request ID and budget per block.
func (f *fileClipboard) readBlock(index, offset, remaining uint32) bool {
	o := f.offer
	n := min(remaining, fileChunk)
	if !o.charge(n) {
		return false
	}
	o.lastRequest++
	o.pending = &fileCommand{request: o.lastRequest, index: index, offset: offset, length: n}
	return f.emit("fileClipboardRead", o.pending.fields(), o)
}

func (f *fileClipboard) command(d fileWire, c *fileCommand, now time.Time) bool {
	o := f.offer
	switch c.kind {
	case "fileClipboardCommit":
		if o.stage != reviewing || c.direction != o.direction || c.revision != o.revision {
			return false
		}
		o.expires = now.Add(5 * time.Minute)
		if o.direction == toRemote {
			o.stage = waitingLists
			o.deadline = now.Add(10 * time.Second)
			return true
		}
		o.stage = active
		// Rust still has to publish the local clipboard and verify ownership.
		return f.emit("fileClipboardReadable", payload{"direction": fromRemote}, o)
	case "fileClipboardRead":
		if o.stage != active || o.direction != fromRemote || o.pending != nil || c.request <= o.lastRequest ||
			int(c.index) >= len(o.items) || !o.charge(c.length) {
			return false
		}
		size := o.items[c.index].Size
		if uint64(c.offset)+uint64(c.length) > size || (c.length == 0 && size != 0) {
			return false
		}
		o.lastRequest = c.request
		o.pending = c
		o.deadline = now.Add(10 * time.Second)
		if o.items[c.index].Kind == clipDIB {
			return d.fileAction(o.revision, imageRange, c.index, c.offset, c.length, nil) == 1
		}
		if !o.sized[c.index] {
			return d.fileAction(o.revision, getSize, c.index, 0, 8, nil) == 1
		}
		return f.rangeOrEmpty(d)
	case "fileClipboardData":
		q := o.pending
		if o.stage != active || o.direction != toRemote || q == nil || c.request != q.request ||
			c.index != q.index || c.offset != q.offset || c.length != q.length || len(c.data) != int(q.length) {
			return false
		}
		data := c.data
		if o.response != nil {
			o.response = append(o.response, data...)
			if remaining := cap(o.response) - len(o.response); remaining > 0 {
				return f.readBlock(q.index, q.offset+q.length, uint32(remaining))
			}
			data = o.response
			o.response = nil
			defer clear(data)
		}
		o.pending = nil
		o.deadline = time.Time{}
		return d.fileAction(o.revision, answerFile, 0, 0, 0, data) == 1
	}
	return false
}

func (f *fileClipboard) rangeOrEmpty(d fileWire) bool {
	o := f.offer
	q := o.pending
	if q.length == 0 {
		return f.deliver([]byte{})
	}
	return d.fileAction(o.revision, getRange, q.index, q.offset, q.length, nil) == 1
}
func (f *fileClipboard) deliver(b []byte) bool {
	o := f.offer
	q := o.pending
	o.pending = nil
	o.deadline = time.Time{}
	p := q.fields()
	p["data"] = b
	if !f.emit("fileClipboardData", p, o) {
		clear(b)
		return false
	}
	return true
}
func (c *fileCommand) fields() payload {
	return payload{"requestId": c.request, "index": c.index, "offset": c.offset, "length": c.length}
}

func (f *fileClipboard) event(d fileWire, s fileSnapshot, now time.Time) bool {
	o := f.offer
	if o.direction == fromRemote {
		if o.stage == fetching && s.event == gotImage {
			o.items = []clipItem{{Name: "clipboard.dib", Size: uint64(s.length), Kind: clipDIB}}
			return validItems(o.items) && f.review(now)
		}
		if o.stage == fetching && s.event == gotList {
			o.items = decodeDescriptors(f.scratch[:s.length])
			return o.items != nil && f.review(now)
		}
		q := o.pending
		if o.stage != active || q == nil || s.event != gotBytes {
			return false
		}
		if o.items[q.index].Kind != clipDIB && !o.sized[q.index] {
			if s.length != 8 || binary.LittleEndian.Uint64(f.scratch) != o.items[q.index].Size {
				return false
			}
			o.sized[q.index] = true
			return f.rangeOrEmpty(d)
		}
		if s.length != q.length {
			return false
		}
		b := make([]byte, s.length)
		copy(b, f.scratch)
		return f.deliver(b)
	}
	if o.stage != active || !s.published || o.pending != nil {
		return false
	}
	if s.event == needList {
		b := encodeDescriptors(o.items)
		defer clear(b)
		return o.charge(uint32(len(b))) && d.fileAction(o.revision, answerFile, 0, 0, 0, b) == 1
	}
	if s.event == needImage {
		if len(o.items) != 1 || o.items[0].Kind != clipDIB {
			return false
		}
		return f.startRead(0, 0, uint32(o.items[0].Size), now)
	}
	if int(s.index) >= len(o.items) {
		return false
	}
	size := uint32(o.items[s.index].Size)
	switch s.event {
	case needSize:
		if s.length != 8 || s.offset != 0 || !o.charge(8) {
			return false
		}
		var b [8]byte
		binary.LittleEndian.PutUint64(b[:], uint64(size))
		return d.fileAction(o.revision, answerFile, 0, 0, 0, b[:]) == 1
	case needRange:
		if s.offset > size {
			return false
		}
		n := min(s.length, size-s.offset)
		if n == 0 {
			return o.charge(0) && d.fileAction(o.revision, answerFile, 0, 0, 0, nil) == 1
		}
		if n > 4<<20 {
			return false
		}
		return f.startRead(s.index, s.offset, n, now)
	}
	return false
}

func (f *fileClipboard) startRead(index, offset, n uint32, now time.Time) bool {
	o := f.offer
	if n > fileChunk {
		o.response = make([]byte, 0, n)
	}
	o.deadline = now.Add(10 * time.Second)
	return f.readBlock(index, offset, n)
}
