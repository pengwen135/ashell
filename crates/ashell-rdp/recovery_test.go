package main

import (
	"bytes"
	"testing"
	"time"
)

func TestAVCRecoveryFencesOldLeaseAndRequiresEveryPixel(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	d := &s.screen
	d.reset(257, 201)
	d.pending, d.seq, d.enabled = 7, 7, true
	gpu := &simulatedSlot{}
	unmapped := 0
	d.shared = &surface{id: 9, seq: 7, epoch: 1, texture: gpu, unmap: func() { unmapped++ }}
	dev := &pasteMock{status: 1}
	s.paste.id = 17
	s.textToRemote = true
	now := time.Unix(123, 0)
	if !s.resetForRecovery(dev, now) || s.resetForRecovery(dev, now) {
		t.Fatal("must reset exactly once")
	}
	expectPaste(t, s, 17, "textPasteResult", false)
	if len(s.out) != 1 || !bytes.Contains((<-s.out).event, []byte(`"type":"resize"`)) || !s.textToRemote || dev.status != 0 {
		t.Fatal("resize barrier or authorization")
	}
	if d.shared != nil || gpu.closed != 1 || unmapped != 1 || d.epoch != 2 || d.pending != 0 {
		t.Fatal("old lease")
	}
	d.ack(7)
	d.paint(0, 0, 257, 201, true)
	if d.enabled || d.canCapture() || d.resumeRecovery(now) {
		t.Fatal("old ACK or paint before confirm")
	}
	d.recovery.begin(d.w, d.h)
	for i := 0; i < 2; i++ {
		d.recovery.cover(d.w, d.h, -10, 0, 138, 201)
	}
	d.recovery.cover(d.w, d.h, 129, 0, 256, 201)
	if d.recovery.missing != 201 || d.resumeRecovery(now) || d.canCapture() {
		t.Fatal("overlap filled gap")
	}
	d.recovery.cover(d.w, d.h, 128, 0, 1, 201)
	if d.canCapture() || !d.resumeRecovery(now) || d.enabled {
		t.Fatal("publication before resume or input before ACK")
	}
	b, err := d.capture(make([]byte, d.w*d.h*4), d.w*4)
	if err != nil || b == nil || !b.full || b.seq != 8 || b.base != 0 || b.epoch != 2 {
		t.Fatal("missing independent full frame")
	}
	d.ack(7)
	if d.enabled {
		t.Fatal("late ACK")
	}
	d.ack(8)
	if !d.enabled {
		t.Fatal("new ACK")
	}
}

func TestAVCRecoveryRepeatedCacheDamageFencesPublication(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	dev := &recordedInput{}
	d := &s.screen
	d.reset(200, 200)
	src := make([]byte, 200*200*4)
	now := time.Unix(123, 0)
	// Initial repair, a rejected cache copy that remains damaged, then a
	// rejection repaired in the same dispatch. All need independent bases.
	for seq := uint32(1); seq <= 3; seq++ {
		d.paint(0, 0, 1, 1, true)
		if !s.ensureRecovery(dev, now) || d.epoch != seq+1 || len(s.out) != 1 ||
			!bytes.Contains((<-s.out).event, []byte(`"type":"resize"`)) {
			t.Fatal("missing epoch barrier", seq)
		}
		if seq == 2 {
			later := now.Add(4 * time.Second)
			if !s.ensureRecovery(dev, later) || !d.recovery.deadline.Equal(now.Add(5*time.Second)) || d.epoch != 3 {
				t.Fatal("repeated damage extended recovery")
			}
			now = later
		}
		d.ack(seq - 1)
		d.paint(0, 0, 200, 200, true)
		if d.enabled || !s.publishPixels(src, 800) || len(s.out) != 0 || d.seq != seq-1 {
			t.Fatal("publication during quarantine", seq)
		}
		d.recovery.begin(200, 200)
		d.recovery.cover(200, 200, 0, 0, 200, 200)
		if !d.resumeRecovery(now) || !s.publishPixels(src, 800) || len(s.out) != 1 {
			t.Fatal("verified redraw blocked", seq)
		}
		b := (<-s.out).frame
		if b == nil || !b.full || b.base != 0 || b.seq != seq || b.epoch != seq+1 {
			t.Fatal("stale delta after repair", seq)
		}
		s.busy.Store(false)
		if seq == 1 {
			d.ack(seq)
			if !d.enabled {
				t.Fatal("first repair never became interactive")
			}
		}
		now = now.Add(time.Second)
	}
}

func TestAVCRecoveryTimeoutWithoutSDKVerdict(t *testing.T) {
	var d desktop
	d.reset(640, 480)
	now := time.Unix(123, 0)
	if !d.recovery.start(now) {
		t.Fatal("first failure")
	}
	for i := 0; i < 5; i++ {
		at := now.Add(time.Duration(i) * time.Second)
		d.paint(0, 0, 640, 480, true)
		if !d.recovery.withinDeadline(at) || d.recovery.start(at) || d.canCapture() || d.resumeRecovery(at) {
			t.Fatal("untrusted picture", i)
		}
	}
	if d.recovery.withinDeadline(now.Add(5*time.Second)) || d.enabled {
		t.Fatal("timeout extended")
	}
}

func TestAVCRecoveryResizeCannotExtendDeadline(t *testing.T) {
	var d desktop
	d.reset(300, 300)
	now := time.Unix(123, 0)
	d.recovery.start(now)
	d.recovery.begin(d.w, d.h)
	d.recovery.cover(d.w, d.h, 0, 0, 300, 299)
	d.reset(320, 200)
	if d.recovery.missing != 320*200 || d.recovery.start(now.Add(4*time.Second)) {
		t.Fatal("new dimensions must restart only coverage")
	}
	d.recovery.cover(d.w, d.h, 0, 0, 320, 200)
	if !d.recoveryReady(now.Add(4*time.Second)) || d.resumeRecovery(now.Add(5*time.Second)) || d.canCapture() {
		t.Fatal("expired frame")
	}
}

func TestAVCRecoveryRejects257DisjointRectsAndMergedEndPaint(t *testing.T) {
	var d desktop
	d.reset(513, 200)
	now := time.Unix(123, 0)
	d.recovery.start(now)
	d.recovery.begin(d.w, d.h)
	for x := 0; x < 513; x += 2 {
		d.recovery.cover(d.w, d.h, x, 0, 1, d.h)
	}
	// The SDK may coalesce all invalidations into this single bounding box.
	d.paint(0, 0, 513, 200, true)
	if d.recovery.missing != 256*200 || d.resumeRecovery(now) || d.canCapture() {
		t.Fatal("coalesced paint filled holes")
	}
	d.recovery.begin(d.w, d.h)
	d.recovery.cover(d.w, d.h, 0, 0, 512, 200)
	if d.recoveryReady(now) {
		t.Fatal("borrowed final column from an earlier snapshot")
	}
	d.recovery.cover(d.w, d.h, 512, 0, 1, 200)
	if !d.resumeRecovery(now) || !d.canCapture() || !d.full {
		t.Fatal("verified full redraw blocked")
	}
}
