package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"strings"
	"testing"
	"time"
)

func createGrant() *mappingGrant {
	return &mappingGrant{Version: 2, Mode: "readWrite", Epoch: 7, RemoteName: "AShellDir", WriteScope: createScope}
}

func TestCreateFilesPrivateGrantRequiresVersionModeAndScope(t *testing.T) {
	raw, _ := json.Marshal(createGrant())
	connect := func(v string) (connect, error) {
		return parseConnect([]byte(strings.TrimSuffix(initial, "}}") + ",\"directoryMapping\":" + v + "}}"))
	}
	c, err := connect(string(raw))
	if err != nil || c.Mapping == nil || *c.Mapping != *createGrant() || c.DrivePath != "" || c.FileClipboard {
		t.Fatal("isolated create grant")
	}
	for _, bad := range []string{
		strings.Replace(string(raw), "readWrite", "readOnly", 1),
		strings.Replace(string(raw), "createFiles", "", 1),
		strings.Replace(string(raw), "createFiles", "write", 1),
		strings.Replace(string(raw), "2", "1", 1),
		strings.Replace(string(raw), "\"createFiles\"", "true", 1),
		strings.Replace(string(raw), "\"createFiles\"", "\"createFiles\",\"writeScope\":\"createFiles\"", 1),
		strings.Replace(string(raw), ",\"writeScope\":\"createFiles\"", "", 1),
	} {
		if _, err := connect(bad); err == nil {
			t.Fatal("invalid grant accepted")
		}
	}
	if newMapping(testGrant()).accept(&mappingResult{epoch: 7, scope: createScope}) ||
		newMapping(createGrant()).accept(&mappingResult{epoch: 7}) {
		t.Fatal("cross-mode result")
	}
}

func createRequest(id uint32, name string, n uint64) mappingIRP {
	q := mappingOpenIRP(id, name)
	le := binary.LittleEndian
	le.PutUint32(q.body, 0x40100002)
	le.PutUint64(q.body[4:], n)
	le.PutUint32(q.body[20:], 2)
	le.PutUint32(q.body[24:], 0x60)
	return q
}

func writeRequest(id, h uint32, offset uint64, b []byte) mappingIRP {
	q := mappingIRP{major: mapWrite, file: h, serial: id, body: append(make([]byte, 32), b...), until: time.Now().Add(10 * time.Second)}
	binary.LittleEndian.PutUint32(q.body, uint32(len(b)))
	binary.LittleEndian.PutUint64(q.body[4:], offset)
	return q
}

func writerCommand(id, h, major uint32) mappingIRP {
	return mappingIRP{major: major, file: h, serial: id, body: make([]byte, 32), until: time.Now().Add(10 * time.Second)}
}

func createRound(t *testing.T, m *directoryMapping, d *mappingMock, q mappingIRP, op, status string) payload {
	t.Helper()
	req := taskPacket(t, m, d, q)
	if req["writeScope"] != createScope || req["op"] != op || req["expiresMs"] != float64(q.until.UnixMilli()) {
		t.Fatal("scope, operation or deadline")
	}
	taskResult(t, m, d, req, payload{"status": status, "writeScope": createScope})
	return req
}

func TestCreateFilesEmptyAndChunkedCloseOnly(t *testing.T) {
	m, d := newMapping(createGrant()), &mappingMock{state: allowed}
	createRound(t, m, d, createRequest(1, "子目录\\空", 0), "create", "ok")
	h := binary.LittleEndian.Uint32(d.data)
	if h != 0x40000001 || d.data[4] != 2 {
		t.Fatal("create")
	}
	if p := createRound(t, m, d, writerCommand(2, h, mapClose), "finish", "ok"); p["size"] != float64(0) || len(m.handles) != 0 || d.status != 0 {
		t.Fatal("empty close")
	}
	createRound(t, m, d, createRequest(3, "two", 65537), "create", "ok")
	h = binary.LittleEndian.Uint32(d.data)
	createRound(t, m, d, writeRequest(4, h, 0, bytes.Repeat([]byte{1}, 65536)), "write", "ok")
	if len(d.data) != 5 || binary.LittleEndian.Uint32(d.data) != 65536 || d.data[4] != 0 {
		t.Fatal("write completion")
	}
	if p := createRound(t, m, d, writeRequest(5, h, 65536, []byte{2}), "write", "ok"); p["data"] != "Ag==" {
		t.Fatal("payload")
	}
	q := writerCommand(6, h, mapSet)
	q.body = append(q.body, make([]byte, 8)...)
	binary.LittleEndian.PutUint32(q.body, 20)
	binary.LittleEndian.PutUint32(q.body[4:], 8)
	binary.LittleEndian.PutUint64(q.body[32:], 65537)
	createRound(t, m, d, q, "expect", "ok")
	if p := createRound(t, m, d, writerCommand(7, h, mapClose), "finish", "conflict"); p["size"] != float64(65537) || d.status != ntCollision || len(m.handles) != 0 {
		t.Fatal("late conflict")
	}
	createRound(t, m, d, createRequest(8, "two", 0), "create", "conflict")
	if d.status != ntCollision || len(m.handles) != 0 {
		t.Fatal("early conflict")
	}
	createRound(t, m, d, createRequest(9, "unknown", 0), "create", "ok")
	createRound(t, m, d, writerCommand(10, 0x40000009, mapClose), "finish", "unconfirmed")
	if d.status == 0 || len(m.handles) != 0 {
		t.Fatal("ambiguous publication")
	}
}

