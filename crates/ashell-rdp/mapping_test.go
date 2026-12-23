package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"slices"
	"strings"
	"testing"
	"time"
)

func testGrant() *mappingGrant {
	return &mappingGrant{Version: 1, Epoch: 7, Mode: "readOnly", RemoteName: "AShellDir"}
}

func TestMappingStrictOptInAndLegacy(t *testing.T) {
	base := strings.TrimSuffix(initial, "}}")
	legacy, err := parseConnect([]byte(initial))
	if err != nil || legacy.Mapping != nil || newMapping(legacy.Mapping) != nil {
		t.Fatal("legacy")
	}
	raw := "{\"version\":1,\"epoch\":7,\"mode\":\"readOnly\",\"remoteName\":\"AShellDir\"}"
	for _, extra := range []string{"", ",\"drivePath\":\"synthetic\""} {
		c, err := parseConnect([]byte(base + extra + ",\"directoryMapping\":" + raw + "}}"))
		if err != nil || c.Mapping == nil || *c.Mapping != *testGrant() || c.FileClipboard || c.TextClipboard || (c.DrivePath != "") != (extra != "") {
			t.Fatal("independent grant")
		}
	}
	for _, bad := range []string{
		"null", "true", "{}", strings.Replace(raw, "readOnly", "readWrite", 1), strings.Replace(raw, "AShellDir", "ASHDIR", 1),
		strings.Replace(raw, "7", "0", 1), strings.Replace(raw, "1", "2", 1), strings.Replace(raw, "1", "\"1\"", 1),
		strings.Replace(raw, "7", "7,\"epoch\":8", 1), strings.Replace(raw, "7", "7,\"path\":\"secret\"", 1),
		strings.Replace(raw, "7", "7,\"mappingId\":\"secret\"", 1), strings.Replace(raw, "\"mode\":\"readOnly\",", "", 1),
		raw + ",\"directoryMapping\":" + raw,
	} {
		if _, err := parseConnect([]byte(base + ",\"directoryMapping\":" + bad + "}}")); err == nil {
			t.Fatal("unexpected mapping grant")
		}
	}
	if newMapping(&mappingGrant{Version: 1, Epoch: 1, RemoteName: "AShellDir", Mode: "readWrite"}) != nil {
		t.Fatal("write capability")
	}
}

func mappingOpenIRP(serial uint32, path string) mappingIRP {
	b := append(make([]byte, 32), mappingWide(path+"\x00")...)
	le := binary.LittleEndian
	le.PutUint32(b, 0x100001)
	le.PutUint32(b[16:], 3)
	le.PutUint32(b[20:], 1)
	le.PutUint32(b[24:], 0x20)
	le.PutUint32(b[28:], uint32(len(b)-32))
	return mappingIRP{serial: serial, body: b, until: time.Now().Add(10 * time.Second)}
}

func TestMappingExplorerReadOnly(t *testing.T) {
	m := newMapping(testGrant())
	le := binary.LittleEndian
	for _, path := range []string{"", "\\", "\\sub\\"} {
		q := mappingOpenIRP(1, path)
		le.PutUint64(q.body[4:], ^uint64(0))
		le.PutUint32(q.body[24:], 0x4021)
		task, p, status := m.translate(q)
		if status != 0 || task.kind != "directory" || p["readable"] != true ||
			len(p["components"].([]string)) != strings.Count(path, "sub") {
			t.Fatal("directory open", path)
		}
		for _, bad := range [][2]uint32{{0, 0x100003}, {20, 3}, {24, 0x5021}, {24, 0x204021}} {
			b := bytes.Clone(q.body)
			le.PutUint32(b[bad[0]:], bad[1])
			invalid := q
			invalid.body = b
			if _, _, status := m.translate(invalid); status != ntDenied {
				t.Fatal("privileged open", bad)
			}
		}
	}
	for _, path := range []string{"\\\\", "\\sub\\\\", "\\..\\", "\\\\host\\share\\"} {
		q := mappingOpenIRP(1, path)
		le.PutUint32(q.body[24:], 0x4021)
		if _, _, status := m.translate(q); status != ntDenied {
			t.Fatal("ambiguous path", path)
		}
	}
	m.handles[1] = mappingHandle{readable: true, path: []string{"sub"}, meta: mappingMeta{directory: true}}
	q := mappingIRP{major: mapDirectory, minor: 1, file: 1, serial: 2}
	q.body = append(make([]byte, 32), mappingWide("\\sub\\*\x00")...)
	le.PutUint32(q.body, 3)
	q.body[4] = 1
	le.PutUint32(q.body[5:], uint32(len(q.body)-32))
	if task, _, status := m.translate(q); status != 0 || task.pattern != "*" {
		t.Fatal("subdirectory enumeration")
	}
	q.minor, q.body = 2, make([]byte, 32)
	if task, _, status := m.translate(q); task != nil || status != 0xc00000bb {
		t.Fatal("notification is unsupported, directory access remains valid")
	}
	open := mappingOpenIRP(3, "\\sub\\a.txt")
	le.PutUint32(open.body[24:], 0x60)
	le.PutUint64(open.body[4:], ^uint64(0))
	task, _, status := m.translate(open)
	if status != 0 || task.kind != "file" || !task.opened.readable {
		t.Fatal("existing file")
	}
}

