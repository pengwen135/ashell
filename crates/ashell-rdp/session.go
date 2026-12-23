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
type remoteOffer struct {
	generation uint64
	sequence   uint32
}

type clipMessage struct {
	data  []byte
	offer *remoteOffer
}

type session struct {
	ctx                          context.Context
	cancel                       context.CancelFunc
	host                         string
	port                         int
	textToRemote, textFromRemote bool
	in                           chan command
	moveMu                       sync.Mutex
	tail                         *pointerMove
	wakeMu                       sync.Mutex
	wake                         func()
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
	textureReady                 bool
	lastTextureID                uint64
	paste                        pasteState
	audio                        *audioPlayback
	pasteFence                   atomic.Uint64
	publishFence                 atomic.Uint64
	pasteReady                   atomic.Uint64
	clipInbox                    chan clipMessage
	clipOffer                    atomic.Pointer[remoteOffer]
	clipReported                 *remoteOffer
	clipSequence                 func() uint32
	keys                         [512]bool
	buttons, mouseX, mouseY      int
	layout                       command
	failure                      string
}

func newSession(c connect) *session {
	ctx, cancel := context.WithCancel(context.Background())
	s := &session{mapping: newMapping(c.Mapping), files: newFileClipboard(c), channel: inheritedFrames(), ctx: ctx, host: c.Host, port: c.Port, textToRemote: c.TextToRemote, textFromRemote: c.TextFromRemote,
		clipInbox: make(chan clipMessage, 4), in: make(chan command, 256), out: make(chan output, 16), writerDone: make(chan struct{}), decision: make(chan bool, 1)}
	s.cancel = func() {
		s.pasteFence.Add(1)
		s.publishFence.Add(1)
		cancel()
	}
	return s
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
	if kind == "ready" {
		s.textureReady = sharedSupported && s.screen.pipeline && p["textureV1"] == "ashell-dx-shared-v1"
	}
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
			if !s.enqueueInput(cmd) {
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

// Called from the SDK under its channel lock. Keep the owned copy bounded.
// Decode and serialize later, outside that lock and after input releases.
func (s *session) queueClipboard(data []byte) {
	s.queueRemote(0, data)
}

func (s *session) observeRemote(offer *remoteOffer) {
	s.clipOffer.Store(offer)
	// A later local copy must not revive a pre-offer command in the input FIFO.
	if s.currentOffer(offer) {
		s.publishFence.Add(1)
	}
}

func (s *session) currentOffer(offer *remoteOffer) bool {
	if s.clipSequence == nil {
		return offer == nil
	}
	return offer != nil && offer == s.clipOffer.Load() && offer.sequence != 0 && offer.sequence == s.clipSequence()
}

func (s *session) queueRemote(generation uint64, data []byte) {
	offer := s.clipOffer.Load()
	if !s.currentOffer(offer) || (offer != nil && generation != offer.generation) {
		return
	}
	if !s.textFromRemote || s.ctx.Err() != nil || len(data) > 4*maxClipboard+2 {
		return
	}
	b := clipMessage{append([]byte(nil), data...), offer}
	select {
	case s.clipInbox <- b:
		return
	default:
	}
	select {
	case prior := <-s.clipInbox:
		clear(prior.data)
	default:
	}
	select {
	case s.clipInbox <- b:
	default:
		clear(b.data)
	}
}
func (s *session) clearClipboardInbox() {
	for n := len(s.clipInbox); n > 0; n-- {
		select {
		case data := <-s.clipInbox:
			clear(data.data)
		default:
			return
		}
	}
}

// Pump only. Order a change of source before the receipt of a competing
// publication, even if the input batch ran before drainClipboard.
func (s *session) reportOffer(offer *remoteOffer) bool {
	if offer == nil || offer == s.clipReported {
		return true
	}
	if !s.emit("clipboardOffer", payload{"offer": offer.generation, "sequence": offer.sequence}) {
		return false
	}
	s.clipReported = offer
	return true
}

func (s *session) drainClipboard() {
	if len(s.out)+2 >= cap(s.out) {
		return
	}
	// Announce before the body even if both arrived in the same pump.
	// Only the newest deferred list can still produce a valid response.
	var msg clipMessage
	select {
	case msg = <-s.clipInbox:
		defer clear(msg.data)
	default:
	}
	// Sample after taking the message. A callback between these steps
	// can invalidate the old body but cannot make a new one look stale.
	offer := s.clipOffer.Load()
	if !s.reportOffer(offer) {
		return
	}
	if len(msg.data) != 0 && msg.offer == offer && s.currentOffer(msg.offer) {
		s.emitRemote(msg.data, msg.offer)
	}
}

func (s *session) remoteClipboard(data []byte) {
	s.emitRemote(data, nil)
}

func (s *session) emitRemote(data []byte, offer *remoteOffer) {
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
	// Source is tracked by the desktop clipboard sequence, never by content.
	p := payload{"text": text}
	if offer != nil {
		p["offer"], p["sequence"] = offer.generation, offer.sequence
	}
	s.emit("clipboard", p)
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
	if c.Type == "frameMode" {
		if d.pace.mode != "" && validMode(c.Text) {
			d.pace.mode, d.pace.reportedMode = c.Text, ""
			d.pace.adjust = time.Time{}
		}
		return true
	}
	if c.Type == "audioVolume" {
		if s.audio != nil && c.Volume >= 0 && c.Volume <= 100 {
			s.audio.volume = c.Volume
		}
		return true
	}
	if c.Type == "textPaste" || c.Type == "textPublish" {
		return s.startPaste(dev, c, time.Now())
	}
	if c.Type == "textPasteCommit" {
		return s.pollPaste(dev, time.Now(), c.ID)
	}
	if s.paste.id != 0 && c.cancelsTransfer(s.paste.publish) && !s.endPaste(dev, false) {
		return false
	}
	switch c.Type {
	case "textReset":
		device, ok := dev.(interface{ resetText() })
		if !ok {
			return false
		}
		device.resetText()
		s.clipReported = s.clipOffer.Load()
		s.clearClipboardInbox()
		return s.emit("textResetDone", payload{"id": c.ID})
	case "ack":
		if c.Seq != 0 && c.Seq == d.pending {
			d.pace.receipt(time.Now(), d.ahead != 0)
		}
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
			d.paused, d.enabled, d.pending, d.ahead = true, false, 0, 0
		}
		return true
	case "sharedBind", "textureBind", "sharedRefresh":
		// Reject replay before touching handles: a consumed numeric handle
		// can already refer to an unrelated object in the child table.
		if c.Type == "textureBind" {
			if !s.textureReady || c.ID <= s.lastTextureID {
				return false
			}
			s.lastTextureID = c.ID
		}
		if !s.release(dev) || d.epoch == ^uint32(0) {
			return false
		}
		d.refresh()
		if c.Type == "sharedRefresh" && d.shared != nil && d.shared.texture != nil {
			d.shared.closeTexture()
			d.shared.degraded = "transport"
			d.shared.seq = 0
		}
		if c.Type != "sharedRefresh" {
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
		d.paused = false
		return c.Type == "sharedRefresh" || s.emit("sharedBound", payload{"id": c.ID})
	case "refresh":
		if !s.release(dev) || d.epoch == ^uint32(0) {
			return false
		}
		d.closeShared()
		d.refresh()
		return true
	}
	if c.Type == "mouse" || c.Type == "key" || c.Type == "text" {
		d.pace.input(time.Now())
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
		buf := clipboardBytes(text)
		ok := dev.clipboard(buf)
		clear(buf)
		if !ok {
			s.report("RDP_CLIPBOARD_UNAVAILABLE")
			return true
		}
	case "resize":
		s.layout = c
	}
	return true
}

// Serialize the last pipe-reader wakeup with destruction of the SDK context.
func (s *session) setWake(wake func()) {
	s.wakeMu.Lock()
	s.wake = wake
	s.wakeMu.Unlock()
}
func (s *session) signalInput() {
	s.wakeMu.Lock()
	if s.wake != nil {
		s.wake()
	}
	s.wakeMu.Unlock()
}

type pointerMove struct{ x, y int }

// The pipe has one producer. A command boundary permanently seals the
// previous position, including when an ACK, key or release follows a move.
func (s *session) enqueueInput(c command) bool {
	// A commit received before Ready must not become valid while queued.
	if c.Type == "textPasteCommit" && (c.ID == 0 || s.pasteReady.Load() != c.ID) {
		return true
	}
	// A release already read from the pipe cancels a not-yet-executed
	// commit even when the pump has several batches still to consume.
	if c.Type == "textPaste" || c.Type == "textPublish" {
		c.fence = s.transferFence(c.Type == "textPublish").Load()
		if offer := s.clipOffer.Load(); c.Type == "textPublish" && offer != nil {
			c.staleCopy = s.currentOffer(offer)
		}
		c.queued = time.Now()
	}
	if c.cancelsPaste() {
		s.pasteFence.Add(1)
		if c.cancelsTransfer(true) {
			s.publishFence.Add(1)
		}
	}
	s.moveMu.Lock()
	if c.Type == "mouse" && c.Flags == 0x800 {
		if s.tail != nil {
			s.tail.x, s.tail.y = c.X, c.Y
			s.moveMu.Unlock()
			return true
		}
		c.move = &pointerMove{c.X, c.Y}
	}
	s.tail = c.move
	select {
	case s.in <- c:
		s.moveMu.Unlock()
		s.signalInput()
		return true
	default:
		// Apply pipe backpressure without holding the lock needed by drain.
		// The sole producer cannot pass this boundary while it waits.
		s.moveMu.Unlock()
		select {
		case s.in <- c:
			s.signalInput()
			return true
		case <-s.ctx.Done():
			return false
		}
	}
}

func (s *session) drain(dev input) bool {
	until := time.Now().Add(2 * time.Millisecond)
	for i := 0; i < 32; i++ {
		if i > 0 && i%4 == 0 && !time.Now().Before(until) {
			break
		}
		select {
		case c := <-s.in:
			if c.move != nil {
				s.moveMu.Lock()
				c.X, c.Y = c.move.x, c.move.y
				if s.tail == c.move {
					s.tail = nil
				}
				s.moveMu.Unlock()
			}
			if !s.apply(dev, c) {
				return false
			}
		default:
			goto layout
		}
	}
layout:
	if len(s.in) > 0 {
		s.signalInput()
	}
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
