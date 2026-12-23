package main

import (
	"encoding/json"
	"slices"
	"strings"
	"testing"
	"time"
)

type pasteMock struct {
	recordedInput
	status  int
	fail    bool
	onClaim func()
	onV     func()
}

func (d *pasteMock) key(code int, ext, down bool) bool {
	if code == 0x2f && down && d.onV != nil {
		d.onV()
	}
	return d.recordedInput.key(code, ext, down)
}

func (d *pasteMock) pasteBegin(b []byte, _ bool) bool {
	if d.fail {
		return false
	}
	d.status = 1
	return d.clipboard(b)
}
func (d *pasteMock) pasteStatus(action int) int {
	if action == 1 && d.onClaim != nil {
		d.onClaim()
	}
	v := d.status
	if action != 0 {
		d.status = 0
	}
	return v
}
func expectPaste(t *testing.T, s *session, id uint64, kind string, ok bool) {
	t.Helper()
	var p struct {
		Type    string
		Payload struct {
			ID uint64
			OK bool
		}
	}
	if len(s.out) == 0 || json.Unmarshal((<-s.out).event, &p) != nil || p.Type != kind || p.Payload.ID != id || p.Payload.OK != ok {
		t.Fatal("wrong receipt")
	}
}

func TestPasteLargeTextAndSingleCommit(t *testing.T) {
	s := newSession(connect{TextToRemote: true})
	defer s.cancel()
	s.screen.enabled = true
	d := new(pasteMock)
	now := time.Now()
	data := strings.Repeat("界", 43690) + "ab"
	if !s.startPaste(d, command{ID: 1, Text: data}, now) || len(d.clip) == 0 || d.textValue != "" {
		t.Fatal("large paste")
	}
	if !s.pollPaste(d, now, 0) || len(s.out) != 0 {
		t.Fatal("early ready")
	}
	d.status = 2
	s.pollPaste(d, now, 0)
	s.pollPaste(d, now, 0)
	expectPaste(t, s, 1, "textPasteReady", false)
	s.pollPaste(d, now, 2)
	if len(d.keys) != 0 || len(s.out) != 0 {
		t.Fatal("stale grant")
	}
	s.pollPaste(d, now, 1)
	s.pollPaste(d, now, 1)
	expectPaste(t, s, 1, "textPasteResult", true)
	if len(s.out) != 0 || !slices.Equal(d.keys, []int{29, 47, -47, -29}) {
		t.Fatal("paste chord")
	}
}
func TestPasteFailsClosed(t *testing.T) {
	for _, reason := range []string{"timeout", "denied", "release", "owner", "revoke", "epoch", "send", "early", "cancel"} {
		t.Run(reason, func(t *testing.T) {
			s := newSession(connect{TextToRemote: true})
			defer s.cancel()
			d := &pasteMock{fail: reason == "send"}
			s.screen.enabled = true
			now := time.Now()
			s.startPaste(d, command{ID: 1, Text: "A"}, now)
			if !d.fail && reason != "early" {
				d.status = 2
				s.pollPaste(d, now, 0)
				expectPaste(t, s, 1, "textPasteReady", false)
			}
			switch reason {
			case "timeout":
				now = now.Add(3 * time.Second)
			case "denied":
				d.status = -1
			case "release":
				s.apply(d, command{Type: "releaseAll"})
			case "owner":
				d.status = 0
			case "revoke":
				s.textToRemote = false
			case "epoch":
				s.screen.epoch++
			case "cancel":
				s.cancel()
			}
			s.pollPaste(d, now, 1)
			expectPaste(t, s, 1, "textPasteResult", false)
			if reason == "timeout" {
				s.startPaste(d, command{ID: 2, Text: "B"}, now)
				d.status = 2
				s.pollPaste(d, now, 1)
			}
			if len(d.keys) != 0 || len(s.out) != 0 {
				t.Fatal("late or unauthorized paste")
			}
		})
	}
}
func TestPasteWireLimits(t *testing.T) {
	for _, tc := range []struct {
		id uint64
		n  int
		ok bool
	}{{0, 1, false}, {1, 0, false}, {4294967296, 1, false}, {4294967295, 131072, true}, {2, 131073, false}} {
		b, _ := json.Marshal(payload{"type": "textPaste", "payload": payload{"id": tc.id, "text": strings.Repeat("x", tc.n)}})
		if _, err := parseCommand(b); (err == nil) != tc.ok {
			t.Fatal("wire limit")
		}
	}
}

