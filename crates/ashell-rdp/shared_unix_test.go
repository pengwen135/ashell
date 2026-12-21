//go:build cgo && (linux || darwin) && (amd64 || arm64) && !android && !ios

package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"io"
	"os"
	"strconv"
	"strings"
	"syscall"
	"testing"
)

func TestUnixFramesNeverAcceptHandlesOrPaths(t *testing.T) {
	valid := payload{"id": 7, "epoch": 2, "width": 257, "height": 201}
	parse := func(p payload) error {
		b, _ := json.Marshal(payload{"type": "sharedBind", "payload": p})
		_, err := parseCommand(b)
		return err
	}
	if parse(valid) != nil {
		t.Fatal("valid Unix descriptor metadata")
	}
	for k, v := range (payload{"fd": 3, "handle": 16, "path": "/tmp/ignored", "slot": 0,
		"width": 8193, "height": -1, "id": 0, "epoch": 0, "bytes": 1}) {
		old, exists := valid[k]
		valid[k] = v
		if parse(valid) == nil {
			t.Fatal(k)
		}
		if exists {
			valid[k] = old
		} else {
			delete(valid, k)
		}
	}
	if parse(payload{"id": 7, "epoch": 2, "width": 8192, "height": 8192}) == nil {
		t.Fatal("oversize")
	}
	var c cursorStream
	s := newSession(connect{})
	defer s.cancel()
	if !s.screen.reset(257, 201) || !s.emit("ready", c.ready(&s.screen)) {
		t.Fatal("ready")
	}
	if msg := (<-s.out).event; bytes.Contains(msg, []byte("SharedFrames")) || bytes.Contains(msg, []byte("sharedFrames")) {
		t.Fatal("legacy parent received shared opt-in")
	}
	var wire bytes.Buffer
	cmd, _ := json.Marshal(payload{"type": "sharedBind", "payload": valid})
	if err := writePacket(&wire, jsonKind, cmd); err != nil {
		t.Fatal(err)
	}
	s.readLoop(&wire)
	if !s.badInput.Load() || len(s.in) != 0 {
		t.Fatal("unnegotiated binding reached pump")
	}
}

func TestUnixChannelRejectsForeignAndMalformedDescriptors(t *testing.T) {
	guard, err := os.CreateTemp(t.TempDir(), "guard")
	if err != nil {
		t.Fatal(err)
	}
	defer guard.Close()
	cookie := strings.Repeat("a", 32)
	token := func(fd int) string { return "1:" + strconv.Itoa(fd) + ":" + cookie }
	for _, v := range []string{"", "1:2:" + cookie, "1:-1:" + cookie, token(int(guard.Fd())), token(2147483647)} {
		if takeChannel(v) != nil {
			t.Fatal("accepted invalid channel")
		}
	}
	if _, err := guard.Stat(); err != nil {
		t.Fatal("closed guard")
	}
	pair, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_DGRAM, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer syscall.Close(pair[0])
	if _, err := syscall.Write(pair[0], []byte(cookie)); err != nil {
		t.Fatal(err)
	}
	if takeChannel("1:"+strconv.Itoa(pair[1])+":"+strings.Repeat("b", 32)) != nil {
		t.Fatal("accepted a foreign socket greeting")
	}
	ch := takeChannel(token(pair[1]))
	if ch == nil {
		syscall.Close(pair[1])
		t.Fatal("private channel")
	}
	defer ch.close()
	cmd := command{Type: "sharedBind", ID: 1, Epoch: 2, Width: 200, Height: 200}
	var tag [20]byte
	binary.LittleEndian.PutUint64(tag[:], cmd.ID)
	binary.LittleEndian.PutUint32(tag[8:], cmd.Epoch)
	binary.LittleEndian.PutUint32(tag[12:], uint32(cmd.Width))
	binary.LittleEndian.PutUint32(tag[16:], uint32(cmd.Height))
	if _, err := ch.bind(cmd); err == nil {
		t.Fatal("missing rights")
	}
	if err := guard.Truncate(200 * 200 * 4); err != nil {
		t.Fatal(err)
	}
	fd := int(guard.Fd())
	tag[0] ^= 1
	if err := syscall.Sendmsg(pair[0], tag[:], syscall.UnixRights(fd), nil, 0); err != nil {
		t.Fatal(err)
	}
	if _, err := ch.bind(cmd); err == nil {
		t.Fatal("foreign binding tag")
	}
	tag[0] ^= 1
	many := make([]int, 40)
	for i := range many {
		many[i] = fd
	}
	for _, fds := range [][]int{nil, {fd}, {fd, fd}, many} {
		var rights []byte
		if len(fds) > 0 {
			rights = syscall.UnixRights(fds...)
		}
		if err := syscall.Sendmsg(pair[0], tag[:], rights, nil, 0); err != nil {
			t.Fatal(err)
		}
		if _, err := ch.bind(cmd); err == nil {
			t.Fatal("accepted ordinary file or extra descriptors")
		}
	}
	if _, err := guard.Stat(); err != nil {
		t.Fatal("closed original")
	}
}

