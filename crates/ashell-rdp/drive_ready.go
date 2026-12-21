package main

import (
	"crypto/sha256"
	"encoding/binary"
	"strings"
	"unicode/utf16"
)

// Only the synchronous channel pump touches this state. The SDK drive worker
// can already be ahead of an outbound completion, so pin on CREATE and
// invalidate on *requests*, before the worker can see them.
const (
	driveCreate = 0
	driveClose  = 2
	driveWrite  = 4
	driveSet    = 6
	driveMax    = 256 << 20
	drivePins   = 64
)

type driveObject struct{ dev, ino uint64 }
type driveStamp struct {
	driveObject
	size, mtime, mns, ctime, cns uint64
}
type drivePin interface {
	stamp() (driveStamp, bool)
	// The initial writable WinPR fd must remain unique until CLOSE, then
	// disappear. The separate read-only pin prevents inode reuse.
	inspect(closed bool) (driveStamp, bool)
	release()
}
type driveBackend interface {
	lookup(string) (driveObject, bool) // zero object means absent
	pin(string) (drivePin, driveStamp, bool)
	send([]byte) bool
	shutdown()
}
type driveWriter struct {
	name                 string
	pin                  drivePin
	last                 driveStamp
	length, covered      uint64
	empty, bad, closing  bool
	pending              int
	submitted, completed uint64
}
type driveRequest struct {
	major, file, length, class uint32
	offset                     uint64
	order                      uint64
	writer                     *driveWriter
}
type driveObserver struct {
	backend         driveBackend
	pending         map[uint32]driveRequest
	handles         map[uint32]*driveWriter
	issued          map[driveObject]*driveWriter
	device, highest uint32
	seq             uint64
	stopped         bool
}

func newDriveObserver(b driveBackend) *driveObserver {
	return &driveObserver{backend: b, pending: make(map[uint32]driveRequest), handles: make(map[uint32]*driveWriter), issued: make(map[driveObject]*driveWriter)}
}

func (w *driveWriter) discard() {
	if w != nil {
		w.bad = true
		if w.pin != nil {
			w.pin.release()
			w.pin = nil
		}
	}
}

func (d *driveObserver) stop() {
	if d.stopped {
		return
	}
	d.stopped = true
	// EOF is itself revocation, even if the final record did not fit.
	d.backend.shutdown()
	for _, w := range d.handles {
		w.discard()
	}
	for _, w := range d.issued {
		w.discard()
	}
	clear(d.pending)
	clear(d.handles)
	clear(d.issued)
}

// LE u64 sequence, operation (0 reset, 1 invalidate, 2 closed), dev, ino,
// size, mtime(sec,nsec), ctime(sec,nsec), then SHA-256 of the UTF-8 leaf.
// No names, paths, data or peer-selected IDs cross the private socket.
func (d *driveObserver) notify(op uint64, w *driveWriter) {
	if d.stopped {
		return
	}
	var buf [104]byte
	var s driveStamp
	if w != nil {
		s = w.last
		name := sha256.Sum256([]byte(w.name))
		copy(buf[72:], name[:])
	}
	d.seq++
	for i, n := range [...]uint64{d.seq, op, s.dev, s.ino, s.size, s.mtime, s.mns, s.ctime, s.cns} {
		binary.LittleEndian.PutUint64(buf[i*8:], n)
	}
	if d.seq == 0 || !d.backend.send(buf[:]) {
		d.stop()
	}
}

func (d *driveObserver) invalidateAll() {
	for _, r := range d.pending {
		r.writer.discard()
	}
	for _, w := range d.handles {
		w.discard()
	}
	if len(d.issued) > 0 {
		d.notify(0, nil)
	}
	for _, w := range d.issued {
		w.discard()
	}
	clear(d.issued)
}

func (d *driveObserver) invalidate(name string, obj driveObject) bool {
	for id, w := range d.issued {
		if id == obj || w.name == name {
			d.notify(1, w)
			w.discard()
			delete(d.issued, id)
		}
	}
	overlap := false
	for _, r := range d.pending {
		if r.major == driveCreate && r.writer != nil && r.writer.name == name {
			r.writer.discard()
			overlap = true
		}
	}
	for _, w := range d.handles {
		if w != nil && (w.name == name || (obj.ino != 0 && w.last.driveObject == obj)) {
			w.discard()
			if !w.closing {
				overlap = true
			}
		}
	}
	return overlap
}

