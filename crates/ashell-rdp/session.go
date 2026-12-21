package main

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"io"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"unicode/utf16"
)

type payload map[string]any
type output struct {
	event []byte
	frame *batch
}
type session struct {
	ctx                          context.Context
	cancel                       context.CancelFunc
	host                         string
	port                         int
	textToRemote, textFromRemote bool
	in                           chan command
	out                          chan output
	writerDone                   chan struct{}
	busy                         atomic.Bool
	badInput                     atomic.Bool
	waiting                      atomic.Bool
	decision                     chan bool
	screen                       desktop
	driveMode                    atomic.Uint32
	drive                        *driveObserver
	files                        *fileClipboard
	mapping                      *directoryMapping
	channel                      frameChannel
	sharedReady                  atomic.Bool
	clipboardMu                  sync.Mutex
	lastClip                     string
	keys                         [512]bool
	buttons, mouseX, mouseY      int
	layout                       command
	failure                      string
}

func newSession(c connect) *session {
	ctx, cancel := context.WithCancel(context.Background())
	return &session{mapping: newMapping(c.Mapping), files: newFileClipboard(c), channel: inheritedFrames(), ctx: ctx, cancel: cancel, host: c.Host, port: c.Port, textToRemote: c.TextToRemote, textFromRemote: c.TextFromRemote,
		in: make(chan command, 128), out: make(chan output, 16), writerDone: make(chan struct{}), decision: make(chan bool, 1)}
}
func (s *session) send(o output) bool {
	select {
	case s.out <- o:
		return true
	default:
		s.cancel()
		return false
	}
}
func (s *session) emit(kind string, p payload) bool {
	if kind == "ready" && s.channel != nil {
		p["unixSharedFrames"] = 1
		s.sharedReady.Store(true)
	}
	b, err := json.Marshal(payload{"type": kind, "payload": p})
	if err != nil || len(b) > maxJSON {
		return false
	}
	return s.send(output{event: b})
}

// An advisory must never displace a frame or cancel a busy session.
func (s *session) warnLimit() {
	if len(s.out)+2 >= cap(s.out) {
		return
	}
	b, _ := json.Marshal(payload{"type": "fileWarning", "payload": payload{"code": "RDP_DRIVE_LIMIT"}})
	select {
	case s.out <- output{event: b}:
	default:
	}
}

func (s *session) report(code string) {
	s.emit("error", payload{"code": code, "message": "RDP connection or operation failed"})
}
func (s *session) writeLoop(w io.Writer) {
	defer close(s.writerDone)
	defer s.cancel()
	var files <-chan filePacket
	var mapping <-chan mappingPacket
	if s.mapping != nil {
		mapping = s.mapping.out
	}
	if s.files != nil {
		files = s.files.out
	}
	for {
		var item output
		var ok bool
		select {
		case item, ok = <-s.out:
		default:
			select {
			case item, ok = <-s.out:
			case p := <-mapping:
				if s.ctx.Err() == nil && !s.mapping.write(w, p) {
					return
				}
				continue
			case p := <-files:
				if s.ctx.Err() == nil && !s.files.write(w, p) {
					return
				}
				continue
			}
		}
		if !ok {
			return
		}
		if item.frame != nil {
			data, err := item.frame.encode()
			if err != nil || writePacket(w, frameKind, data) != nil {
				return
			}
			s.busy.Store(false)
		} else if writePacket(w, jsonKind, item.event) != nil {
			return
		}
	}
}
func (s *session) readLoop(r io.Reader) {
	defer s.cancel()
	for {
		data, err := packet(r)
		if err != nil {
			if err != io.EOF {
				s.badInput.Store(true)
			}
			return
		}
		cmd, err := parseCommand(data)
		clear(data)
		if err != nil || (unixFrames && strings.HasPrefix(cmd.Type, "shared") && !s.sharedReady.Load()) {
			s.badInput.Store(true)
			return
		}
		if cmd.Mapping != nil {
			if s.mapping == nil || !s.mapping.enabled.Load() {
				s.badInput.Store(true)
				return
			}
			if !s.mapping.accept(cmd.Mapping) {
				return
			}
			continue
		}
		if cmd.File != nil {
			if s.files == nil || !s.files.enabled.Load() {
				s.badInput.Store(true)
				return
			}
			s.files.enqueue(cmd.File)
			continue
		}
		switch cmd.Type {
		case "driveStop":
			s.driveMode.Store(2)
		case "driveLimit":
			s.driveMode.CompareAndSwap(0, 1)
		case "driveResume":
			s.driveMode.CompareAndSwap(1, 0)
		case "disconnect":
			return
		case "certificateDecision":
			if s.waiting.CompareAndSwap(true, false) {
				s.decision <- cmd.Accept
			}
		default:
			select {
			case s.in <- cmd:
			default:
				s.badInput.Store(true)
				return
			}
		}
	}
}

// Shutdown never waits on a parent that stopped reading the pipe.
func (s *session) finish() {
	s.screen.closeShared()
	if s.channel != nil {
		s.sharedReady.Store(false)
		s.channel.close()
	}
	s.cancel()
	if s.badInput.Load() {
		s.report("RDP_INVALID_IPC")
	}
	s.emit("closed", payload{})
	close(s.out)
	select {
	case <-s.writerDone:
	case <-time.After(750 * time.Millisecond):
	}
}