func TestUnixFailedStoreRebasesCanvasWithoutSequenceHole(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	d := &s.screen
	if !d.reset(200, 200) {
		t.Fatal("reset")
	}
	d.mark(0, 0, 1, 1)
	closed := 0
	src := make([]byte, 200*200*4)
	d.shared = &surface{id: 4, data: make([]byte, len(src)), unmap: func() { closed++ },
		store: func([]byte) error { return syscall.ENOSPC }}
	if !s.publishPixels(src, 800) || d.seq != 0 || d.pending != 0 || closed != 1 || !d.paused ||
		len(s.out) != 1 || !bytes.Contains((<-s.out).event, []byte("sharedFailed")) {
		t.Fatal("store failure")
	}
	if !s.apply(&recordedInput{}, command{Type: "refresh"}) || !s.publishPixels(src, 800) || len(s.out) != 1 {
		t.Fatal("refresh")
	}
	if frame := (<-s.out).frame; frame == nil || frame.seq != 1 || !frame.full || frame.epoch != 2 {
		t.Fatal("canvas watermark")
	}
}

// Rust invokes only this test in a separately built product cgo test binary.
// Use the production socket, command parser, capture, writer and cleanup.
func TestUnixSharedPipePeer(t *testing.T) {
	if os.Getenv("ASHELL_RDP_TEST_PIPE") != "1" {
		t.Skip("requires Rust parent")
	}
	s := newSession(connect{})
	go s.writeLoop(os.Stdout)
	defer s.finish()
	dev := &recordedInput{}
	d := &s.screen
	var stride int
	var src []byte
	reset := func(w, h int) {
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
	reset(257, 201)
	var c cursorStream
	if !s.emit("ready", c.ready(d)) {
		t.Fatal("ready")
	}
	for {
		data, err := packet(os.Stdin)
		if err == io.EOF {
			return
		}
		if err != nil {
			t.Fatal(err)
		}
		cmd, err := parseCommand(data)
		if err != nil {
			t.Fatal(err)
		}
		switch cmd.Type {
		case "disconnect":
			return
		case "resize":
			reset(cmd.Width, cmd.Height)
			s.emit("resize", payload{"width": d.w, "height": d.h})
			continue
		default:
			if !s.apply(dev, cmd) {
				t.Fatal("apply")
			}
		}
		if cmd.Type == "ack" && d.enabled {
			src[(d.h-1)*stride+(d.w-1)*4] = 66
			d.mark(d.w-1, d.h-1, 1, 1)
		}
		if cmd.Type != "releaseAll" && cmd.Type != "sharedStop" && !s.publishPixels(src, stride) {
			t.Fatal("capture")
		}
	}
}
