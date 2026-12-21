package main

import (
	"encoding/binary"
	"encoding/json"
	"io"
	"sync"
	"sync/atomic"
	"time"
)

// Only the SDK pump owns handles, task and budgets. The private pipe
// reader/writer exchange at most one result and never wait for the pump.
type directoryMapping struct {
	grant            mappingGrant
	enabled, stopped atomic.Bool
	sent             atomic.Uint32
	mu               sync.Mutex
	result           *mappingResult
	out              chan mappingPacket
	handles          map[uint32]mappingHandle
	task             *mappingTask
	state            capability
	terminal         bool
	negotiateUntil   time.Time
	bytes            uint64
	entries, last    uint32
}
type mappingPacket struct {
	serial  uint32
	until   time.Time
	retired bool
	data    []byte
}
type mappingDevice interface {
	mapPoll() (mappingIRP, capability, bool)
	mapReply(uint32, uint32, []byte) bool
	mapStop()
}

func newMapping(g *mappingGrant) *directoryMapping {
	if g == nil || !g.valid() {
		return nil
	}
	// At most unknown -> negotiating -> allowed -> retired, plus one request.
	return &directoryMapping{grant: *g, out: make(chan mappingPacket, 5), handles: make(map[uint32]mappingHandle)}
}

func (m *directoryMapping) queue(kind string, p payload, t *mappingTask, retired bool) bool {
	if m.grant.creates() {
		p["writeScope"] = createScope
		if t != nil {
			p["expiresMs"] = t.until.UnixMilli()
		}
	}
	b, err := json.Marshal(payload{"type": kind, "payload": p})
	if err != nil || len(b) > 96<<10 {
		return false
	}
	item := mappingPacket{data: b, retired: retired}
	if t != nil {
		item.serial = t.serial
		item.until = t.until
	}
	select {
	case m.out <- item:
		return true
	default:
		clear(b)
		return false
	}
}

func (m *directoryMapping) write(w io.Writer, p mappingPacket) bool {
	defer clear(p.data)
	if !p.retired && m.stopped.Load() {
		return true
	}
	if p.serial != 0 {
		if !time.Now().Before(p.until) || !m.sent.CompareAndSwap(0, p.serial) {
			m.stopped.Store(true)
			return true
		}
		if m.stopped.Load() {
			return true
		}
	}
	return writePacket(w, jsonKind, p.data) == nil
}

