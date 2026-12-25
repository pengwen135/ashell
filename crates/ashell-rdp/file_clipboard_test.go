package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"testing"
	"time"
)

const clipID = "0123456789abcdef0123456789abcdef"

func TestFileClipboardNegotiation(t *testing.T) {
	for mask := 0; mask < 4; mask++ {
		to, from := mask&1 != 0, mask&2 != 0
		grant := `"fileClipboard":false`
		if mask != 0 {
			grant = fmt.Sprintf(`"fileClipboard":true,"fileClipboardVersion":1,"fileClipboardToRemote":%t,"fileClipboardFromRemote":%t`, to, from)
		}
		c, err := parseConnect([]byte(strings.Replace(initial, `"fileClipboard":false`, grant, 1)))
		if err != nil || c.TextClipboard || c.TextToRemote || c.TextFromRemote || c.DrivePath != "" || c.FileToRemote != to || c.FileFromRemote != from {
			t.Fatal(mask, err)
		}
		f := newFileClipboard(c)
		if mask == 0 {
			if f != nil {
				t.Fatal("legacy session allocated file channels")
			}
			continue
		}
		p := payload{}
		f.ready(p)
		if len(p) != 4 || p["fileClipboardVersion"] != 1 || p["fileClipboardMediaVersion"] != 2 || p["fileClipboardToRemote"] != to || p["fileClipboardFromRemote"] != from {
			t.Fatal("wrong echo")
		}
		state := f.state(fileSnapshot{to: allowed, from: allowed}, time.Unix(1, 0))
		if (state.to == allowed) != to || (state.from == allowed) != from {
			t.Fatal("grant widened")
		}
	}
	for _, bad := range []string{
		`true`, `true,"fileClipboardVersion":1`, `true,"fileClipboardToRemote":true,"fileClipboardFromRemote":false`,
		`true,"fileClipboardVersion":1,"fileClipboardToRemote":true`,
		`true,"fileClipboardVersion":"1","fileClipboardToRemote":true,"fileClipboardFromRemote":false`,
		`true,"fileClipboardVersion":1,"fileClipboardToRemote":true,"fileClipboardFromRemote":0`,
		`true,"fileClipboardVersion":1,"fileClipboardToRemote":true,"fileClipboardFromRemote":true,"fileClipboardFromRemote":false`,
		`true,"fileClipboardVersion":1,"fileClipboardToRemote":false,"fileClipboardFromRemote":false`,
		`false,"fileClipboardVersion":1,"fileClipboardToRemote":true,"fileClipboardFromRemote":false`,
	} {
		if _, e := parseConnect([]byte(strings.Replace(initial, `"fileClipboard":false`, `"fileClipboard":`+bad, 1))); e == nil {
			t.Error("accepted incomplete grant")
		}
	}
	s := newSession(connect{TextClipboard: true, TextToRemote: true, DrivePath: "synthetic"})
	defer s.cancel()
	var in bytes.Buffer
	writePacket(&in, jsonKind, []byte(`{"type":"fileClipboardReset","payload":{"epoch":2}}`))
	s.readLoop(&in)
	if !s.badInput.Load() || len(s.in) != 0 {
		t.Fatal("unnegotiated command")
	}
}

func TestFileClipboardCommands(t *testing.T) {
	base := `"epoch":1,"offerId":"` + clipID + `"`
	review := base + `,"direction":"toRemote","revision":1`
	block := base + `,"requestId":1,"index":0,"offset":0,"length":1`
	for _, tc := range []struct {
		k, p string
		ok   bool
	}{
		{"Prepare", review + `,"items":[{"name":"文.txt","size":0}]`, true},
		{"Prepare", review, false},
		{"Prepare", review + `,"items":[{"name":"x","size":1,"size":2}]`, false},
		{"Prepare", review + `,"items":[{"name":"x","size":1,"path":"x"}]`, false},
		{"Prepare", strings.Replace(review, toRemote, fromRemote, 1), true},
		{"Prepare", strings.Replace(review, toRemote, fromRemote, 1) + `,"items":[]`, false},
		{"Commit", review, true}, {"Commit", review + `,"items":[]`, false},
		{"Cancel", base, true}, {"Cancel", strings.ToUpper(base), false},
		{"Data", block + `,"data":"YQ=="`, true}, {"Data", block + `,"data":"YR=="`, false},
		{"Data", block + `,"data":"YQ"`, false}, {"Data", block + `,"data":"YWI="`, false},
		{"Read", block, true}, {"Read", block + `,"data":""`, false},
		{"Read", strings.Replace(block, `"offset":0`, `"offset":268435456`, 1), false},
		{"Reset", `"epoch":0`, false}, {"Reset", `"epoch":2`, true},
	} {
		b := []byte(`{"type":"fileClipboard` + tc.k + `","payload":{` + tc.p + `}}`)
		cmd, e := parseCommand(b)
		if (e == nil) != tc.ok || tc.ok && cmd.File == nil {
			t.Error(tc.k, tc.p)
		}
	}
}