func TestCreateFilesNoExistingMutationOrPrefixCommit(t *testing.T) {
	m := newMapping(createGrant())
	for _, bad := range [][2]uint32{{0, 0x40010002}, {0, 0x10000000}, {12, 16}, {20, 0}, {20, 3}, {20, 4}, {20, 5}, {24, 1}, {24, 0x1000}, {24, 0x200000}} {
		q := createRequest(1, "x", 0)
		binary.LittleEndian.PutUint32(q.body[bad[0]:], bad[1])
		if _, _, s := m.translate(q); s == 0 {
			t.Fatal("mutation")
		}
	}
	for _, name := range []string{"", ".ssh\\key", "..\\file", "a:b", "x.lnk", "autorun.inf", "desktop.ini", "con"} {
		if _, _, s := m.translate(createRequest(1, name, 0)); s == 0 {
			t.Fatal("unsafe create")
		}
	}
	if _, _, s := newMapping(testGrant()).translate(createRequest(1, "x", 0)); s == 0 {
		t.Fatal("v1 upgraded")
	}
	if _, _, s := m.translate(createRequest(1, "x", mappingMaxFile+1)); s != ntLimit {
		t.Fatal("quota")
	}
	const h = 0x40000001
	for _, bad := range []mappingIRP{
		writerCommand(2, h, mapClose), writerCommand(2, h, mapSet), writerCommand(2, h, 14),
		writeRequest(2, h, 1, []byte{1}), writeRequest(2, h, 0, []byte{1, 2}), writeRequest(2, h, 0, nil),
	} {
		m, d := newMapping(createGrant()), &mappingMock{state: allowed}
		createRound(t, m, d, createRequest(1, "pending", 1), "create", "ok")
		createRound(t, m, d, bad, "abort", "ok")
		if d.status == 0 || len(m.handles) != 0 {
			t.Fatal("abort")
		}
		if _, _, s := m.translate(writerCommand(3, h, mapClose)); s != ntHandle {
			t.Fatal("reused failed writer")
		}
	}
}

func TestCreateFilesRetireDropsQueuedCloseWithoutAffectingOtherSession(t *testing.T) {
	a, b := newMapping(createGrant()), newMapping(createGrant())
	d, e := &mappingMock{state: allowed}, &mappingMock{state: allowed}
	createRound(t, a, d, createRequest(1, "same", 0), "create", "ok")
	createRound(t, b, e, createRequest(1, "same", 0), "create", "ok")
	d.q = writerCommand(2, 0x40000001, mapClose)
	a.pump(d, time.Now())
	pkt := <-a.out
	if a.accept(&mappingResult{epoch: 7, revoke: true, scope: createScope}) {
		t.Fatal("revoke")
	}
	var pipe bytes.Buffer
	if !a.write(&pipe, pkt) || pipe.Len() != 0 {
		t.Fatal("retired close escaped")
	}
	a.pump(d, time.Now())
	if len(a.handles) != 0 || !a.terminal {
		t.Fatal("leaked writer")
	}
	createRound(t, b, e, writerCommand(2, 0x40000001, mapClose), "finish", "ok")
	if e.status != 0 {
		t.Fatal("cross-session revoke")
	}
}

func TestMappingAttributeTagAndBasic(t *testing.T) {
	for _, tc := range []struct {
		dir, writer bool
		attr        uint32
	}{{true, false, 0x10}, {false, true, 0x80}, {false, false, 1}} {
		m := newMapping(createGrant())
		meta := mappingMeta{directory: tc.dir}
		m.handles[1] = mappingHandle{writer: tc.writer, meta: meta}
		for class, offset := range map[uint32]int{4: 36, 35: 4} {
			q := &mappingTask{serial: 2, handle: 1, op: "stat", major: mapQuery, class: class}
			r := &mappingResult{epoch: 7, request: 2, handle: 1, op: "stat", scope: createScope, status: "ok", meta: meta}
			b, status, ok := m.complete(q, r)
			if !ok || status != 0 || binary.LittleEndian.Uint32(b[offset:]) != tc.attr {
				t.Fatal("attribute offset")
			}
			if class == 35 && (len(b) != 12 || binary.LittleEndian.Uint32(b[8:]) != 0) {
				t.Fatal("spurious reparse tag")
			}
		}
	}
}

func TestRoundedAllocationNeedsFinalSizeOrFullWrite(t *testing.T) {
	const h = 0x40000001
	set := func(id, class uint32, n uint64) mappingIRP {
		q := writerCommand(id, h, mapSet)
		q.body = append(q.body, make([]byte, 8)...)
		binary.LittleEndian.PutUint32(q.body, class)
		binary.LittleEndian.PutUint32(q.body[4:], 8)
		binary.LittleEndian.PutUint64(q.body[32:], n)
		return q
	}
	for _, explicit := range []bool{false, true} {
		m, d := newMapping(createGrant()), &mappingMock{state: allowed}
		createRound(t, m, d, createRequest(1, "rounded", 0), "create", "ok")
		createRound(t, m, d, set(2, 19, 4096), "allocate", "ok")
		createRound(t, m, d, writeRequest(3, h, 0, []byte{1}), "write", "ok")
		if !explicit {
			createRound(t, m, d, writerCommand(4, h, mapClose), "abort", "ok")
			if d.status == 0 {
				t.Fatal("prefix committed")
			}
		} else {
			createRound(t, m, d, set(4, 20, 1), "expect", "ok")
			createRound(t, m, d, writerCommand(5, h, mapClose), "finish", "ok")
			if d.status != 0 {
				t.Fatal("exact EOF")
			}
		}
	}
}