func TestMappingRejectsMutationsAndAmbiguousNames(t *testing.T) {
	m := newMapping(testGrant())
	for _, path := range []string{"C:\\a", "\\\\machine\\dir", "\\\\?\\C:\\a", "\\??\\x", "\\x\\..\\a", ".", "\\..", "a\\\\b", "/x", "x/y", "a:b", "x. ", "x.", "nul.txt", "COM1", "a\x00b", "a.lnk", "x.desktop", strings.Repeat("x\\", 32) + "x"} {
		if task, _, status := m.translate(mappingOpenIRP(1, path)); task != nil || status == 0 {
			t.Fatal("unsafe name")
		}
	}
	for _, bad := range [][2]uint32{
		{0, 2}, {0, 4}, {0, 0x10}, {0, 0x40}, {0, 0x100}, {0, 0x10000}, {0, 0x40000}, {0, 0x80000}, {0, 0x02000000}, {0, 0x10000000}, {0, 0x40000000},
		{4, 1}, {8, 1}, {12, 0x400}, {16, 8}, {20, 0}, {20, 2}, {20, 3}, {20, 4}, {20, 5}, {24, 0x1000}, {24, 0x2000}, {24, 0x4000}, {24, 0x200000}, {28, 1},
	} {
		q := mappingOpenIRP(1, "ok")
		binary.LittleEndian.PutUint32(q.body[bad[0]:], bad[1])
		if _, _, status := m.translate(q); status != ntDenied {
			t.Fatalf("offset/value %x", bad)
		}
	}
	for _, b := range [][]byte{{1}, {0, 0xd8}, {0, 0xdc}, {0, 0, 0, 0}} {
		if _, ok := mappingUTF16(b); ok {
			t.Fatal("lossy decode")
		}
	}
	m.handles[1] = mappingHandle{readable: true}
	for _, major := range []uint32{4, 6, 11, 14, 17, 0xffff} {
		if _, _, status := m.translate(mappingIRP{major: major, file: 1, serial: 3, body: make([]byte, 32)}); status != ntDenied {
			t.Fatal("write/control op")
		}
	}
	for _, pattern := range []string{"\\other\\*", "\\..\\*", "\\\\machine\\*", "a:b", "?", "\\a\\\\*"} {
		if _, ok := mappingPattern(pattern, []string{"a"}); ok {
			t.Fatal("unsafe pattern")
		}
	}
}

type mappingMock struct {
	q       mappingIRP
	state   capability
	retired bool
	status  uint32
	data    []byte
	replies int
}

func (d *mappingMock) mapPoll() (mappingIRP, capability, bool) { return d.q, d.state, d.retired }
func (d *mappingMock) mapReply(n, status uint32, b []byte) bool {
	if n != d.q.serial || d.retired {
		return false
	}
	d.replies++
	d.status = status
	d.data = bytes.Clone(b)
	d.q = mappingIRP{}
	return true
}
func (d *mappingMock) mapStop() { d.retired = true }

func taskPacket(t *testing.T, m *directoryMapping, d *mappingMock, q mappingIRP) payload {
	t.Helper()
	d.q = q
	m.pump(d, time.Now())
	for len(m.out) > 0 {
		p := <-m.out
		var pipe bytes.Buffer
		if !m.write(&pipe, p) {
			t.Fatal("pipe")
		}
		raw, err := packet(&pipe)
		if err != nil {
			t.Fatal("packet")
		}
		typ, b, err := envelope(raw)
		if err != nil {
			t.Fatal("envelope")
		}
		if typ == "directoryMappingState" {
			continue
		}
		var req payload
		if typ != "directoryMappingRequest" || json.Unmarshal(b, &req) != nil || req["epoch"] != float64(7) || req["requestId"] != float64(q.serial) {
			t.Fatal("request")
		}
		return req
	}
	t.Fatal("no request")
	return nil
}

