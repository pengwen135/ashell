package main

import (
	"bytes"
	"encoding/binary"
	"image/png"
	"slices"
	"testing"
)

func TestFrameRoundTripAndBackpressure(t *testing.T) {
	const width, height, stride = 257, 257, 1040
	d := desktop{}
	if !d.reset(width, height) || d.enabled {
		t.Fatal("initial state")
	}
	src := make([]byte, stride*height)
	if first, _ := d.capture(src, stride); first != nil {
		t.Fatal("no paint")
	}
	for y := 0; y < height; y++ {
		for x := 0; x < width; x++ {
			i := stride*y + x*4
			src[i], src[i+1], src[i+2] = byte(x), byte(y), 9
		}
	}
	d.mark(-1, -1, 20, 20)
	if _, err := d.capture(src, width*4-1); err == nil {
		t.Fatal("stride")
	}
	first, err := d.capture(src, stride)
	if err != nil || first == nil || len(first.parts) != 9 || d.enabled {
		t.Fatal("full")
	}
	src[0] = 123
	data, err := first.encode()
	if err != nil {
		t.Fatal(err)
	}
	word := func() int { v := int(binary.LittleEndian.Uint32(data)); data = data[4:]; return v }
	for _, value := range []int{1, 1, 1, 0, 1, 9} {
		if word() != value {
			t.Fatal("frame header")
		}
	}
	seen := [2]int{}
	for i := 0; i < 9; i++ {
		x, y, w, h, codec, n := word(), word(), word(), word(), word(), word()
		if x != i%3*128 || y != i/3*128 || w != min(128, width-x) || h != min(128, height-y) {
			t.Fatal("block bounds")
		}
		b := data[:n]
		data = data[n:]
		seen[codec]++
		if codec == 0 {
			if len(b) != w*h*4 || !bytes.Equal(b[:4], []byte{byte(x), byte(y), 9, 255}) {
				t.Fatal("RGBA")
			}
		} else {
			img, e := png.Decode(bytes.NewReader(b))
			if e != nil || img.Bounds().Dx() != w || img.Bounds().Dy() != h {
				t.Fatal("PNG")
			}
			r, g, b, a := img.At(0, 0).RGBA()
			if byte(r>>8) != byte(x) || byte(g>>8) != byte(y) || b != 9*257 || a != 65535 {
				t.Fatal("wrong channels or data aliasing")
			}
		}
	}
	if len(data) != 0 || seen[0] == 0 || seen[1] == 0 {
		t.Fatal("missing codec or trailing payload")
	}
	d.mark(0, 0, 1, 1)
	d.mark(256, 256, 9, 9)
	d.ack(2)
	if b, _ := d.capture(src, stride); b != nil || d.enabled {
		t.Fatal("early ACK")
	}
	d.ack(1)
	if !d.enabled {
		t.Fatal("first ACK")
	}
	delta, err := d.capture(src, stride)
	if err != nil || delta.full || delta.seq != 2 || delta.base != 1 || len(delta.parts) != 2 || delta.parts[0].data[0] != 123 {
		t.Fatal("merged dirty tiles")
	}
	d.ack(1)
	if d.pending != 2 {
		t.Fatal("stale ACK")
	}
	d.refresh()
	rebuilt, _ := d.capture(src, stride)
	if rebuilt == nil || rebuilt.epoch != 2 || rebuilt.seq != 3 || rebuilt.base != 0 || !rebuilt.full {
		t.Fatal("static refresh")
	}
	d.ack(2)
	if d.enabled {
		t.Fatal("old epoch enabled input")
	}
	d.ack(3)
	if again, _ := d.capture(src, stride); again != nil {
		t.Fatal("idle desktop resent")
	}
	d.reset(200, 200)
	if again, _ := d.capture(src, stride); d.enabled || again != nil {
		t.Fatal("resize must wait for paint")
	}
	d.mark(0, 0, 1, 1)
	after, _ := d.capture(src, stride)
	if after.epoch != 3 || after.seq != 4 || !after.full || len(after.parts) != 4 {
		t.Fatal("resize frame")
	}
}
func TestFrameSafety(t *testing.T) {
	var d desktop
	if d.reset(8192, 8192) || d.reset(10, 20) || !d.reset(8192, 2048) {
		t.Fatal("dimensions")
	}
	d.mark(8192, 2048, 10, 10)
	if d.painted {
		t.Fatal("outside paint")
	}
	d.mark(0, 0, 1, 1)
	if _, e := d.capture([]byte{0}, 32768); e == nil {
		t.Fatal("short buffer")
	}
}

type recordedInput struct {
	keys, buttons []int
	textValue     string
	clip          []byte
	width, height int
}

func (r *recordedInput) key(code int, ext, down bool) bool {
	if ext {
		code += 256
	}
	if !down {
		code = -code
	}
	r.keys = append(r.keys, code)
	return true
}
func (r *recordedInput) mouse(x, y, f int) bool     { r.buttons = append(r.buttons, f); return true }
func (r *recordedInput) text(text string) int       { r.textValue = text; return 1 }
func (r *recordedInput) clipboard(data []byte) bool { r.clip = bytes.Clone(data); return true }
func (r *recordedInput) resize(w, h int) bool       { r.width, r.height = w, h; return true }