func TestFileClipboardDescriptors(t *testing.T) {
	items := []clipItem{{Name: "文件😀.txt", Size: 0}, {Name: "a", Size: fileSize}}
	b := encodeDescriptors(items)
	if !slices.Equal(decodeDescriptors(b), items) || len(b) != 4+2*592 {
		t.Fatal("round trip")
	}
	for _, name := range []string{"", "a/1", "..", `c:\x`, "x:stream", "NUL.txt", "com¹", "AuX .txt", "a.", "a ", "x\u0000", "\u202ex", "\ufffd", "link.lnk", strings.Repeat("文", 67)} {
		if validItems([]clipItem{{Name: name, Size: 0}}) {
			t.Error(name)
		}
	}
	for _, items := range [][]clipItem{nil, {{Name: "X"}, {Name: "x", Size: 1}}, {{Name: "a", Size: fileSize + 1}}, {{Name: "a", Size: fileSize}, {Name: "b", Size: fileSize}, {Name: "c", Size: fileSize}, {Name: "d", Size: fileSize}, {Name: "e", Size: 1}}} {
		if encodeDescriptors(items) != nil {
			t.Fatal("bad list")
		}
	}
	for _, tc := range []struct {
		at int
		v  uint32
	}{{0, 0}, {0, 65}, {4, 4}, {4, 0x8044}, {40, 16}, {40, 0x400}, {40, 0x40}, {68, 1}, {72, fileSize + 1}, {76, 0xd800}, {4 + 590, 1}} {
		bad := bytes.Clone(b)
		if tc.at == 4+590 {
			bad[tc.at] = 1
		} else {
			binary.LittleEndian.PutUint32(bad[tc.at:], tc.v)
		}
		if decodeDescriptors(bad) != nil {
			t.Errorf("bad descriptor %v", tc)
		}
	}
	if decodeDescriptors(b[:len(b)-1]) != nil || decodeDescriptors(append(b, 0)) != nil {
		t.Fatal("trailing or truncated bytes")
	}
}

type clipWireMock struct {
	fileSnapshot
	block []byte
	ops   []int
	reply []byte
	busy  bool
}

func (m *clipWireMock) filePoll(buf []byte) fileSnapshot {
	s := m.fileSnapshot
	if s.event == gotBytes || s.event == gotList {
		s.length = uint32(copy(buf, m.block))
	}
	m.event = 0
	return s
}
func (m *clipWireMock) fileAction(rev uint32, op int, index, offset, length uint32, data []byte) int {
	if op == resetFiles {
		m.revision++
		m.to = unknown
		m.from = unknown
		m.published = false
	} else if rev != m.revision {
		return 0
	}
	if m.busy && (op == getList || op == offerList) {
		return -1
	}
	m.ops = append(m.ops, op)
	if op == answerFile {
		m.reply = bytes.Clone(data)
	}
	if op == stopFiles {
		m.published = false
	}
	if op == rejectSource && m.from != denied {
		m.from = unknown
	}
	return 1
}
func clipFixture() (*fileClipboard, *clipWireMock, time.Time) {
	f := newFileClipboard(connect{FileVersion: 1, FileClipboard: true, FileToRemote: true, FileFromRemote: true})
	f.ready(payload{})
	return f, &clipWireMock{fileSnapshot: fileSnapshot{revision: 7, transport: true, to: allowed, from: allowed}}, time.Unix(200, 0)
}
func clipCmd(kind, dir string) *fileCommand {
	c := &fileCommand{epoch: 1, revision: 7, id: clipID, kind: "fileClipboard" + kind, direction: dir}
	if kind == "Prepare" && dir == toRemote {
		c.items = []clipItem{{Name: "a", Size: 3}, {Name: "空", Size: 0}}
	}
	return c
}
func clipPop(t *testing.T, f *fileClipboard, kind string) filePacket {
	t.Helper()
	select {
	case p := <-f.out:
		if p.kind != "fileClipboard"+kind || p.body["epoch"] != f.epoch || kind != "State" && p.body["offerId"] != clipID {
			t.Fatal("wrong packet", p.kind)
		}
		return p
	default:
		t.Fatal("missing", kind)
		return filePacket{}
	}
}