func driveLeaf(b []byte) string {
	if len(b) < 2 || len(b)%2 != 0 || len(b) > 410 {
		return ""
	}
	units := make([]uint16, len(b)/2)
	for i := range units {
		units[i] = binary.LittleEndian.Uint16(b[i*2:])
	}
	path := strings.TrimSuffix(string(utf16.Decode(units)), "\x00")
	path = strings.TrimPrefix(strings.ReplaceAll(path, "\\", "/"), "/")
	name, ok := strings.CutPrefix(path, "下载/")
	if !ok || name == "" || len(name) > 200 || strings.ContainsAny(name, "/\x00:\ufffd") || strings.HasSuffix(name, ".") || strings.HasSuffix(name, " ") {
		return ""
	}
	return name
}

func drive32(b []byte) uint32 { return binary.LittleEndian.Uint32(b) }
func drive64(b []byte) uint64 { return binary.LittleEndian.Uint64(b) }

func (d *driveObserver) event(kind int, b []byte, total uint64) {
	if d.stopped {
		return
	}
	if len(b) < 16 || uint64(len(b)) > total || drive32(b[4:]) == 0 {
		d.stop()
		return
	}
	if d.device == 0 {
		d.device = drive32(b[4:])
	}
	if drive32(b[4:]) != d.device {
		d.stop()
		return
	}
	switch kind {
	case 1:
		if len(b) < 24 || drive32(b) != 0x49524472 {
			d.stop()
			return
		}
		d.request(b, total)
	case 3: // denied locally before SDK dispatch, no completion follows
		if len(b) != 24 || drive32(b) != 0x49524472 {
			d.stop()
			return
		}
		d.handles[drive32(b[8:])].discard()
	case 2:
		if drive32(b) != 0x49434472 {
			d.stop()
			return
		}
		d.complete(b, total)
	default:
		d.stop()
	}
}

func (d *driveObserver) create(b []byte, total uint64) *driveWriter {
	if len(b) < 56 {
		d.stop()
		return nil
	}
	access, alloc, disp, options := drive32(b[24:]), drive64(b[28:]), drive32(b[44:]), drive32(b[48:])
	writable := access&(0x40000000|2|4) != 0 // FileGetMode in WinPR
	if !writable && disp == 1 && alloc == 0 && options&0x1000 == 0 {
		return nil
	}
	if uint64(len(b)) != total || uint64(drive32(b[52:])) != total-56 {
		d.invalidateAll()
		return nil
	}
	name := driveLeaf(b[56:])
	if name == "" {
		// Unknown aliases, other trees and directory mutations can change the
		// namespace. Never certify them or transfer readiness through a rename.
		d.invalidateAll()
		return nil
	}
	obj, ok := d.backend.lookup(name)
	if !ok {
		d.invalidateAll()
		return nil
	}
	overlap := d.invalidate(name, obj)
	w := &driveWriter{name: name, bad: overlap || !writable || disp > 5 || options&0x1001 != 0 || alloc > driveMax}
	w.last.driveObject = obj
	// OPEN_IF does not distinguish "opened" from "created" in this SDK.
	// Never certify an empty pre-existing object solely from OPEN_IF.
	w.empty = alloc == 0 && (disp == 0 || disp == 2 || disp == 4 || disp == 5)
	return w
}

func (d *driveObserver) request(b []byte, total uint64) {
	id := drive32(b[12:])
	if _, exists := d.pending[id]; exists || len(d.pending) >= 256 {
		d.stop()
		return
	}
	r := driveRequest{major: drive32(b[16:]), file: drive32(b[8:])}
	switch r.major {
	case driveCreate:
		r.writer = d.create(b, total)
	case driveWrite, driveSet, driveClose:
		w, known := d.handles[r.file]
		if !known || (w != nil && w.closing) {
			d.stop()
			return
		}
		r.writer = w
		if r.major == driveClose {
			if total != 24 && total != 56 {
				d.stop()
				return
			}
			if w != nil {
				w.closing = true
				if !w.bad {
					s, ok := w.pin.inspect(false)
					if !ok || (w.pending == 0 && w.last != s) {
						w.discard()
					}
				}
			}
		} else {
			if w == nil {
				d.invalidateAll()
			} else if !w.bad && w.pending == 0 {
				// A later SET_BASIC or a partial overwrite cannot certify an
				// intervening out-of-band change to the same object.
				if current, ok := w.pin.stamp(); !ok || current != w.last {
					w.discard()
				}
			}
			if len(b) < 32 || total < 56 {
				d.stop()
				return
			}
			if r.major == driveWrite {
				if len(b) < 36 {
					d.stop()
					return
				}
				r.length = drive32(b[24:])
				r.offset = drive64(b[28:])
				if total != 56+uint64(r.length) || r.offset > driveMax || uint64(r.length) > driveMax-r.offset {
					w.discard()
				}
			} else {
				r.class = drive32(b[24:])
				r.length = drive32(b[28:])
				if total != 56+uint64(r.length) {
					d.invalidateAll()
				} else {
					switch r.class {
					case 4:
						if r.length != 36 {
							w.discard()
						}
					case 19, 20:
						if r.length != 8 || len(b) < 64 {
							w.discard()
						} else {
							r.offset = drive64(b[56:])
							if r.offset > driveMax {
								w.discard()
							}
						}
					default:
						d.invalidateAll() // includes disposition and rename (even if they later fail)
					}
				}
			}
			if w != nil {
				w.pending++
				w.submitted++
				r.order = w.submitted
			}
		}
	}
	if !d.stopped {
		d.pending[id] = r
	}
}