// False requests an immediate session disconnect. An old generation can
// neither end this lease nor complete a request in a later connection.
func (m *directoryMapping) accept(r *mappingResult) bool {
	if r.epoch != m.grant.Epoch {
		clear(r.data)
		return true
	}
	if r.revoke || r.scope != m.grant.WriteScope {
		clear(r.data)
		m.stopped.Store(true)
		return false
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.stopped.Load() || !m.sent.CompareAndSwap(r.request, 0) || m.result != nil {
		clear(r.data)
		return true
	}
	m.result = r
	return true
}
func (m *directoryMapping) take() *mappingResult {
	m.mu.Lock()
	defer m.mu.Unlock()
	r := m.result
	m.result = nil
	return r
}

func (m *directoryMapping) stop(d mappingDevice) {
	m.stopped.Store(true)
	m.sent.Store(0)
	d.mapStop()
	if r := m.take(); r != nil {
		clear(r.data)
	}
	m.task = nil
	clear(m.handles)
}

func (m *directoryMapping) retire(d mappingDevice, state capability) {
	m.stop(d)
	if state != denied {
		state = unknown
	}
	m.terminal = true
	m.state = state
	m.queue("directoryMappingState", payload{"epoch": m.grant.Epoch, "state": state, "retired": true}, nil, true)
}

func (m *directoryMapping) pump(d mappingDevice, now time.Time) {
	if m.terminal {
		return
	}
	q, state, retired := d.mapPoll()
	if retired || state == denied || m.stopped.Load() {
		m.retire(d, state)
		return
	}
	if m.state != allowed && !m.negotiateUntil.IsZero() && !now.Before(m.negotiateUntil) {
		m.retire(d, unknown)
		return
	}
	if state != m.state {
		if m.state == allowed || m.state == negotiating && state != allowed ||
			!m.queue("directoryMappingState", payload{"epoch": m.grant.Epoch, "state": state, "retired": false}, nil, false) {
			m.retire(d, unknown)
			return
		}
		m.state = state
	}
	if state != allowed {
		if m.negotiateUntil.IsZero() {
			m.negotiateUntil = now.Add(30 * time.Second)
		}
		return
	}
	if t := m.task; t != nil {
		if q.serial != t.serial || !now.Before(t.until) {
			m.retire(d, unknown)
			return
		}
		r := m.take()
		if r == nil {
			return
		}
		data, status, ok := m.complete(t, r)
		clear(r.data)
		m.task = nil
		if !ok || m.stopped.Load() || !d.mapReply(q.serial, status, data) {
			m.retire(d, unknown)
		}
		clear(data)
		return
	}
	if q.serial == 0 {
		return
	}
	if q.serial <= m.last || q.serial > mappingMaxRequests || !now.Before(q.until) {
		m.retire(d, unknown)
		return
	}
	m.last = q.serial
	task, p, status := m.translate(q)
	if status != 0 {
		if !d.mapReply(q.serial, status, nil) {
			m.retire(d, unknown)
		}
		return
	}
	m.task = task
	if !m.queue("directoryMappingRequest", p, task, false) {
		m.retire(d, unknown)
	}
}

func (m *directoryMapping) complete(t *mappingTask, r *mappingResult) ([]byte, uint32, bool) {
	if r.epoch != m.grant.Epoch || r.request != t.serial || r.handle != t.handle || r.op != t.op {
		return nil, 0, false
	}
	h, exists := m.handles[t.handle]
	if r.scope != m.grant.WriteScope || exists == (t.op == "open" || t.op == "create") {
		return nil, 0, false
	}
	if r.status != "ok" {
		if t.op == "close" {
			return nil, 0, false
		}
		if r.status == "changed" || h.writer {
			delete(m.handles, t.handle)
		}
		if r.status == "end" && t.op == "list" {
			h.pattern = ""
			m.handles[t.handle] = h
			return nil, ntEnd, true
		}
		status := map[string]uint32{"denied": ntDenied, "notFound": ntMissing, "changed": ntHandle, "limit": ntLimit, "io": ntFail, "conflict": ntCollision, "unconfirmed": ntFail}[r.status]
		return nil, status, status != 0
	}
	switch t.op {
	case "create":
		m.handles[t.handle] = t.opened
		b := make([]byte, 5)
		binary.LittleEndian.PutUint32(b, t.handle)
		b[4] = 2 // FILE_CREATED, still private until CLOSE
		return b, 0, true
	case "write", "allocate", "expect":
		m.handles[t.handle] = t.opened
		if t.op == "expect" || t.op == "allocate" {
			return []byte{8, 0, 0, 0}, 0, true
		}
		b := make([]byte, 5)
		binary.LittleEndian.PutUint32(b, t.length)
		return b, 0, true
	case "abort":
		delete(m.handles, t.handle)
		return nil, ntDenied, true
	case "finish":
		delete(m.handles, t.handle)
		return make([]byte, 4), 0, true
	case "open":
		if (t.kind == "directory" && !r.meta.directory) || (t.kind == "file" && r.meta.directory) {
			return nil, 0, false
		}
		t.opened.meta = r.meta
		m.handles[t.handle] = t.opened
		b := make([]byte, 5)
		binary.LittleEndian.PutUint32(b, t.handle)
		b[4] = 1 // FILE_OPENED
		return b, 0, true
	case "close":
		delete(m.handles, t.handle)
		return make([]byte, 4), 0, true
	case "read":
		if len(r.data) != int(t.length) || uint64(len(r.data)) > mappingMaxBytes-m.bytes {
			return nil, 0, false
		}
		m.bytes += uint64(len(r.data))
		b := mapBlock(len(r.data))
		copy(b[4:], r.data)
		return b, 0, true
	case "stat":
		if h.meta != r.meta {
			return nil, 0, false
		}
		if t.major == mapVolume {
			b := mappingVolume(t.class)
			if m.grant.creates() {
				mappingCreateVolume(t.class, b)
			}
			return b, 0, b != nil
		}
		b := r.meta.info(t.class)
		if m.grant.creates() && (t.class == 4 || t.class == 35) {
			offset := 36 // FileBasicInformation follows four timestamps
			if t.class == 35 {
				offset = 4 // FileAttributeTagInformation starts with attributes
			}
			if h.meta.directory {
				binary.LittleEndian.PutUint32(b[offset:], 0x10)
			} else if h.writer {
				binary.LittleEndian.PutUint32(b[offset:], 0x80)
			}
		}
		return b, 0, b != nil
	case "list":
		if t.pattern != "*" && r.name != t.pattern || !mappingName(r.name) || m.entries >= mappingMaxEntries {
			return nil, 0, false
		}
		m.entries++
		h.pattern = t.pattern
		m.handles[t.handle] = h
		b := r.meta.entry(t.class, r.name)
		if m.grant.creates() && r.meta.directory && t.class != 12 {
			b[60] = 0x10
		}
		return b, 0, b != nil
	}
	return nil, 0, false
}