func TestFileClipboardToRemote(t *testing.T) {
	f, m, now := clipFixture()
	m.to = unknown
	f.enqueue(clipCmd("Prepare", toRemote))
	f.pump(m, now)
	state := clipPop(t, f, "State")
	if state.body["fileClipboardToRemote"] != unknown || state.body["offerTransportReady"] != true {
		t.Fatal("transport mistaken for file policy")
	}
	clipPop(t, f, "Prepared")
	if len(m.ops) != 0 {
		t.Fatal("published before commit")
	}
	f.enqueue(clipCmd("Commit", toRemote))
	f.pump(m, now)
	if !slices.Equal(m.ops, []int{offerList}) || len(f.out) != 0 {
		t.Fatal("premature ACK")
	}
	m.published = true
	m.to = allowed
	m.event = needList
	f.pump(m, now)
	clipPop(t, f, "Offered")
	if !slices.Equal(decodeDescriptors(m.reply), f.offer.items) {
		t.Fatal("list")
	}
	m.event = needSize
	m.length = 8
	f.pump(m, now)
	if len(m.reply) != 8 || binary.LittleEndian.Uint64(m.reply) != 3 {
		t.Fatal("size")
	}
	m.event = needRange
	m.offset = 1
	m.length = fileChunk
	f.pump(m, now)
	p := clipPop(t, f, "Read")
	if p.body["length"] != uint32(2) || p.body["offset"] != uint32(1) {
		t.Fatal("EOF")
	}
	data := clipCmd("Data", "")
	data.request = 1
	data.offset = 1
	data.length = 2
	data.data = []byte("bc")
	f.enqueue(data)
	f.pump(m, now)
	if string(m.reply) != "bc" || !bytes.Equal(data.data, []byte{0, 0}) {
		t.Fatal("range")
	}
	m.event = needRange
	m.offset = 0
	m.length = ^uint32(0)
	f.pump(m, now)
	p = clipPop(t, f, "Read")
	if p.body["requestId"] != uint32(2) || p.body["length"] != uint32(3) {
		t.Fatal("peer capacity must be clipped to the actual file")
	}
	data = clipCmd("Data", "")
	data.request, data.length, data.data = 2, 3, []byte("abc")
	f.enqueue(data)
	f.pump(m, now)
	if string(m.reply) != "abc" {
		t.Fatal("small file contents")
	}
	m.event = needRange
	m.offset = 3
	f.pump(m, now)
	if len(m.reply) != 0 || f.offer == nil || len(f.out) != 0 {
		t.Fatal("EOF should succeed without a private read")
	}
	m.event, m.offset, m.length = needRange, 0, 0
	f.pump(m, now)
	if len(m.reply) != 0 || f.offer == nil || len(f.out) != 0 {
		t.Fatal("zero-byte stream read")
	}
	m.event = needRange
	m.index = 1
	m.offset = 0
	m.length = fileChunk
	f.pump(m, now)
	if len(m.reply) != 0 || len(f.out) != 0 {
		t.Fatal("empty file read")
	}
	m.event = needRange
	m.offset = 1
	f.pump(m, now)
	if clipPop(t, f, "Ended").body["reason"] != "failed" || f.offer != nil {
		t.Fatal("past EOF")
	}
}