func (d *driveObserver) complete(b []byte, total uint64) {
	id := drive32(b[8:])
	r, ok := d.pending[id]
	if !ok {
		d.stop()
		return
	}
	delete(d.pending, id)
	success := drive32(b[12:]) == 0
	w := r.writer
	switch r.major {
	case driveCreate:
		if !success {
			return
		}
		if len(b) != 21 || total != 21 || len(d.handles) >= 256 {
			d.stop()
			return
		}
		file := drive32(b[16:])
		// FreeRDP 3.35 assigns increasing device-manager IDs on the drive FIFO.
		if file <= d.highest {
			d.stop()
			return
		}
		d.highest = file
		d.handles[file] = w
		if w == nil || w.bad {
			return
		}
		pins := len(d.issued)
		for _, active := range d.handles {
			if active != nil && active.pin != nil {
				pins++
			}
		}
		if pins >= drivePins {
			w.discard()
			return
		}
		pin, s, valid := d.backend.pin(w.name)
		if !valid {
			w.discard()
			return
		}
		prior := w.last.driveObject
		w.pin, w.last, w.length = pin, s, s.size
		if (prior.ino != 0 && prior != s.driveObject) || d.issued[s.driveObject] != nil {
			d.invalidateAll()
			return
		}
		if s.size > driveMax {
			w.discard()
		}
		for other, v := range d.handles {
			if other != file && v != nil && v.last.driveObject == s.driveObject && !v.closing {
				w.discard()
				v.discard()
			}
		}
	case driveWrite, driveSet:
		if w == nil || w.bad {
			return
		}
		w.pending--
		w.completed++
		if r.order != w.completed {
			// The SDK drive queue is FIFO per handle. Interleaving between
			// files is fine, but a different mutation order is ambiguous.
			w.discard()
			return
		}
		expected := uint64(20)
		if r.major == driveWrite {
			expected++
		}
		if !success || total != expected || uint64(len(b)) != expected || drive32(b[16:]) != r.length {
			w.discard()
			return
		}
		if r.major == driveWrite && r.length > 0 {
			// Require an unbroken prefix of real successful writes. AllocationSize
			// itself writes a zero at EOF and is never evidence of copied content.
			if r.offset > w.covered {
				w.discard()
				return
			}
			w.covered = max(w.covered, r.offset+uint64(r.length))
			w.length = max(w.length, w.covered)
		} else if r.class == 19 || r.class == 20 {
			w.length = r.offset
			w.covered = min(w.covered, w.length)
			w.empty = r.class == 20 && w.length == 0
		}
		if w.pending == 0 {
			// The drive thread may already have closed the SDK handle. The pin
			// itself must still refer to the original, complete object.
			s, valid := w.pin.stamp()
			if !valid || s.size != w.length {
				w.discard()
				return
			}
			w.last = s
		}
	case driveClose:
		delete(d.handles, r.file)
		if w == nil || w.bad {
			return
		}
		if !success || total != 20 || len(b) != 20 || w.pending != 0 || w.covered != w.length || (w.length == 0 && !w.empty) {
			w.discard()
			return
		}
		s, valid := w.pin.inspect(true)
		if !valid || s != w.last || len(d.issued) >= drivePins || d.issued[s.driveObject] != nil {
			w.discard()
			return
		}
		d.issued[s.driveObject] = w
		d.notify(2, w)
	}
}