func taskResult(t *testing.T, m *directoryMapping, d *mappingMock, req, extra payload) {
	t.Helper()
	for _, key := range []string{"epoch", "op", "handle", "requestId"} {
		extra[key] = req[key]
	}
	if extra["status"] == nil {
		extra["status"] = "ok"
	}
	b, _ := json.Marshal(payload{"type": "directoryMappingResult", "payload": extra})
	cmd, err := parseCommand(b)
	if err != nil || cmd.Mapping == nil || !m.accept(cmd.Mapping) {
		t.Fatal("result")
	}
	count := d.replies
	m.pump(d, time.Now())
	if d.replies != count+1 || m.terminal {
		t.Fatal("missing completion")
	}
}

func TestMappingDirectoryFileVolumeReadAndClose(t *testing.T) {
	m, d := newMapping(testGrant()), &mappingMock{state: allowed}
	le := binary.LittleEndian
	req := taskPacket(t, m, d, mappingOpenIRP(1, "\\"))
	if req["kind"] != "directory" || len(req["components"].([]any)) != 0 {
		t.Fatal("virtual root")
	}
	taskResult(t, m, d, req, payload{"directory": true, "size": 0, "modifiedMs": 1})
	root := le.Uint32(d.data)
	if root != 0x40000001 || len(d.data) != 5 || d.data[4] != 1 {
		t.Fatal("open")
	}
	q := mappingIRP{major: mapDirectory, minor: 1, file: root, serial: 2, until: time.Now().Add(time.Second * 10)}
	q.body = append(make([]byte, 32), mappingWide("\\*\x00")...)
	le.PutUint32(q.body, 3)
	q.body[4] = 1
	le.PutUint32(q.body[5:], uint32(len(q.body)-32))
	req = taskPacket(t, m, d, q)
	if req["restart"] != true || req["pattern"] != "*" {
		t.Fatal("pattern")
	}
	taskResult(t, m, d, req, payload{"name": "中文", "directory": false, "size": 3, "modifiedMs": 2})
	if le.Uint32(d.data) != 97 || !bytes.Equal(d.data[97:], mappingWide("中文")) {
		t.Fatal("packed directory")
	}
	q.serial++
	clear(q.body[4:])
	q.body = q.body[:32]
	req = taskPacket(t, m, d, q)
	if req["restart"] != false {
		t.Fatal("continuation")
	}
	taskResult(t, m, d, req, payload{"status": "end"})
	if d.status != ntEnd {
		t.Fatal("end")
	}
	q = mappingIRP{major: mapVolume, file: root, serial: 4, body: make([]byte, 32), until: q.until}
	le.PutUint32(q.body, 5)
	req = taskPacket(t, m, d, q)
	taskResult(t, m, d, req, payload{"directory": true, "size": 0, "modifiedMs": 1})
	if le.Uint32(d.data[4:])&0x80000 == 0 {
		t.Fatal("volume must advertise read-only")
	}
	req = taskPacket(t, m, d, mappingOpenIRP(5, "\\中文"))
	if !slices.Equal(req["components"].([]any), []any{"中文"}) || req["readable"] != true {
		t.Fatal("components")
	}
	taskResult(t, m, d, req, payload{"directory": false, "size": 3, "modifiedMs": 2})
	file := le.Uint32(d.data)
	q = mappingIRP{major: mapQuery, file: file, serial: 6, body: make([]byte, 32), until: q.until}
	le.PutUint32(q.body, 5)
	req = taskPacket(t, m, d, q)
	taskResult(t, m, d, req, payload{"directory": false, "size": 3, "modifiedMs": 2})
	if le.Uint32(d.data) != 22 || le.Uint64(d.data[12:]) != 3 {
		t.Fatal("standard info")
	}
	q.serial++
	q.major = mapRead
	le.PutUint32(q.body, mappingMaxRead+1)
	le.PutUint64(q.body[4:], 1)
	req = taskPacket(t, m, d, q)
	if req["offset"] != float64(1) || req["length"] != float64(2) {
		t.Fatal("range")
	}
	taskResult(t, m, d, req, payload{"data": "AgM="})
	if !bytes.Equal(d.data, []byte{2, 0, 0, 0, 2, 3}) || m.bytes != 2 {
		t.Fatal("data")
	}
	q.serial++
	le.PutUint64(q.body[4:], 3)
	req = taskPacket(t, m, d, q)
	taskResult(t, m, d, req, payload{"data": ""})
	if len(d.data) != 4 || le.Uint32(d.data) != 0 {
		t.Fatal("EOF")
	}
	q.serial++
	q.major = mapClose
	clear(q.body)
	req = taskPacket(t, m, d, q)
	taskResult(t, m, d, req, payload{})
	if _, _, status := m.translate(q); status != ntHandle {
		t.Fatal("closed handle still usable")
	}
}