func TestFileClipboardRangeBlocks(t *testing.T) {
	for _, event := range []int{needRange, needImage} {
		for _, finish := range []string{"reply", "cancel", "reset", "revision"} {
			f, m, now := clipFixture()
			c := clipCmd("Prepare", toRemote)
			c.items[0].Size = fileChunk + 3
			op := offerList
			if event == needImage {
				op = offerImage
				c.items = []clipItem{{Name: "clipboard.dib", Kind: clipDIB, Size: fileChunk + 3}}
			}
			f.enqueue(c)
			f.pump(m, now)
			clipPop(t, f, "State")
			clipPop(t, f, "Prepared")
			f.enqueue(clipCmd("Commit", toRemote))
			f.pump(m, now)
			m.published, m.event, m.length = true, event, 1<<20
			f.pump(m, now)
			clipPop(t, f, "Offered")
			if !slices.Equal(m.ops, []int{op}) {
				t.Fatal("unexpected offer", m.ops)
			}
			first := clipPop(t, f, "Read")
			if first.body["length"] != uint32(fileChunk) || first.body["requestId"] != uint32(1) {
				t.Fatal("first block")
			}
			deadline := f.offer.deadline
			data := clipCmd("Data", "")
			data.request, data.length, data.data = 1, fileChunk, bytes.Repeat([]byte{7}, fileChunk)
			f.enqueue(data)
			f.pump(m, now.Add(time.Second))
			second := clipPop(t, f, "Read")
			if second.body["offset"] != uint32(fileChunk) || second.body["length"] != uint32(3) ||
				second.body["requestId"] != uint32(2) || f.offer.deadline != deadline || len(m.reply) != 0 {
				t.Fatal("partial response or wrong continuation")
			}
			buffer := f.offer.response
			data = clipCmd("Data", "")
			data.request, data.offset, data.length, data.data = 2, fileChunk, 3, []byte("end")
			f.enqueue(data)
			switch finish {
			case "cancel":
				f.enqueue(clipCmd("Cancel", ""))
			case "reset":
				f.enqueue(&fileCommand{kind: "fileClipboardReset", epoch: 2})
			case "revision":
				m.revision++
			}
			f.pump(m, now.Add(2*time.Second))
			if !bytes.Equal(buffer, make([]byte, fileChunk)) {
				t.Fatal("retained file data")
			}
			if finish != "reply" {
				if f.offer != nil || len(m.reply) != 0 {
					t.Fatal("canceled response")
				}
			} else if !bytes.Equal(m.reply, append(bytes.Repeat([]byte{7}, fileChunk), "end"...)) ||
				!slices.Equal(m.ops, []int{op, answerFile}) || f.offer.traffic != fileChunk+3 || f.offer.calls != 2 {
				t.Fatal("assembled response or accounting")
			}
		}
	}
}

func TestFileClipboardImageFromRemote(t *testing.T) {
	for _, size := range []uint32{39, maxDIB, maxDIB + 1} {
		f, m, now := clipFixture()
		f.enqueue(clipCmd("Prepare", fromRemote))
		f.pump(m, now)
		clipPop(t, f, "State")
		m.event, m.length = gotImage, size
		f.pump(m, now)
		if size != maxDIB {
			clipPop(t, f, "Ended")
			continue
		}
		clipPop(t, f, "Prepared")
		f.enqueue(clipCmd("Commit", fromRemote))
		f.pump(m, now)
		clipPop(t, f, "Readable")
		q := clipCmd("Read", "")
		q.request, q.offset, q.length = 1, size-3, 3
		f.enqueue(q)
		f.pump(m, now)
		if !slices.Equal(m.ops, []int{getList, imageRange}) {
			t.Fatal(m.ops)
		}
		m.event, m.block = gotBytes, []byte("end")
		f.pump(m, now)
		if !bytes.Equal(clipPop(t, f, "Data").body["data"].([]byte), m.block) {
			t.Fatal("wrong tail")
		}
	}
}

