package main

import (
	"bytes"
	"encoding/json"
	"hash/crc32"
	"testing"
)

func TestSharedSlotRefreshAndRelease(t *testing.T) {
	const w, h, stride = 257, 201, 1040
	src := make([]byte, h*stride)
	src[0], src[stride+4], src[(h-1)*stride+256*4] = 12, 42, 54
	s := newSession(connect{})
	defer s.cancel()
	d := &s.screen
	if !d.reset(w, h) {
		t.Fatal("size")
	}
	d.mark(0, 0, 1, 1)
	released := 0
	buf := make([]byte, w*h*4)
	d.shared = &surface{id: 7, data: buf, unmap: func() { released++ }}
	dev := &recordedInput{}
	apply := func(c command) {
		if !s.apply(dev, c) {
			t.Fatal(c.Type)
		}
	}
	send := func() {
		if !s.publishPixels(src, stride) {
			t.Fatal("publish")
		}
	}
	next := func(seq uint32, full bool, n int) {
		t.Helper()
		if len(s.out) != 1 {
			t.Fatalf("output queue %d", len(s.out))
		}
		o := <-s.out
		var m struct {
			Type    string
			Payload struct {
				Seq, CRC32 uint32
				Bytes      int
				Full       bool
				Parts      [][6]int
			}
		}
		if o.frame != nil || json.Unmarshal(o.event, &m) != nil || m.Type != "sharedFrame" || len(o.event) > 512 {
			t.Fatal("unexpected pixel transport")
		}
		p := m.Payload
		if p.Seq != seq || p.Full != full || p.Bytes != n || p.CRC32 != crc32.ChecksumIEEE(buf[:n]) {
			t.Fatal("metadata")
		}
		if !full && (len(p.Parts) != 1 || p.Parts[0] != [6]int{256, 128, 1, 73, 0, 4}) {
			t.Fatal("clipped tile")
		}
	}
	send()
	next(1, true, len(buf))
	if buf[0] != 12 || buf[4*w+4] != 42 || buf[len(buf)-4] != 54 || buf[3] != 255 {
		t.Fatal("stride/alpha")
	}
	old := bytes.Clone(buf)
	src[0] = 91
	d.mark(0, 0, 1, 1)
	apply(command{Type: "sharedRefresh", ID: 7, Epoch: 2})
	apply(command{Type: "ack", Seq: 1})
	for _, c := range []command{
		{Type: "sharedRelease", ID: 8, Seq: 1, Epoch: 1},
		{Type: "sharedRelease", ID: 7, Seq: 1, Epoch: 2},
		{Type: "sharedRelease", ID: 7, Seq: 2, Epoch: 1},
		{Type: "sharedRelease", ID: 7, Seq: 1, Epoch: 1, Slot: 1},
	} {
		apply(c)
		send()
	}
	if !bytes.Equal(old, buf) || len(s.out) != 0 || d.enabled {
		t.Fatal("overwrote leased slot")
	}
	apply(command{Type: "sharedRelease", ID: 7, Seq: 1, Epoch: 1})
	send()
	next(2, true, len(buf))
	if buf[0] != 91 || d.enabled {
		t.Fatal("bad refresh")
	}
	apply(command{Type: "sharedRelease", ID: 7, Seq: 2, Epoch: 2})
	d.mark(256, 200, 1, 1)
	src[(h-1)*stride+256*4] = 99
	send()
	if len(s.out) != 0 || d.enabled {
		t.Fatal("release counted as ACK")
	}
	apply(command{Type: "ack", Seq: 2})
	send()
	next(3, false, 73*4)
	if buf[72*4] != 99 || buf[72*4+3] != 255 {
		t.Fatal("partial update")
	}
	apply(command{Type: "sharedStop", ID: 7})
	apply(command{Type: "ack", Seq: 3})
	if released != 1 || d.shared != nil || d.enabled {
		t.Fatal("stop")
	}
	apply(command{Type: "refresh"})
	send()
	o := <-s.out
	if o.frame == nil || !o.frame.full || o.frame.epoch != 3 {
		t.Fatal("canvas not rebased")
	}
	d.shared = &surface{id: 8, data: buf, unmap: func() { released++ }}
	d.reset(320, 200)
	d.closeShared()
	if released != 2 || d.shared != nil || d.enabled {
		t.Fatal("resize retirement")
	}
}

func TestSharedRefreshOvertakenByResize(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	d := &s.screen
	if !d.reset(320, 200) || !d.reset(320, 200) {
		t.Fatal("reset")
	}
	d.mark(0, 0, 320, 200)
	closed := false
	d.shared = &surface{id: 9, unmap: func() { closed = true }}
	if !s.apply(&recordedInput{}, command{Type: "sharedRefresh", ID: 9, Epoch: 2}) || !closed || d.shared != nil || d.epoch != 3 {
		t.Fatal("stale mapping survived a same-size resize")
	}
	if len(s.out) != 1 || !bytes.Contains((<-s.out).event, []byte(`"sharedFailed"`)) {
		t.Fatal("no mapping failure")
	}
	if !s.publishPixels(make([]byte, 320*200*4), 320*4) || len(s.out) != 1 || !(<-s.out).frame.full {
		t.Fatal("no canvas full frame")
	}
}