func clipboardBytes(text string) []byte {
	text = strings.ReplaceAll(strings.ReplaceAll(text, "\r\n", "\n"), "\n", "\r\n")
	units := utf16.Encode([]rune(text))
	b := make([]byte, 2*len(units)+2)
	for i, u := range units {
		binary.LittleEndian.PutUint16(b[i*2:], u)
	}
	clear(units)
	return b
}
func (s *session) remoteClipboard(data []byte) {
	if !s.textFromRemote || s.ctx.Err() != nil || len(data) < 2 || len(data)%2 != 0 || len(data) > 4*maxClipboard+2 {
		return
	}
	units := make([]uint16, 0, len(data)/2)
	for len(data) >= 2 {
		u := binary.LittleEndian.Uint16(data)
		data = data[2:]
		if u == 0 {
			break
		}
		units = append(units, u)
	}
	text := strings.ReplaceAll(string(utf16.Decode(units)), "\r\n", "\n")
	clear(units)
	if len(text) > maxClipboard {
		return
	}
	s.clipboardMu.Lock()
	defer s.clipboardMu.Unlock()
	if text != s.lastClip {
		s.lastClip = text
		s.emit("clipboard", payload{"text": text})
	}
}

type input interface {
	key(code int, extended, down bool) bool
	mouse(x, y, flags int) bool
	text(string) int
	clipboard([]byte) bool
	resize(width, height int) bool
}

func (s *session) release(dev input) bool {
	ok := true
	for i, down := range s.keys {
		if down {
			ok = dev.key(i&255, i >= 256, false) && ok
			s.keys[i] = false
		}
	}
	for button := 0x1000; button <= 0x4000; button <<= 1 {
		if s.buttons&button != 0 {
			ok = dev.mouse(s.mouseX, s.mouseY, button) && ok
		}
	}
	s.buttons = 0
	return ok
}

func (s *session) apply(dev input, c command) bool {
	d := &s.screen
	switch c.Type {
	case "ack":
		d.ack(c.Seq)
		return true
	case "releaseAll":
		return s.release(dev)
	case "sharedRelease":
		if m := d.shared; m != nil && m.id == c.ID && c.Slot == 0 && c.Seq == m.seq && c.Epoch == m.epoch {
			m.seq = 0
		}
		return true
	case "sharedStop":
		if d.shared != nil && d.shared.id == c.ID {
			d.closeShared()
			d.paused, d.enabled, d.pending = true, false, 0
		}
		return true
	case "sharedBind", "sharedRefresh":
		if !s.release(dev) || d.epoch == ^uint32(0) {
			return false
		}
		d.refresh()
		if c.Type == "sharedBind" {
			d.closeShared()
			var m *surface
			var err error
			if s.channel != nil {
				m, err = s.channel.bind(c)
			} else {
				m, err = openShared(c)
			}
			if err == nil {
				d.shared = m
				if c.Width != d.w || c.Height != d.h {
					d.closeShared()
				}
			}
		}
		// A resize can overtake a queued bind even when the size ends up
		// unchanged. Consume its duplicate handle but never publish to it.
		if d.shared == nil || d.shared.id != c.ID || d.epoch != c.Epoch {
			d.closeShared()
			return s.emit("sharedFailed", payload{"id": c.ID})
		}
		// Mapping receipt only. This is independent of paint and ACK, so a
		// desktop with no first paint cannot strand a handle in transit.
		return c.Type != "sharedBind" || s.emit("sharedBound", payload{"id": c.ID})
	case "refresh":
		if !s.release(dev) || d.epoch == ^uint32(0) {
			return false
		}
		d.closeShared()
		d.refresh()
		return true
	}
	if !d.enabled {
		return true
	}
	switch c.Type {
	case "key":
		i := c.ScanCode
		if c.Extended {
			i += 256
		}
		if !dev.key(c.ScanCode, c.Extended, c.Down) {
			return false
		}
		s.keys[i] = c.Down
	case "mouse":
		if c.X >= d.w || c.Y >= d.h {
			return true
		}
		if !dev.mouse(c.X, c.Y, c.Flags) {
			return false
		}
		s.mouseX, s.mouseY = c.X, c.Y
		if c.Flags&0x8000 != 0 {
			s.buttons |= c.Flags & 0x7000
		} else {
			s.buttons &^= c.Flags & 0x7000
		}
	case "text":
		if len(c.Text) > 0 {
			switch dev.text(c.Text) {
			case -1:
				s.report("RDP_UNICODE_UNAVAILABLE")
			case 0:
				return false
			}
		}
	case "clipboard":
		if !s.textToRemote || s.ctx.Err() != nil {
			return true
		}
		text := strings.ReplaceAll(c.Text, "\r\n", "\n")
		// Explicit sends reclaim clipboard ownership even for the same text.
		// Only remoteClipboard suppresses echoes.
		buf := clipboardBytes(text)
		ok := dev.clipboard(buf)
		clear(buf)
		if !ok {
			s.report("RDP_CLIPBOARD_UNAVAILABLE")
			return true
		}
		s.clipboardMu.Lock()
		s.lastClip = text
		s.clipboardMu.Unlock()
	case "resize":
		s.layout = c
	}
	return true
}
func (s *session) drain(dev input) bool {
	for i := 0; i < 32; i++ {
		select {
		case c := <-s.in:
			if !s.apply(dev, c) {
				return false
			}
		default:
			goto layout
		}
	}
layout:
	// Vue already debounces. Coalesce only commands in this pump.
	if c := s.layout; c.Type == "resize" {
		s.layout = command{}
		if s.screen.enabled && (s.screen.w != c.Width || s.screen.h != c.Height) &&
			!dev.resize(c.Width, c.Height) {
			s.report("RDP_RESIZE_UNAVAILABLE")
		}
	}
	return true
}

func (s *session) publishPixels(src []byte, stride int) bool {
	if s.screen.shared != nil {
		return s.publishShared(src, stride)
	}
	b, err := s.screen.capture(src, stride)
	if err != nil {
		return false
	}
	if b != nil {
		s.busy.Store(true)
		return s.send(output{frame: b})
	}
	return true
}