func TestFileClipboardFromRemote(t *testing.T) {
	f, m, now := clipFixture()
	f.pump(m, now)
	clipPop(t, f, "State")
	if len(m.ops) != 0 {
		t.Fatal("automatic fetch")
	}
	m.busy = true
	f.enqueue(clipCmd("Prepare", fromRemote))
	f.pump(m, now)
	if len(m.ops) != 0 {
		t.Fatal("anonymous text pending")
	}
	m.busy = false
	f.pump(m, now)
	m.block = encodeDescriptors([]clipItem{{Name: "测试", Size: 3}, {Name: "empty", Size: 0}})
	m.event = gotList
	f.pump(m, now)
	clipPop(t, f, "Prepared")
	f.enqueue(clipCmd("Commit", fromRemote))
	f.pump(m, now)
	clipPop(t, f, "Readable")
	if !slices.Equal(m.ops, []int{getList}) {
		t.Fatal("unsolicited contents")
	}
	for i := range 2 {
		q := clipCmd("Read", "")
		q.index = uint32(i)
		q.request = uint32(i + 1)
		if i == 0 {
			q.length = 3
		}
		f.enqueue(q)
		f.pump(m, now)
		if m.ops[len(m.ops)-1] != getSize {
			t.Fatal("size missing")
		}
		m.event = gotBytes
		m.block = binary.LittleEndian.AppendUint64(nil, uint64(q.length))
		f.pump(m, now)
		if i == 0 {
			if m.ops[len(m.ops)-1] != getRange {
				t.Fatal("range missing")
			}
			m.event = gotBytes
			m.block = []byte("abc")
			f.pump(m, now)
		}
		p := clipPop(t, f, "Data")
		var buf bytes.Buffer
		if !f.write(&buf, p) {
			t.Fatal("write")
		}
		raw, e := packet(&buf)
		var result struct{ Payload struct{ Data *string } }
		if e != nil || json.Unmarshal(raw, &result) != nil || result.Payload.Data == nil || *result.Payload.Data != []string{"YWJj", ""}[i] {
			t.Fatal("wire bytes")
		}
	}
	f.stop(m)
	if f.offer != nil || f.enabled.Load() {
		t.Fatal("release")
	}
}

func TestFileClipboardRevocation(t *testing.T) {
	for _, reason := range []string{"failed", "changed", "expired", "canceled", "reset", "replace", "deny", "replay"} {
		f, m, now := clipFixture()
		f.enqueue(clipCmd("Prepare", toRemote))
		f.pump(m, now)
		clipPop(t, f, "State")
		stale := clipPop(t, f, "Prepared")
		want := reason
		switch reason {
		case "failed":
			f.enqueue(clipCmd("Commit", toRemote))
			f.pump(m, now)
			now = now.Add(11 * time.Second)
		case "changed":
			m.revision++
		case "expired":
			now = now.Add(time.Minute)
		case "canceled":
			f.enqueue(clipCmd("Commit", toRemote))
			f.enqueue(clipCmd("Cancel", ""))
		case "reset":
			f.enqueue(clipCmd("Commit", toRemote))
			f.enqueue(&fileCommand{kind: "fileClipboardReset", epoch: 2})
		case "replace":
			c := clipCmd("Prepare", toRemote)
			c.id = strings.Repeat("b", 32)
			f.enqueue(c)
			want = "changed"
		case "deny":
			m.to = denied
			want = "failed"
		case "replay":
			f.enqueue(clipCmd("Cancel", ""))
			f.enqueue(clipCmd("Prepare", toRemote))
			want = "canceled"
		}
		f.pump(m, now)
		var b bytes.Buffer
		if !f.write(&b, stale) || b.Len() != 0 {
			t.Fatal("stale output", reason)
		}
		if reason == "reset" {
			if f.offer != nil || f.epoch != 2 || m.to != unknown || m.from != unknown || slices.Contains(m.ops, offerList) {
				t.Fatal("old owner reused")
			}
			continue
		}
		if reason != "replace" && f.offer != nil || clipPop(t, f, "Ended").body["reason"] != want {
			t.Fatal(reason)
		}
		if reason != "failed" && slices.Contains(m.ops, offerList) {
			t.Fatal("late publication")
		}
	}
}