func TestMappingLateRevokeTimeoutAndWrongReplies(t *testing.T) {
	for _, mode := range []string{"deny", "remove", "timeout", "revoke", "wrongHandle", "wrongOp"} {
		m, d := newMapping(testGrant()), &mappingMock{state: allowed}
		q := mappingOpenIRP(1, "a")
		taskPacket(t, m, d, q)
		r := mappingResult{epoch: 7, request: 1, handle: 0x40000001, op: "open", status: "ok"}
		if !m.accept(&mappingResult{epoch: 6, revoke: true}) || !m.accept(&mappingResult{epoch: 6, request: 1}) ||
			!m.accept(&mappingResult{epoch: 7, request: 2}) || m.stopped.Load() || m.sent.Load() != 1 {
			t.Fatal("stale epoch/id")
		}
		now := time.Now()
		switch mode {
		case "deny":
			d.state = denied
		case "remove":
			d.retired = true
		case "timeout":
			now = q.until
		case "revoke":
			if m.accept(&mappingResult{epoch: 7, revoke: true}) {
				t.Fatal("did not disconnect")
			}
		case "wrongHandle":
			r.handle++
		case "wrongOp":
			r.op = "close"
		}
		m.accept(&r)
		m.pump(d, now)
		if !d.retired || len(m.handles) != 0 || d.replies != 0 || !m.terminal || (m.state == denied) != (mode == "deny") {
			t.Fatal(mode)
		}
		m.accept(&r)
		m.pump(d, now)
		if d.replies != 0 || m.take() != nil {
			t.Fatal("late result")
		}
	}
}

func TestMappingStrictResultsAndBounds(t *testing.T) {
	base := "{\"epoch\":7,\"requestId\":1,\"handle\":1073741825,\"op\":\"read\",\"status\":\"ok\","
	for _, extra := range []string{"\"data\":null", "\"data\":\"YQ\"", "\"data\":\"YR==\"", "\"data\":\"\",\"data\":\"\"",
		"\"data\":\"\",\"epoch\":8", "\"data\":\"\",\"path\":\"x\"", "\"data\":\"\",\"status\":\"end\"", "\"data\":\"" + strings.Repeat("A", 87384) + "\""} {
		if _, err := parseMappingResult("directoryMappingResult", []byte(base+extra+"}")); err == nil {
			t.Fatal("malformed result")
		}
	}
	for _, r := range []string{"{}", "{\"epoch\":0}", "{\"epoch\":7,\"extra\":false}"} {
		if _, err := parseMappingResult("directoryMappingRevoke", []byte(r)); err == nil {
			t.Fatal("bad revoke")
		}
	}
	m := newMapping(testGrant())
	for i := range mappingMaxHandles {
		m.handles[uint32(i+1)] = mappingHandle{readable: true, meta: mappingMeta{size: 2}}
	}
	if _, _, status := m.translate(mappingOpenIRP(4, "x")); status != ntLimit {
		t.Fatal("handle limit")
	}
	q := mappingIRP{major: mapRead, file: 1, serial: 4, body: make([]byte, 32)}
	binary.LittleEndian.PutUint32(q.body, 2)
	task, _, _ := m.translate(q)
	if _, _, ok := m.complete(task, &mappingResult{op: "read", request: 4, handle: 1, epoch: 7, status: "ok", data: []byte{1}}); ok {
		t.Fatal("short read")
	}
	m.bytes = mappingMaxBytes - 1
	if _, _, status := m.translate(q); status != ntLimit {
		t.Fatal("budget")
	}
	m.handles[1] = mappingHandle{readable: true, meta: mappingMeta{size: mappingMaxRead + 1}}
	binary.LittleEndian.PutUint32(q.body, mappingMaxRead+1)
	if _, _, status := m.translate(q); status != ntDenied {
		t.Fatal("oversize")
	}
}

func TestMappingUnnegotiatedAndExpiredNeverWrite(t *testing.T) {
	s := newSession(connect{})
	var wire bytes.Buffer
	if writePacket(&wire, jsonKind, []byte("{\"type\":\"directoryMappingRevoke\",\"payload\":{\"epoch\":7}}")) != nil {
		t.Fatal("fixture")
	}
	s.readLoop(&wire)
	if !s.badInput.Load() {
		t.Fatal("unsolicited mapping")
	}
	m := newMapping(testGrant())
	d := &mappingMock{state: negotiating}
	now := time.Now()
	m.pump(d, now)
	m.pump(d, now.Add(31*time.Second))
	if !d.retired || m.state != unknown {
		t.Fatal("handshake timeout")
	}
	m = newMapping(testGrant())
	d = &mappingMock{state: allowed, q: mappingOpenIRP(1, "a")}
	m.pump(d, now)
	if m.accept(&mappingResult{epoch: 7, revoke: true}) {
		t.Fatal("not revoked")
	}
	for len(m.out) > 0 {
		if !m.write(&wire, <-m.out) {
			t.Fatal("writer")
		}
	}
	if wire.Len() != 0 {
		t.Fatal("revoked packet reached pipe")
	}
}