func TestStoppedPumpRetainsReleasesAndSlotReceipts(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	s.screen.reset(800, 600)
	s.screen.enabled = true
	s.screen.pending = 9
	s.screen.shared = &surface{id: 4, epoch: 1, seq: 9}
	d := new(orderedInput)
	var want []int
	for i := 0; i < 80; i++ {
		for _, x := range []int{0, i} {
			s.enqueueInput(command{Type: "mouse", Flags: 0x800, X: x})
		}
		s.enqueueInput(command{Type: "mouse", Flags: 0x278, X: i})
		s.enqueueInput(command{Type: "key", ScanCode: 29, Down: true})
		want = append(want, i, 0x800, i, 0x278, 29)
	}
	s.enqueueInput(command{Type: "releaseAll"})
	s.enqueueInput(command{Type: "sharedRelease", ID: 4, Epoch: 1, Seq: 9})
	s.enqueueInput(command{Type: "ack", Seq: 9})
	for len(s.in) > 0 {
		if !s.drain(d) {
			t.Fatal("drain")
		}
	}
	if !slices.Equal(d.order, append(want, -29)) || s.screen.shared.seq != 0 || s.screen.base != 9 {
		t.Fatal("lost boundary")
	}
}

func TestForcedRefreshFirstPaintAndQueueTime(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	d := &s.screen
	d.reset(200, 200)
	d.pipeline, d.queueMetrics = true, true
	d.mark(0, 0, 1, 1)
	d.refresh()
	d.paint(0, 0, 1, 1, true)
	if d.merged != 0 {
		t.Fatal("forced refresh counted")
	}
	d.paint(0, 0, 1, 1, true)
	d.shared = &surface{id: 1, data: make([]byte, 200*200*4)}
	d.queued = time.Now().Add(-10 * time.Millisecond)
	if !s.publishShared(make([]byte, 200*200*4), 800) || len(s.out) != 1 {
		t.Fatal("capture")
	}
	var e struct {
		Payload struct{ Merged, QueueMicros int64 }
	}
	if json.Unmarshal((<-s.out).event, &e) != nil || e.Payload.Merged != 1 || e.Payload.QueueMicros < 10000 {
		t.Fatal("missing queue time")
	}
}

func TestReleaseAlreadyInPipeFencesEarlierCommit(t *testing.T) {
	s := newSession(connect{TextToRemote: true})
	defer s.cancel()
	s.screen.enabled = true
	d := new(pasteMock)
	s.enqueueInput(command{Type: "textPaste", ID: 1, Text: "A"})
	s.drain(d)
	d.status = 2
	s.pollPaste(d, time.Now(), 0)
	expectPaste(t, s, 1, "textPasteReady", false)
	s.enqueueInput(command{Type: "textPasteCommit", ID: 1})
	s.enqueueInput(command{Type: "releaseAll"})
	if !s.drain(d) || len(d.keys) != 0 {
		t.Fatal("release overtaken")
	}
	expectPaste(t, s, 1, "textPasteResult", false)
}

func TestResetDuringPasteClaimReleasesOnlySyntheticCtrl(t *testing.T) {
	s := newSession(connect{TextToRemote: true})
	defer s.cancel()
	s.screen.enabled = true
	d := &pasteMock{onClaim: func() {
		s.enqueueInput(command{Type: "textReset", ID: 9})
	}}
	s.enqueueInput(command{Type: "textPaste", ID: 1, Text: "A"})
	s.drain(d)
	s.enqueueInput(command{Type: "textPasteCommit", ID: 1})
	d.status = 2
	s.pollPaste(d, time.Now(), 0)
	expectPaste(t, s, 1, "textPasteReady", false)
	if !s.drain(d) || len(d.keys) != 0 {
		t.Fatal("premature commit survived the queue")
	}
	s.enqueueInput(command{Type: "textPasteCommit", ID: 1})
	if !s.drain(d) || !slices.Equal(d.keys, []int{29, -29}) {
		t.Fatal("cancellation during claim")
	}
	expectPaste(t, s, 1, "textPasteResult", false)
	expectPaste(t, s, 9, "textResetDone", false)
}