func TestFileClipboardStaleReadsAndBounds(t *testing.T) {
	for _, mode := range []string{"stale", "wrongSize", "short", "preCommit", "denied", "badRevision", "malformed"} {
		f, m, now := clipFixture()
		c := clipCmd("Prepare", fromRemote)
		if mode == "denied" {
			m.from = denied
		}
		if mode == "badRevision" {
			c.revision++
		}
		f.enqueue(c)
		f.pump(m, now)
		if mode == "badRevision" || mode == "denied" {
			if f.offer != nil || slices.Contains(m.ops, getList) {
				t.Fatal(mode)
			}
			continue
		}
		m.event = gotList
		m.block = encodeDescriptors([]clipItem{{Name: "x", Size: 1}})
		if mode == "malformed" {
			m.block = []byte{1, 0, 0, 0}
		}
		f.pump(m, now)
		if mode != "preCommit" {
			f.enqueue(clipCmd("Commit", fromRemote))
			f.pump(m, now)
		}
		c = clipCmd("Read", "")
		c.length = 1
		c.request = 1
		f.enqueue(c)
		f.pump(m, now)
		if mode == "stale" {
			m.revision++
		}
		m.event = gotBytes
		m.block = binary.LittleEndian.AppendUint64(nil, 1)
		if mode == "wrongSize" {
			m.block[0] = 2
		}
		f.pump(m, now)
		if mode == "short" {
			m.event = gotBytes
			m.block = nil
			f.pump(m, now)
		}
		if f.offer != nil || mode != "short" && slices.Contains(m.ops, getRange) || mode != "stale" && m.from != unknown {
			t.Fatal(mode)
		}
	}
}

func TestFileClipboardInFlightDisposal(t *testing.T) {
	for _, mode := range []string{"callback", "cancel", "reset", "mismatch"} {
		f, m, now := clipFixture()
		f.enqueue(clipCmd("Prepare", toRemote))
		f.pump(m, now)
		clipPop(t, f, "State")
		clipPop(t, f, "Prepared")
		f.enqueue(clipCmd("Commit", toRemote))
		f.pump(m, now)
		m.published = true
		m.event = needRange
		m.length = 3
		f.pump(m, now)
		clipPop(t, f, "Offered")
		read := clipPop(t, f, "Read")
		c := clipCmd("Data", "")
		c.request = 1
		c.length = 3
		c.data = []byte("abc")
		if mode == "mismatch" {
			c.request++
		}
		f.enqueue(c)
		switch mode {
		case "callback":
			m.revision++
			f.live.Store(m.revision)
		case "cancel":
			f.enqueue(clipCmd("Cancel", ""))
		case "reset":
			f.enqueue(&fileCommand{kind: "fileClipboardReset", epoch: 2})
		}
		var out bytes.Buffer
		if mode != "mismatch" && (!f.write(&out, read) || out.Len() != 0) {
			t.Fatal("stale queued request")
		}
		f.pump(m, now)
		if f.offer != nil || slices.Contains(m.ops, answerFile) || !bytes.Equal(c.data, make([]byte, 3)) {
			t.Fatal(mode)
		}
	}
}

func TestFileClipboardPressureAndTimeout(t *testing.T) {
	f, m, now := clipFixture()
	f.enqueue(clipCmd("Prepare", toRemote))
	f.pump(m, now)
	for len(f.out) < cap(f.out) {
		f.emit("fileClipboardState", payload{}, nil)
	}
	for i := 0; i <= cap(f.in); i++ {
		f.enqueue(clipCmd("Commit", toRemote))
	}
	f.pump(m, now)
	if !f.disabled || f.offer != nil || f.ended == nil || slices.Contains(m.ops, offerList) {
		t.Fatal("overflow")
	}
	for len(f.out) > 0 {
		<-f.out
	}
	f.pump(m, now)
	if clipPop(t, f, "Ended").body["reason"] != "failed" {
		t.Fatal("missing recovery notification")
	}
	f, m, now = clipFixture()
	m.to = negotiating
	f.pump(m, now)
	if clipPop(t, f, "State").body["fileClipboardToRemote"] != negotiating {
		t.Fatal("negotiating")
	}
	f.pump(m, now.Add(11*time.Second))
	if clipPop(t, f, "State").body["fileClipboardToRemote"] != unknown {
		t.Fatal("timeout treated as denial")
	}
	s := newSession(connect{})
	defer s.cancel()
	s.files = f
	for i := 0; i < cap(f.out); i++ {
		f.emit("fileClipboardState", payload{}, nil)
	}
	if !s.emit("ready", payload{}) || s.ctx.Err() != nil {
		t.Fatal("file traffic consumed control capacity")
	}
	close(s.out)
	var buf bytes.Buffer
	s.writeLoop(&buf)
	if raw, e := packet(&buf); e != nil || !bytes.Contains(raw, []byte("ready")) || buf.Len() != 0 {
		t.Fatal("writer priority")
	}
}
