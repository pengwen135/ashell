package main

import (
	"bytes"
	"encoding/json"
	"testing"
	"time"
)

func TestPacingLimitsAndRecovery(t *testing.T) {
	now := time.Unix(1000, 0)
	d := desktop{}
	p := &d.pace
	p.mode = "auto"
	if p.due(now, &d) || p.target != 30 {
		t.Fatal("idle")
	}
	d.painted = true
	p.published(now)
	p.input(now)
	if p.due(now.Add(16*time.Millisecond), &d) || !p.due(now.Add(17*time.Millisecond), &d) {
		t.Fatal("interaction deadline")
	}
	p.mode = "30"
	if p.due(now.Add(33*time.Millisecond), &d) || !p.due(now.Add(34*time.Millisecond), &d) {
		t.Fatal("30 cap")
	}
	p.mode = "auto"
	p.current.rtt = 400
	if !p.due(now.Add(time.Second), &d) || p.target != 20 {
		t.Fatal("high RTT")
	}
	p.current.rtt = 0
	p.current.bandwidth = 2000
	if !p.due(now.Add(2*time.Second), &d) || p.target != 30 {
		t.Fatal("bandwidth")
	}
	p.current.bandwidth = 0
	d.pending = 12
	if p.due(now.Add(3*time.Second), &d) || !p.blocked {
		t.Fatal("backpressure")
	}
	d.pending = 0
	p.input(now.Add(4 * time.Second))
	if !p.due(now.Add(4*time.Second), &d) || p.target != 30 {
		t.Fatal("slow consumer")
	}
	p.input(now.Add(5 * time.Second))
	if !p.due(now.Add(5*time.Second), &d) || p.target != 60 {
		t.Fatal("recovery")
	}
	p.published(now.Add(5 * time.Second))
	p.receipt(now.Add(5200*time.Millisecond), false)
	if p.cost != 50*time.Millisecond {
		t.Fatal("ack cost")
	}
	p.mode = "60"
	if !p.due(now.Add(6*time.Second), &d) || p.target != 60 {
		t.Fatal("fixed mode")
	}
}

type simulatedSlot struct {
	calls, closed int
	fail          bool
	last          [][6]uint32
}

func (m *simulatedSlot) close() { m.closed++ }
func (m *simulatedSlot) write(data []byte, stride int, parts [][6]uint32, seq uint32) bool {
	m.calls++
	m.last = parts
	return !m.fail && stride == 257*4 && data[3] == 0 && seq == uint32(m.calls)
}