func TestConcurrentResetOnEitherSideOfCommit(t *testing.T) {
	for _, phase := range []string{"before", "after"} {
		t.Run(phase, func(t *testing.T) {
			s := newSession(connect{TextToRemote: true})
			defer s.cancel()
			s.screen.enabled = true
			d := new(pasteMock)
			s.startPaste(d, command{ID: 1, Text: "a"}, time.Now())
			d.status = 2
			s.pollPaste(d, time.Now(), 0)
			expectPaste(t, s, 1, "textPasteReady", false)
			entered, resume := make(chan struct{}), make(chan struct{})
			block := func() {
				close(entered)
				<-resume
			}
			want := []int{29, -29}
			if phase == "before" {
				d.onClaim = block
			} else {
				d.onV = block
				want = []int{29, 47, -47, -29}
			}
			done := make(chan bool, 1)
			go func() { done <- s.pollPaste(d, time.Now(), 1) }()
			select {
			case <-entered:
			case <-time.After(time.Second):
				close(resume)
				t.Fatal("commit did not reach barrier")
			}
			reset := make(chan bool, 1)
			go func() { reset <- s.enqueueInput(command{Type: "textReset", ID: 2}) }()
			select {
			case <-reset:
				close(resume)
			case <-time.After(time.Second):
				close(resume)
				t.Fatal("reset blocked on SDK")
			}
			if !<-done || !s.drain(d) || !slices.Equal(d.keys, want) {
				t.Fatal("wrong key sequence")
			}
			expectPaste(t, s, 1, "textPasteResult", phase == "after")
			expectPaste(t, s, 2, "textResetDone", false)
			s.pollPaste(d, time.Now(), 1)
			if len(s.out) != 0 || !slices.Equal(d.keys, want) {
				t.Fatal("replayed paste")
			}
		})
	}
}

func TestExpiredPasteInQueueAndDelayedReady(t *testing.T) {
	s := newSession(connect{TextToRemote: true})
	defer s.cancel()
	s.screen.enabled = true
	d := new(pasteMock)
	now := time.Now()
	s.apply(d, command{Type: "textPaste", ID: 1, Text: "A", queued: now.Add(-3 * time.Second)})
	expectPaste(t, s, 1, "textPasteResult", false)
	if len(d.clip) != 0 {
		t.Fatal("expired text published")
	}
	s.startPaste(d, command{ID: 2, Text: "B"}, now)
	d.status = 2
	s.pollPaste(d, now.Add(2*time.Second), 0)
	expectPaste(t, s, 2, "textPasteResult", false)
	s.pollPaste(d, now, 2)
	if len(d.keys) != 0 || len(s.out) != 0 {
		t.Fatal("late ready")
	}
}

func TestPublishOnlyAfterFormatACK(t *testing.T) {
	s := newSession(connect{TextToRemote: true})
	defer s.cancel()
	s.screen.enabled = true
	d := new(pasteMock)
	s.screen.w, s.screen.h = 200, 200
	for id := uint64(1); id <= 2; id++ {
		s.enqueueInput(command{Type: "textPublish", ID: id, Text: "文\n字"})
		s.enqueueInput(command{Type: "mouse", Flags: 0x9000})
		if !s.drain(d) || d.status != 1 || !slices.Equal(d.clip, clipboardBytes("文\r\n字")) {
			t.Fatal("menu click canceled publication")
		}
		s.pollPaste(d, time.Now(), id)
		s.pollPaste(d, time.Now(), 0)
		if len(s.out) != 0 || s.pasteReady.Load() != 0 {
			t.Fatal("early receipt")
		}
		d.status = 2
		s.pollPaste(d, time.Now(), 0)
		s.pollPaste(d, time.Now(), id)
		expectPaste(t, s, id, "textPublished", true)
		if len(d.keys) != 0 || len(s.out) != 0 || d.status != 0 {
			t.Fatal("publication injected input or reused ACK")
		}
	}
}