func TestInputGateAndRelease(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	dev := new(recordedInput)
	s.screen.reset(800, 600)
	key := command{Type: "key", ScanCode: 29, Extended: true, Down: true}
	mouse := command{Type: "mouse", Flags: 0x9000, X: 799, Y: 599}
	text := command{Type: "text", Text: "中文测试"}
	for _, c := range []command{key, mouse, text} {
		s.apply(dev, c)
	}
	if len(dev.keys)+len(dev.buttons)+len(dev.textValue) != 0 {
		t.Fatal("input before first frame")
	}
	s.screen.pending = 42
	for _, c := range []command{{Type: "ack", Seq: 42}, key, mouse, text, {Type: "mouse", X: 800, Flags: 0x800}, {Type: "releaseAll"}, {Type: "releaseAll"}} {
		s.apply(dev, c)
	}
	if len(dev.keys) != 2 || dev.keys[0] != 285 || dev.keys[1] != -285 || len(dev.buttons) != 2 || dev.buttons[1] != 0x1000 || dev.textValue != text.Text {
		t.Fatal("release state")
	}
	s.apply(dev, command{Type: "refresh"})
	s.apply(dev, key)
	if len(dev.keys) != 2 {
		t.Fatal("input while rebuilding")
	}
}
func TestClipboard(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	s.screen.enabled = true
	dev := new(recordedInput)
	c := command{Type: "clipboard", Text: "测试\n🌸"}
	s.apply(dev, c)
	s.remoteClipboard(clipboardBytes(c.Text))
	if dev.clip != nil || len(s.out) != 0 {
		t.Fatal("clipboard disabled")
	}
	s.textToRemote, s.textFromRemote = true, true
	s.apply(dev, c)
	if !bytes.Equal(dev.clip, []byte{0x4b, 0x6d, 0xd5, 0x8b, 13, 0, 10, 0, 0x3c, 0xd8, 0x38, 0xdf, 0, 0}) {
		t.Fatal("UTF-16LE")
	}
	dev.clip = nil // remote replaced the format list without sending new text
	s.apply(dev, c)
	if !bytes.Equal(dev.clip, clipboardBytes(c.Text)) {
		t.Fatal("explicit repeat lost")
	}
	s.remoteClipboard(dev.clip)
	if len(s.out) != 1 {
		t.Fatal("matching remote copy swallowed")
	}
	<-s.out
	s.remoteClipboard(clipboardBytes("来自远端"))
	s.remoteClipboard(clipboardBytes("来自远端"))
	if len(s.out) != 2 || !bytes.Contains((<-s.out).event, []byte("来自远端")) {
		t.Fatal("expected both remote clipboard events")
	}
}

func TestResizeOnNextPump(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	s.screen.enabled = true
	dev := new(recordedInput)
	s.in <- command{Type: "resize", Width: 400, Height: 300}
	s.in <- command{Type: "resize", Width: 600, Height: 320}
	if !s.drain(dev) || dev.width != 600 || dev.height != 320 || s.layout.Type != "" {
		t.Fatal("resize delayed or stale")
	}
}

type orderedInput struct {
	recordedInput
	order []int
}

func (r *orderedInput) mouse(x, y, f int) bool {
	r.order = append(r.order, x, f)
	return true
}
func (r *orderedInput) key(code int, ext, down bool) bool {
	if !down {
		code = -code
	}
	r.order = append(r.order, code)
	return true
}

func TestInputWakeAndMoveBarriers(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	s.screen.reset(800, 600)
	s.screen.enabled = true
	wakes := 0
	s.setWake(func() { wakes++ })
	push := func(c command) {
		t.Helper()
		if !s.enqueueInput(c) {
			t.Fatal("overflow")
		}
	}
	move := func(x int) { push(command{Type: "mouse", Flags: 0x800, X: x}) }
	for i := 0; i < 500; i++ {
		move(i)
	}
	push(command{Type: "mouse", Flags: 0x9000, X: 500})
	move(501)
	move(502)
	push(command{Type: "key", ScanCode: 29, Down: true})
	move(503)
	push(command{Type: "mouse", Flags: 0x278, X: 504})
	push(command{Type: "mouse", Flags: 0x1000, X: 505})
	push(command{Type: "key", ScanCode: 29})
	if wakes != 8 || len(s.in) != 8 {
		t.Fatal("wake count", wakes)
	}
	dev := &orderedInput{}
	if !s.drain(dev) || !slices.Equal(dev.order, []int{499, 0x800, 500, 0x9000, 502, 0x800, 29, 503, 0x800, 504, 0x278, 505, 0x1000, -29}) {
		t.Fatal("input order", dev.order)
	}
	for i := 0; i < 33; i++ {
		push(command{Type: "releaseAll"})
	}
	if !s.drain(dev) || len(s.in) != 1 || wakes != 42 {
		t.Fatal("missing wake on backlog")
	}
	s.setWake(nil)
	s.signalInput()
	if wakes != 42 {
		t.Fatal("wake after retirement")
	}
}