func TestMappingEmptyMetadataOnlyAndQuota(t *testing.T) {
	m, d := newMapping(testGrant()), &mappingMock{state: allowed}
	le := binary.LittleEndian
	open := mappingOpenIRP(1, "empty")
	le.PutUint32(open.body, 0x80)
	req := taskPacket(t, m, d, open)
	if req["readable"] != false {
		t.Fatal("attribute-only access promoted")
	}
	taskResult(t, m, d, req, payload{"size": 0, "directory": false, "modifiedMs": 0})
	q := mappingIRP{major: mapRead, file: le.Uint32(d.data), serial: 2, body: make([]byte, 32), until: open.until}
	le.PutUint32(q.body, 1)
	if _, _, status := m.translate(q); status != ntDenied {
		t.Fatal("metadata-only read")
	}
	req = taskPacket(t, m, d, mappingOpenIRP(3, "empty"))
	taskResult(t, m, d, req, payload{"size": 0, "directory": false, "modifiedMs": 0})
	q.file = le.Uint32(d.data)
	q.serial = 4
	req = taskPacket(t, m, d, q)
	if req["length"] != float64(0) {
		t.Fatal("EOF range")
	}
	taskResult(t, m, d, req, payload{"data": ""})
	if d.status != 0 || len(d.data) != 4 || le.Uint32(d.data) != 0 || m.bytes != 0 {
		t.Fatal("empty read")
	}
	q.serial++
	req = taskPacket(t, m, d, q)
	taskResult(t, m, d, req, payload{"status": "changed"})
	if _, _, status := m.translate(q); status != ntHandle {
		t.Fatal("changed reference")
	}
	for _, name := range []string{"\\Device\\x", "\\GLOBALROOT\\x", "\\DosDevices\\abc", "\\Volume{1}\\a"} {
		if _, _, status := m.translate(mappingOpenIRP(6, name)); status != ntDenied {
			t.Fatal("device path")
		}
	}
}

func TestMappingBackpressureSingleRequestAndTerminalNotice(t *testing.T) {
	m, d := newMapping(testGrant()), &mappingMock{state: unknown}
	now := time.Now()
	m.pump(d, now)
	d.state = negotiating
	m.pump(d, now)
	d.state = allowed
	d.q = mappingOpenIRP(1, "x")
	for range 100 {
		m.pump(d, now)
	}
	if len(m.out) != 4 || m.sent.Load() != 0 || d.replies != 0 {
		t.Fatal("duplicate queued request")
	}
	m.pump(d, d.q.until)
	if !m.terminal || !d.retired || len(m.out) != 5 {
		t.Fatal("no room for retirement")
	}
	var pipe bytes.Buffer
	for len(m.out) > 0 {
		if !m.write(&pipe, <-m.out) {
			t.Fatal("pipe")
		}
	}
	b, err := packet(&pipe)
	if err != nil || pipe.Len() != 0 || !bytes.Contains(b, []byte("\"retired\":true")) || bytes.Contains(b, []byte("components")) {
		t.Fatal("stale pipe data")
	}
}

func TestMappingVolumeAndDirectoryPackedLengths(t *testing.T) {
	le := binary.LittleEndian
	for _, c := range []uint32{1, 3, 4, 5, 7} {
		b := mappingVolume(c)
		if int(le.Uint32(b)) != len(b)-4 {
			t.Fatal("volume length")
		}
	}
	meta := mappingMeta{directory: true, modified: 123}
	for class, size := range map[uint32]int{1: 64, 2: 68, 3: 93, 12: 12} {
		b := meta.entry(class, "a")
		if len(b) != size+6 || int(le.Uint32(b)) != size+2 || le.Uint32(b[4:]) != 0 || le.Uint16(b[4+size:]) != 'a' {
			t.Fatal("directory length")
		}
	}
	for class, size := range map[uint32]int{4: 36, 5: 22, 35: 8} {
		b := meta.info(class)
		if len(b) != size+4 || int(le.Uint32(b)) != size {
			t.Fatal("query length")
		}
	}
}