func TestPublishSupersededAndCancelled(t *testing.T) {
	for _, reason := range []string{"timeout", "reset", "claim", "negative", "denied"} {
		t.Run(reason, func(t *testing.T) {
			s := newSession(connect{TextToRemote: true})
			defer s.cancel()
			s.screen.enabled = true
			d := new(pasteMock)
			now := time.Now()
			s.startPaste(d, command{Type: "textPublish", ID: 1, Text: "old"}, now)
			s.startPaste(d, command{Type: "textPublish", ID: 2, Text: "new"}, now)
			expectPaste(t, s, 1, "textPublished", false)
			d.status = 2
			switch reason {
			case "timeout":
				now = now.Add(3 * time.Second)
			case "reset":
				s.enqueueInput(command{Type: "textReset", ID: 3})
			case "claim":
				d.onClaim = func() { s.enqueueInput(command{Type: "releaseAll"}) }
			case "negative":
				d.status = -1
			case "denied":
				s.textToRemote = false
			}
			s.pollPaste(d, now, 0)
			expectPaste(t, s, 2, "textPublished", false)
			if len(d.keys) != 0 || len(s.out) != 0 {
				t.Fatal("late grant")
			}
		})
	}
}

func TestRemoteOfferRetiresBothSidesOfInputQueue(t *testing.T) {
	s := newSession(connect{TextFromRemote: true, TextToRemote: true})
	defer s.cancel()
	s.screen.enabled = true
	seq := uint32(19)
	s.clipSequence = func() uint32 { return seq }
	d := new(pasteMock)
	for id := uint64(1); id <= 3; id++ {
		if id == 2 {
			s.observeRemote(&remoteOffer{1, seq})
		}
		if id == 3 {
			seq++
		}
		if !s.enqueueInput(command{Type: "textPublish", ID: id, Text: "same"}) {
			t.Fatal("queue rejected input")
		}
	}
	for id := uint64(1); id <= 2; id++ {
		s.startPaste(d, <-s.in, time.Now())
		expectPaste(t, s, id, "textPublished", false)
		if len(d.clip) != 0 {
			t.Fatal("old request borrowed the newer Windows sequence")
		}
	}
	s.startPaste(d, <-s.in, time.Now())
	if s.paste.id != 3 || len(d.clip) == 0 {
		t.Fatal("fresh publication rejected")
	}
}

func TestRemoteOfferBlocksOldPublishBeforeBody(t *testing.T) {
	s := newSession(connect{TextFromRemote: true, TextToRemote: true})
	defer s.cancel()
	s.screen.enabled = true
	seq := uint32(7)
	s.clipSequence = func() uint32 { return seq }
	d := new(pasteMock)
	s.enqueueInput(command{Type: "textPublish", ID: 1, Text: "A"})
	s.clipOffer.Store(&remoteOffer{1, seq})
	s.startPaste(d, <-s.in, time.Now())
	var notice struct {
		Type    string
		Payload map[string]uint32
	}
	if len(s.out) != 2 || json.Unmarshal((<-s.out).event, &notice) != nil || notice.Type != "clipboardOffer" ||
		len(notice.Payload) != 2 || notice.Payload["sequence"] != seq || notice.Payload["offer"] != 1 {
		t.Fatal("missing announcement before stale publication receipt")
	}
	expectPaste(t, s, 1, "textPublished", false)
	s.drainClipboard()
	if len(s.out) != 0 || len(d.clip) != 0 || s.paste.id != 0 {
		t.Fatal("queued local copy superseded the menu offer")
	}
	s.queueRemote(1, clipboardBytes("B"))
	s.startPaste(d, command{Type: "textPublish", ID: 2, Text: "A"}, time.Now())
	expectPaste(t, s, 2, "textPublished", false)
	s.drainClipboard()
	var body struct {
		Type    string
		Payload struct{ Text string }
	}
	if len(s.out) != 1 || len(d.clip) != 0 || json.Unmarshal((<-s.out).event, &body) != nil ||
		body.Type != "clipboard" || body.Payload.Text != "B" {
		t.Fatal("remote body lost before delivery")
	}
	seq++
	s.startPaste(d, command{Type: "textPublish", ID: 3, Text: "A"}, time.Now())
	if len(d.clip) == 0 || s.paste.id != 3 {
		t.Fatal("new copy of the same text was blocked")
	}
	d.status = 2
	s.pollPaste(d, time.Now(), 0)
	expectPaste(t, s, 3, "textPublished", true)
}