func TestTextureSeparateReleaseAndPresentation(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	d := &s.screen
	d.reset(257, 201)
	d.pipeline = true
	gpu := &simulatedSlot{}
	src := make([]byte, 257*201*4)
	d.shared = &surface{id: 7, texture: gpu, luid: 9, generation: d.epoch, data: make([]byte, len(src)), unmap: func() {}}
	d.mark(0, 0, 1, 1)
	publish := func(kind string) {
		t.Helper()
		if !s.publishPixels(src, 257*4) || len(s.out) != 1 {
			t.Fatal("missing frame", kind)
		}
		var event struct {
			Type    string
			Payload json.RawMessage
		}
		if json.Unmarshal((<-s.out).event, &event) != nil || event.Type != kind {
			t.Fatal("unexpected event", event.Type)
		}
		if kind == "textureFrame" {
			var p struct {
				Format     string
				FenceValue uint64
				Frame      struct {
					Bytes     int
					Seq, Base uint32
					Parts     [][6]uint32
				}
			}
			if json.Unmarshal(event.Payload, &p) != nil || p.Format != "rgba8" || p.FenceValue != uint64(d.seq)*2-1 ||
				p.Frame.Seq != d.seq || p.Frame.Base != d.seq-1 || len(p.Frame.Parts) != 1 || p.Frame.Parts[0] != gpu.last[0] ||
				p.Frame.Bytes != int(gpu.last[0][2]*gpu.last[0][3]*4) {
				t.Fatal("GPU descriptor mismatch", d.seq)
			}
		}
		if kind == "sharedFrame" && !bytes.Contains(event.Payload, []byte(`"full":true`)) {
			t.Fatal("fallback delta")
		}
	}
	apply := func(c command) {
		if !s.apply(&recordedInput{}, c) {
			t.Fatal(c.Type)
		}
	}
	publish("textureFrame")
	d.paint(0, 0, 1, 1, true)
	d.paint(128, 0, 1, 1, true)
	release := command{Type: "sharedRelease", ID: 7, Epoch: d.epoch, Seq: 1}
	stale := release
	stale.Epoch++
	apply(stale)
	if d.shared.seq == 0 {
		t.Fatal("foreign epoch")
	}
	apply(release)
	if d.canCapture() || d.enabled {
		t.Fatal("release was treated as ack")
	}
	apply(command{Type: "ack", Seq: 1})
	publish("textureFrame")
	if len(gpu.last) != 1 || gpu.last[0] != [6]uint32{0, 0, 256, 128, 0, 1024} || d.merged != 1 {
		t.Fatal("dirty runs", gpu.last)
	}
	d.mark(256, 200, 1, 1)
	apply(command{Type: "ack", Seq: 2})
	apply(release)
	if d.canCapture() {
		t.Fatal("stale release")
	}
	release.Seq = 2
	apply(release)
	gpu.fail = true
	publish("textureFailed")
	if d.seq != 2 || gpu.closed != 1 || d.canCapture() {
		t.Fatal("failed lease")
	}
	apply(command{Type: "sharedRefresh", ID: 7, Epoch: d.epoch + 1})
	publish("sharedFrame")
	if d.seq != 3 || gpu.closed != 1 {
		t.Fatal("CPU rebase")
	}
}

func TestTextureCommandsRequireFreshNegotiation(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	bind := command{Type: "textureBind", ID: 8}
	if s.apply(&recordedInput{}, bind) {
		t.Fatal("unnegotiated")
	}
	s.textureReady = true
	s.lastTextureID = 8
	if s.apply(&recordedInput{}, bind) {
		t.Fatal("replayed handle")
	}
	if s.screen.epoch != 0 {
		t.Fatal("changed epoch before validating the binding")
	}
}

func TestPacingSnapshotBackpressure(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	p := &s.screen.pace
	now := time.Unix(10, 0)
	p.mode, p.target = "auto", 30
	for len(s.out) < cap(s.out) {
		s.out <- output{}
	}
	if !s.frameState(now) || s.ctx.Err() != nil || p.reportedMode != "" {
		t.Fatal("advisory canceled the session")
	}
	for len(s.out) > 0 {
		<-s.out
	}
	if !s.frameState(now) || len(s.out) != 1 || bytes.Contains((<-s.out).event, []byte("rttMs")) {
		t.Fatal("unknown RTT")
	}
	p.current.measured = true
	if !s.frameState(now.Add(time.Second)) || len(s.out) != 1 || !bytes.Contains((<-s.out).event, []byte(`"rttMs":0`)) {
		t.Fatal("measured RTT")
	}
}

func TestFrameControlFields(t *testing.T) {
	parse := func(kind string, p payload) bool {
		b, _ := json.Marshal(payload{"type": kind, "payload": p})
		_, err := parseCommand(b)
		return err == nil
	}
	for _, v := range []any{"auto", "30", "60"} {
		if !parse("frameMode", payload{"mode": v}) {
			t.Fatal(v)
		}
	}
	for _, v := range []any{"", 30, nil, "120"} {
		if parse("frameMode", payload{"mode": v}) {
			t.Fatal(v)
		}
	}
	p := payload{"id": 1, "epoch": 2, "generation": 2, "width": 257, "height": 201, "resource": 8, "fence": 12, "handle": 4, "luid": 123, "format": "rgba8"}
	if parse("textureBind", p) != sharedSupported {
		t.Fatal("platform")
	}
	for k, v := range (payload{"epoch": 1, "generation": 0, "resource": 12, "handle": 8, "fence": 13, "format": "bgra8", "luid": 0, "width": 0}) {
		old := p[k]
		p[k] = v
		if parse("textureBind", p) {
			t.Fatal(k)
		}
		p[k] = old
	}
}
