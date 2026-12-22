package main

import (
	"bytes"
	"encoding/json"
	"testing"
	"time"
)

type syntheticCursor struct {
	state cursorState
	shape payload
	reads int
}

func (f *syntheticCursor) cursor(prev uint64, full bool) (cursorState, payload) {
	f.reads++
	if full || prev != f.state.revision {
		return f.state, f.shape
	}
	return f.state, nil
}

func TestCursorLegacyAndPressure(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	s.screen.reset(200, 200)
	f := &syntheticCursor{shape: payload{"kind": "default"}}
	var c cursorStream
	now := time.Now()
	old := c.ready(&s.screen)
	if _, ok := old["cursor"]; ok || (old["sharedFrames"] == 1) != sharedSupported {
		t.Fatal(old)
	}
	c.publish(s, f, now)
	if f.reads != 0 || len(s.out) != 0 {
		t.Fatal("old parent got cursor")
	}
	c.enabled = true
	if c.ready(&s.screen)["cursor"] != 1 {
		t.Fatal("missing private version")
	}
	for len(s.out) < cap(s.out) {
		s.emit("clipboard", payload{"text": "x"})
	}
	c.publish(s, f, now)
	if f.reads != 0 || s.ctx.Err() != nil {
		t.Fatal("output pressure cancelled session")
	}
	for len(s.out) > 0 {
		<-s.out
	}
	s.screen.paused = true
	c.publish(s, f, now)
	if len(s.out) != 0 {
		t.Fatal("paused")
	}
	s.screen.paused = false
	s.screen.pending = 7
	f.state.revision++
	f.shape = payload{"kind": "hidden"}
	c.publish(s, f, now)
	for i := 1; i <= 200; i++ {
		f.state.revision++
		c.publish(s, f, now.Add(time.Duration(i)*time.Second))
	}
	if len(s.out) != 1 || f.reads != 1 || !bytes.Contains((<-s.out).event, []byte(`"kind":"hidden"`)) ||
		s.screen.pending != 7 || s.screen.enabled || s.ctx.Err() != nil {
		t.Fatal("cursor affected flow or blocked")
	}
	if !s.apply(&recordedInput{}, command{Type: "ack", Seq: 7}) || !s.screen.enabled {
		t.Fatal("frame ACK")
	}
}

func TestCursorWireThrottleAndReplay(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	s.screen.reset(200, 200)
	c := cursorStream{enabled: true}
	f := &syntheticCursor{shape: payload{"kind": "rgba", "width": 2, "height": 1, "hotX": 1, "hotY": 0,
		"pixels": []byte{1, 2, 3, 4, 5, 6, 7, 8}}}
	now := time.Now()
	check := func(expected string) {
		t.Helper()
		if len(s.out) != 1 {
			t.Fatal("expected one event")
		}
		b := (<-s.out).event
		if !json.Valid(b) || string(b) != expected {
			t.Fatalf("unexpected cursor %s", b)
		}
	}
	c.publish(s, f, now)
	check(`{"payload":{"epoch":1,"position":null,"shape":{"height":1,"hotX":1,"hotY":0,"kind":"rgba","pixels":"AQIDBAUGBwg=","width":2}},"type":"cursor"}`)
	for i := 0; i < 20; i++ {
		f.state.positioned = true
		f.state.x = uint32(i)
		c.publish(s, f, now.Add(time.Duration(i)*time.Millisecond))
	}
	if len(s.out) != 0 || f.reads != 1 {
		t.Fatal("throttle")
	}
	c.publish(s, f, now.Add(20*time.Millisecond))
	check(`{"payload":{"epoch":1,"position":{"x":19,"y":0}},"type":"cursor"}`)
	c.publish(s, f, now.Add(time.Second))
	if len(s.out) != 0 {
		t.Fatal("duplicate")
	}
	s.screen.refresh()
	c.publish(s, f, now.Add(time.Second))
	check(`{"payload":{"epoch":2,"position":{"x":19,"y":0},"shape":{"height":1,"hotX":1,"hotY":0,"kind":"rgba","pixels":"AQIDBAUGBwg=","width":2}},"type":"cursor"}`)
	s.screen.reset(400, 200)
	f.state.positioned = false
	f.state.revision++
	f.shape = payload{"kind": "default"}
	c.publish(s, f, now.Add(2*time.Second))
	check(`{"payload":{"epoch":3,"position":null,"shape":{"kind":"default"}},"type":"cursor"}`)
}

func TestSharedCursorSamplesBetweenFrames(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	s.screen.reset(200, 200)
	s.screen.pipeline = true
	s.screen.shared = &surface{id: 1}
	f := &syntheticCursor{shape: payload{"kind": "default"}}
	c := cursorStream{enabled: true}
	now := time.Now()
	c.publish(s, f, now)
	if len(s.out) != 1 {
		t.Fatal("initial cursor")
	}
	<-s.out
	f.state.revision++
	c.publish(s, f, now.Add(7*time.Millisecond))
	if len(s.out) != 0 {
		t.Fatal("early cursor")
	}
	c.publish(s, f, now.Add(8*time.Millisecond))
	if len(s.out) != 1 {
		t.Fatal("missed cursor")
	}
}