func TestClipboardOfferBoundBeforeDelayedBody(t *testing.T) {
	s := newSession(connect{TextFromRemote: true})
	defer s.cancel()
	seq := uint32(5)
	s.clipSequence = func() uint32 { return seq }
	b := clipboardBytes("same")
	check := func(kind string, generation uint64, sequence uint32) {
		t.Helper()
		var e struct {
			Type    string
			Payload struct {
				Offer    uint64
				Sequence uint32
				Text     string
			}
		}
		if len(s.out) == 0 || json.Unmarshal((<-s.out).event, &e) != nil ||
			e.Type != kind || e.Payload.Offer != generation || e.Payload.Sequence != sequence ||
			(kind == "clipboard") != (e.Payload.Text == "same") {
			t.Fatal("wrong offer or payload")
		}
	}
	s.clipOffer.Store(&remoteOffer{1, seq})
	seq++
	s.queueRemote(1, b)
	s.drainClipboard()
	check("clipboardOffer", 1, 5)
	s.clipOffer.Store(&remoteOffer{2, seq})
	s.queueRemote(2, b)
	seq++
	s.drainClipboard()
	check("clipboardOffer", 2, 6)
	if len(s.out) != 0 {
		t.Fatal("old response rebound to new local copy")
	}
	for _, id := range []uint64{3, 4} {
		s.clipOffer.Store(&remoteOffer{id, seq})
		s.queueRemote(id-1, b)
		s.queueRemote(id, b)
		s.drainClipboard()
		check("clipboardOffer", id, seq)
		check("clipboard", id, seq)
	}
	s.clipOffer.Store(&remoteOffer{5, seq})
	s.queueRemote(5, b)
	s.clipOffer.Store(&remoteOffer{6, 0})
	s.drainClipboard()
	check("clipboardOffer", 6, 0)
	if len(s.out) != 0 {
		t.Fatal("filtered list retained stale text")
	}
}

func TestNewLocalCopyRetiresRemoteInbox(t *testing.T) {
	s := newSession(connect{TextFromRemote: true})
	defer s.cancel()
	s.queueClipboard(clipboardBytes("old"))
	s.clearClipboardInbox()
	s.drainClipboard()
	if len(s.out) != 0 {
		t.Fatal("superseded response")
	}
	s.queueClipboard(clipboardBytes("old"))
	s.drainClipboard()
	if len(s.out) != 1 {
		t.Fatal("fresh same-text offer dropped")
	}
}

func TestRepeatedClipboardInbox(t *testing.T) {
	s := newSession(connect{TextFromRemote: true})
	defer s.cancel()
	b := clipboardBytes("same")
	s.queueClipboard(b)
	s.queueClipboard(b)
	clear(b)
	s.drainClipboard()
	s.drainClipboard()
	if len(s.out) != 2 {
		t.Fatal("repeat dropped")
	}
	for i := 0; i < 2; i++ {
		var e struct{ Payload struct{ Text string } }
		if json.Unmarshal((<-s.out).event, &e) != nil || e.Payload.Text != "same" {
			t.Fatal("borrowed storage")
		}
	}
}

func (d *pasteMock) resetText() { d.status = 0 }
func TestOwnerResetDropsOldInbox(t *testing.T) {
	s := newSession(connect{TextFromRemote: true})
	defer s.cancel()
	d := new(pasteMock)
	s.queueClipboard(clipboardBytes("A"))
	if !s.apply(d, command{Type: "textReset", ID: 2}) || len(s.clipInbox) != 0 {
		t.Fatal("owner reset")
	}
	expectPaste(t, s, 2, "textResetDone", false)
}