func TestSharedIPCValidation(t *testing.T) {
	for _, p := range []string{
		`{"id":1,"epoch":2,"width":200,"height":200,"handle":16}`,
		`{"id":1,"width":200,"height":200,"handle":16}`,
		`{"id":1,"epoch":0,"width":200,"height":200,"handle":16}`,
		`{"id":1,"epoch":2,"width":200,"height":200,"handle":0}`,
		`{"id":0,"epoch":2,"width":200,"height":200,"handle":16}`,
		`{"id":1,"epoch":2,"width":8192,"height":8192,"handle":16}`,
		`{"id":1,"epoch":2,"width":200,"height":200,"handle":16,"path":"other"}`,
		`{"id":1,"epoch":2,"width":200,"height":200,"handle":16,"handle":12}`,
	} {
		c, err := parseCommand([]byte(`{"type":"sharedBind","payload":` + p + `}`))
		if (err == nil) != (sharedSupported && p == `{"id":1,"epoch":2,"width":200,"height":200,"handle":16}`) {
			t.Fatal(p, c.Type)
		}
	}
	for _, msg := range []string{
		`{"type":"sharedRefresh","payload":{"id":0,"epoch":1}}`,
		`{"type":"sharedRefresh","payload":{"id":1,"epoch":0}}`,
		`{"type":"sharedRefresh","payload":{"id":1}}`,
		`{"type":"sharedStop","payload":{"id":-1}}`,
		`{"type":"sharedRelease","payload":{"id":1,"epoch":1,"seq":1,"slot":1}}`,
		`{"type":"sharedRelease","payload":{"id":1,"epoch":1,"seq":0,"slot":0}}`,
	} {
		if _, err := parseCommand([]byte(msg)); err == nil {
			t.Fatal(msg)
		}
	}
}

func TestSharedPipelineFencesAndRuns(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	d := &s.screen
	d.pipeline = true
	const w, h = 257, 201
	if !d.reset(w, h) {
		t.Fatal("reset")
	}
	src := make([]byte, w*h*4)
	dst := make([]byte, len(src))
	d.shared = &surface{id: 7, data: dst, unmap: func() {}}
	dev := &recordedInput{}
	release := func(seq, epoch uint32) {
		t.Helper()
		if !s.apply(dev, command{Type: "sharedRelease", ID: 7, Seq: seq, Epoch: epoch}) {
			t.Fatal("release")
		}
	}
	send := func(seq, base uint32) {
		t.Helper()
		if !s.publishPixels(src, w*4) {
			t.Fatal("capture")
		}
		if seq == 0 {
			if len(s.out) != 0 {
				t.Fatal("exceeded credit")
			}
			return
		}
		var msg struct {
			Payload struct {
				Seq, Base uint32
				Merged    *uint64
				Parts     [][6]int
			}
		}
		if len(s.out) != 1 || json.Unmarshal((<-s.out).event, &msg) != nil ||
			msg.Payload.Seq != seq || msg.Payload.Base != base || msg.Payload.Merged == nil || *msg.Payload.Merged != d.merged {
			t.Fatal("bad descriptor", msg)
		}
		if seq == 2 && (len(msg.Payload.Parts) != 1 || msg.Payload.Parts[0] != [6]int{0, 0, w, 128, 0, w * 4}) {
			t.Fatal("unmerged horizontal run", msg)
		}
	}
	d.mark(0, 0, w, h)
	send(1, 0)
	src[0] = 13
	d.paint(0, 0, 1, 1, true)
	d.paint(128, 0, 1, 1, false)
	d.paint(256, 0, 1, 1, true)
	if d.merged != 1 {
		t.Fatal("paint count", d.merged)
	}
	release(1, 2)
	send(0, 0)
	if dst[0] != 0 {
		t.Fatal("leased bytes overwritten")
	}
	release(1, 1)
	send(2, 1)
	if dst[0] != 13 || d.enabled || d.base != 0 {
		t.Fatal("speculative input")
	}
	release(2, 1)
	d.mark(1, 1, 1, 1)
	d.ack(2)
	send(0, 0)
	if d.enabled || d.pending != 1 || d.ahead != 2 {
		t.Fatal("out of order ACK")
	}
	d.ack(1)
	if !d.enabled || d.pending != 2 || d.base != 1 {
		t.Fatal("promotion")
	}
	send(3, 2)
	d.refresh()
	d.ack(2)
	d.ack(3)
	send(0, 0)
	release(3, 1)
	send(4, 0)
	if d.enabled || d.epoch != 2 || d.ahead != 0 {
		t.Fatal("stale ACK after rebase")
	}
}
