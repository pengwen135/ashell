//go:build cgo && windows && (amd64 || arm64)

package main

import (
	"fmt"
	"io"
	"os"
	"testing"
)

// Invoked only by the Rust cross-process test via go test -c. Real mapping,
// pixel capture, transport, control and release code. Never opens a network.
func TestSharedPipePeer(t *testing.T) {
	if os.Getenv("ASHELL_RDP_TEST_PIPE") != "1" {
		t.Skip("requires Rust parent")
	}
	s := newSession(connect{})
	go s.writeLoop(os.Stdout)
	defer s.finish()
	defer s.screen.closeShared()
	dev := &recordedInput{}
	d := &s.screen
	var stride int
	var src []byte
	initFrame := func(w, h int) {
		if !d.reset(w, h) {
			t.Fatal("reset")
		}
		stride = w*4 + 16
		src = make([]byte, stride*h)
		for y := 0; y < h; y++ {
			for x := 0; x < w; x++ {
				i := y*stride + x*4
				src[i], src[i+1], src[i+2] = byte(x), byte(y), 75
			}
		}
		d.mark(0, 0, w, h)
	}
	initFrame(1920, 1080)
	ready := payload{"width": d.w, "height": d.h, "sharedFrames": 1}
	d.pipeline = os.Getenv("ASHELL_RDP_PIPELINE") == "1"
	if d.pipeline {
		ready["sharedPipeline"] = 1
		if os.Getenv("ASHELL_RDP_TEST_TEXTURE") == "1" {
			ready["textureV1"] = "ashell-dx-shared-v1"
		}
	}
	s.emit("ready", ready)
	for {
		b, err := packet(os.Stdin)
		if err == io.EOF {
			return
		}
		if err != nil {
			t.Fatal(err)
		}
		c, err := parseCommand(b)
		if err != nil {
			t.Fatal(err)
		}
		if c.Type == "disconnect" {
			return
		}
		if c.Type == "resize" {
			initFrame(c.Width, c.Height)
			s.emit("resize", payload{"width": d.w, "height": d.h})
		} else if !s.apply(dev, c) {
			t.Fatal("apply")
		}
		// In the negotiated test, paint the first delta on slot release,
		// before the full frame's GPU receipt. Keep later fixtures unchanged.
		paint := c.Type == "ack" && d.enabled
		if d.pipeline && c.Seq == 2 {
			paint = c.Type == "sharedRelease"
		}
		if paint {
			src[(d.h-1)*stride+(d.w-1)*4] = 66
			d.mark(d.w-1, d.h-1, 1, 1)
		}
		if c.Type == "releaseAll" || c.Type == "sharedStop" {
			continue
		}
		m := d.shared
		if !s.publishPixels(src, stride) {
			t.Fatal("capture")
		}
		if m != nil && m.generation != 0 {
			stages := [...]string{"ready", "loader", "adapter", "device", "resource", "texture", "fence", "descriptor", "ownership", "bounds", "signal", "removed"}
			fmt.Fprintf(os.Stderr, "DX stage=%s status=%08x seq=%d gpu=%t\n", stages[m.stage], m.status, d.seq, m.texture != nil)
		}
	}
}
