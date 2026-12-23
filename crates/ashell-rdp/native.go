package main

/*
#cgo pkg-config: freerdp-client3 freerdp3 winpr3
#cgo windows LDFLAGS: -lwinmm -luser32
#include "bridge.h"
#include <winpr/path.h>
*/
import "C"

import (
	"os"
	"path/filepath"
	"runtime"
	"runtime/cgo"
	"strconv"
	"strings"
	"time"
	"unicode/utf16"
	"unsafe"
)

type device struct {
	p          *C.ash_session
	pumpBuffer []byte
	redraw     []C.ash_blit
}

func (d device) audioOutput(volume int) int {
	return int(C.ash_audio_update(d.p, C.int(volume)))
}

func flag(v bool) C.int {
	if v {
		return 1
	}
	return 0
}

func (d device) key(code int, extended, down bool) bool {
	return C.ash_key(d.p, C.int(code), flag(extended), flag(down)) != 0
}
func (d device) mouse(x, y, flags int) bool {
	return C.ash_mouse(d.p, C.int(x), C.int(y), C.int(flags)) != 0
}
func (d device) text(text string) int {
	units := utf16.Encode([]rune(text))
	defer clear(units)
	return int(C.ash_text(d.p, (*C.uint16_t)(unsafe.Pointer(unsafe.SliceData(units))), C.size_t(len(units))))
}
func (d device) clipboard(data []byte) bool {
	return C.ash_clipboard(d.p, (*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(data))), C.size_t(len(data))) != 0
}
func (d device) resetText() { C.ash_reset_text(d.p) }
func (d device) pasteBegin(data []byte, publish bool) bool {
	if publish {
		return C.ash_publish_begin(d.p, (*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(data))), C.size_t(len(data))) != 0
	}
	return C.ash_paste_begin(d.p, (*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(data))), C.size_t(len(data))) != 0
}
func (d device) pasteStatus(action int) int { return int(C.ash_paste_status(d.p, C.int(action))) }
func (d device) resize(w, h int) bool       { return C.ash_layout(d.p, C.int(w), C.int(h)) != 0 }

// The SDK pump owns this memory. Copy pixel bytes only for a new shape
// or epoch, before the next dispatch can replace the cache entry.
func (d device) cursor(previous uint64, full bool) (cursorState, payload) {
	p := C.ash_cursor_get(d.p)
	state := cursorState{revision: uint64(p.revision), positioned: p.positioned != 0,
		x: uint32(p.x), y: uint32(p.y)}
	if !full && previous == state.revision {
		return state, nil
	}
	if shape := p.shape; shape != nil {
		return state, payload{"kind": "rgba", "width": uint32(shape.width), "height": uint32(shape.height),
			"hotX": uint32(shape.hot_x), "hotY": uint32(shape.hot_y),
			"pixels": C.GoBytes(unsafe.Pointer(&shape.rgba[0]), C.int(shape.width*shape.height*4))}
	}
	if p.hidden != 0 {
		return state, payload{"kind": "hidden"}
	}
	return state, payload{"kind": "default"}
}

func (d device) configure(c *connect, disableAVC bool) bool {
	host, user, domain := C.CString(c.Host), C.CString(c.Username), C.CString(c.Domain)
	password, drive := C.CString(c.Password), C.CString(c.DrivePath)
	c.Password = ""
	defer C.ash_secret_free(password)
	defer C.free(unsafe.Pointer(host))
	defer C.free(unsafe.Pointer(user))
	defer C.free(unsafe.Pointer(domain))
	defer C.free(unsafe.Pointer(drive))
	if C.ash_configure(d.p, host, C.int(c.Port), user, domain, password,
		C.int(c.Width), C.int(c.Height), drive, flag(c.TextToRemote), flag(c.TextFromRemote),
		flag(c.FileVersion == 1 && c.FileClipboard && c.FileToRemote),
		flag(c.FileVersion == 1 && c.FileClipboard && c.FileFromRemote),
		flag(disableAVC)) == 0 {
		return false
	}
	return c.Mapping == nil || (c.Mapping.valid() && C.ash_map_configure(d.p, flag(c.Mapping.creates())) != 0)
}

// Only a numeric cgo.Handle is stored in the native context.
func callback(token C.uintptr_t) *session { return cgo.Handle(token).Value().(*session) }

//export goDriveEvent
func goDriveEvent(token C.uintptr_t, kind C.int, fields *C.uint8_t, length, total C.size_t) {
	if d := callback(token).drive; d != nil {
		d.event(int(kind), unsafe.Slice((*byte)(unsafe.Pointer(fields)), int(length)), uint64(total))
	}
}

//export goCancelled
func goCancelled(token C.uintptr_t) C.int {
	return flag(callback(token).ctx.Err() != nil)
}

//export goCertificate
func goCertificate(token C.uintptr_t, data *C.uint8_t, n C.size_t, host *C.char, port C.uint16_t, changed, mismatch, legacy C.int) C.int {
	return flag(callback(token).verify(C.GoBytes(unsafe.Pointer(data), C.int(n)), C.GoString(host), int(port), changed != 0, mismatch != 0, legacy != 0))
}

//export goDesktop
func goDesktop(token C.uintptr_t, width, height C.uint32_t, initial C.int) C.int {
	s := callback(token)
	if !s.screen.reset(int(width), int(height)) {
		return 0
	}
	if initial == 0 {
		return flag(s.emit("resize", payload{"width": int(width), "height": int(height)}))
	}
	return 1
}

//export goDirty
func goDirty(token C.uintptr_t, x, y, w, h, first C.int) {
	callback(token).screen.paint(int(x), int(y), int(w), int(h), first != 0)
}

//export goFileRevision
func goFileRevision(token C.uintptr_t, revision C.uint32_t) {
	// Can run on the channel thread under the SDK lock. Never call back
	// into the SDK or write to the pipe here.
	if f := callback(token).files; f != nil {
		f.live.Store(uint32(revision))
	}
}

//export goLocalCopy
func goLocalCopy(token C.uintptr_t) {
	callback(token).clearClipboardInbox()
}

//export goClipboardOffer
func goClipboardOffer(token C.uintptr_t, generation C.uint64_t, sequence C.uint32_t) {
	callback(token).observeRemote(&remoteOffer{uint64(generation), uint32(sequence)})
}

//export goClipboard
func goClipboard(token C.uintptr_t, generation C.uint64_t, data *C.uint8_t, n C.uint32_t) {
	callback(token).queueRemote(uint64(generation), unsafe.Slice((*byte)(unsafe.Pointer(data)), int(n)))
}

const reconnectWithoutAVC = "RDP_AVC_RECOVERY_FAILED"

// SynchronousDynamicChannels keeps DecodeResult and the SDK query on the
// same dispatch path. Always fence the old epoch first, including when the
// decoder already recovered during the failed poll.
func (d *device) recoverGraphics(s *session, phase C.uint32_t, now time.Time) bool {
	screen := &s.screen
	r := &screen.recovery
	if phase == C.ASH_GFX_NORMAL {
		return !r.active()
	}
	if phase != C.ASH_GFX_FAILED {
		return false
	}
	if !s.ensureRecovery(*d, now) {
		return false
	}
	if d.redraw == nil {
		d.redraw = make([]C.ash_blit, 4096)
	}
	n := int(C.ash_gfx_recover(d.p, C.int(screen.w), C.int(screen.h), &d.redraw[0], C.uint32_t(len(d.redraw))))
	if n == 0 {
		return true
	}
	if n < 0 || n > len(d.redraw) {
		return false
	}
	r.begin(screen.w, screen.h)
	for _, b := range d.redraw[:n] {
		r.cover(screen.w, screen.h, int(b.x), int(b.y), int(b.w), int(b.h))
	}
	// No dispatch, ACK, input or partial publication between redraw and
	// admission. Never accumulate rectangles from different SDK snapshots.
	now = time.Now()
	return screen.recoveryReady(now) && C.ash_gfx_resume(d.p) != 0 && screen.resumeRecovery(now)
}

func (d device) publish(s *session) bool {
	screen := &s.screen
	now := time.Now()
	if !screen.pace.due(now, screen) || s.busy.Load() || len(s.out)+2 >= cap(s.out) {
		return true
	}
	if len(s.in) > 0 && now.Sub(screen.pace.last) < 33*time.Millisecond {
		return true
	}
	var stride C.uint32_t
	pixel := C.ash_pixels(d.p, C.int(screen.w), C.int(screen.h), &stride)
	if pixel == nil {
		return false
	}
	// AsyncUpdate is disabled. The C buffer is valid up to the next protocol
	// dispatch only; capture copies every selected row before returning.
	src := unsafe.Slice((*byte)(unsafe.Pointer(pixel)), int(stride)*screen.h)
	before := screen.seq
	ok := s.publishPixels(src, int(stride))
	if ok && screen.seq != before {
		screen.pace.published(now)
	}
	return ok
}

func (d device) failure(s *session, fallback string) string {
	if s.ctx.Err() != nil {
		return ""
	}
	if s.failure != "" {
		return s.failure
	}
	switch C.ash_error(d.p) {
	case 1:
		return "RDP_AUTHENTICATION_FAILED"
	case 2:
		return "RDP_TLS_FAILED"
	case 3:
		return "RDP_CONNECTION_FAILED"
	case 4:
		return "RDP_CONFIGURATION_FAILED"
	case 5:
		return "RDP_NLA_REQUIRED"
	case 6:
		return "RDP_DESKTOP_FAILED"
	case 7:
		return "RDP_POST_CONNECT_FAILED"
	case 8:
		return "RDP_CERTIFICATE_INVALID"
	}
	return fallback
}

// The parent owns the private root. Never fall back to the process's
// default profile or temp directory if the root was omitted or replaced.
func privateProfile(root string) (home, config, licenses string, err error) {
	if !filepath.IsAbs(root) || filepath.Clean(root) != root || (runtime.GOOS == "windows" && strings.HasPrefix(root, `\`)) {
		return "", "", "", invalid
	}
	if st, e := os.Lstat(root); e != nil || !st.IsDir() || !ordinary(st) {
		return "", "", "", invalid
	}
	home, err = os.MkdirTemp(root, "ashell-freerdp-")
	if err != nil {
		return
	}
	defer func() {
		if err != nil {
			os.RemoveAll(home)
		}
	}()
	app := filepath.Join(home, "AppData")
	roaming, local := filepath.Join(app, "Roaming"), filepath.Join(app, "Local")
	config = filepath.Join(roaming, "FreeRDP")
	licenses = filepath.Join(config, "licenses")
	// SHGetKnownFolderPath requires these directories to exist on Windows.
	for _, dir := range []string{app, roaming, local, config, licenses} {
		if err = os.Mkdir(dir, 0700); err != nil {
			return
		}
		if st, e := os.Lstat(dir); e != nil || !st.IsDir() || !ordinary(st) {
			err = invalid
			return
		}
	}
	for k, v := range map[string]string{"USERPROFILE": home, "HOME": home, "APPDATA": roaming,
		"LOCALAPPDATA": local, "XDG_CONFIG_HOME": roaming, "XDG_CACHE_HOME": local} {
		if err = os.Setenv(k, v); err != nil {
			return
		}
	}
	return
}

func (d device) capabilities() capabilities {
	snapshot := C.ash_snapshot(d.p)
	state := func(n C.int) capability {
		switch n {
		case C.ASH_NEGOTIATING:
			return negotiating
		case C.ASH_ALLOWED:
			return allowed
		case C.ASH_DENIED:
			return denied
		default:
			return unknown
		}
	}
	return capabilities{state(snapshot.drive), state(snapshot.clip), state(snapshot.display)}
}

func runNative(s *session, c *connect) string {
	scratch, config, licenses, err := privateProfile(os.Getenv("ASHELL_RDP_SCRATCH"))
	if err != nil {
		return "RDP_CONFIGURATION_FAILED"
	}
	defer os.RemoveAll(scratch)
	h, conf, lic := C.CString(scratch), C.CString(config), C.CString(licenses)
	defer C.free(unsafe.Pointer(h))
	defer C.free(unsafe.Pointer(conf))
	defer C.free(unsafe.Pointer(lic))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	token := cgo.NewHandle(s)
	defer token.Delete()
	if runtime.GOOS == "windows" {
		// Check the Shell result too. A redirected profile could ignore
		// USERPROFILE and let WinPR derive paths from the logged-in user.
		roaming := C.GetKnownPath(C.KNOWN_PATH_XDG_CONFIG_HOME)
		if roaming == nil {
			return "RDP_CONFIGURATION_FAILED"
		}
		found := C.GoString(roaming)
		C.free(unsafe.Pointer(roaming))
		if !strings.EqualFold(filepath.Clean(found), filepath.Dir(config)) {
			return "RDP_CONFIGURATION_FAILED"
		}
	}
	dev := device{p: C.ash_new(C.uintptr_t(token), h, conf, lic)}
	if s.mapping != nil {
		dev.pumpBuffer = make([]byte, C.ASH_MAP_INPUT)
		defer clear(dev.pumpBuffer)
	}
	if dev.p == nil {
		return "RDP_LIBRARY_UNAVAILABLE"
	}
	defer C.ash_destroy(dev.p)
	defer s.screen.closeShared()
	disableAVC := os.Getenv("ASHELL_RDP_DISABLE_AVC") == "1"
	if !dev.configure(c, disableAVC) {
		return "RDP_CONFIGURATION_FAILED"
	}
	stamped := runtime.GOOS == "windows" && os.Getenv("ASHELL_RDP_CLIPBOARD_STAMP") == "1"
	if stamped && s.textFromRemote {
		s.clipSequence = func() uint32 { return uint32(C.ash_clip_sequence()) }
		C.ash_track_text(dev.p)
	}
	if runtime.GOOS == "windows" && os.Getenv("ASHELL_RDP_AUDIO") == "1" {
		raw, extended := os.LookupEnv("ASHELL_RDP_VOLUME")
		s.audio = &audioPlayback{volume: initialVolume(raw), legacy: !extended}
		C.ash_audio_enable(dev.p)
		C.ash_audio_update(dev.p, C.int(s.audio.volume))
	}
	if c.DrivePath != "" {
		limit, err := strconv.ParseUint(os.Getenv("ASHELL_RDP_DRIVE_FILE_BYTES"), 10, 32)
		if err != nil || limit > driveMax || limit == 0 {
			limit = driveMax
		}
		C.ash_drive_file_limit(dev.p, C.uint32_t(limit))
		s.drive = inheritedDrive(c.DrivePath)
		if s.drive != nil {
			defer s.drive.stop()
			if C.ash_drive_listen(dev.p) == 0 {
				s.drive.stop()
			}
		}
	}

	// FreeRDP may block in DNS/TLS/NLA or wait in a certificate callback. The
	// cancellation goroutine must exit before freeing the C context or handle.
	stop, done := make(chan struct{}), make(chan struct{})
	go func() {
		defer close(done)
		select {
		case <-s.ctx.Done():
			C.ash_abort(dev.p)
		case <-stop:
		}
	}()
	defer func() { close(stop); <-done }()
	if s.ctx.Err() != nil {
		return ""
	}
	if C.ash_connect(dev.p) == 0 {
		return dev.failure(s, "RDP_CONNECT_FAILED")
	}
	if s.screen.w == 0 {
		return "RDP_DESKTOP_FAILED"
	}
	cursor := cursorStream{enabled: os.Getenv("ASHELL_RDP_CURSOR") == "1"}
	ready := cursor.ready(&s.screen)
	if mode := os.Getenv("ASHELL_RDP_FRAME_MODE"); validMode(mode) {
		ready["framePacingV1"] = "ashell-frame-pacing-v1"
		s.screen.pace.mode = mode
		if runtime.GOOS == "windows" && runtime.GOARCH == "amd64" && sharedSupported {
			ready["textureV1"] = "ashell-dx-shared-v1"
		}
	}
	if s.audio != nil {
		ready["audioPlaybackV1"] = "ashell-rdpsnd-waveout-v1"
		ready["audioInitV1"] = "ashell-rdpsnd-init-v1"
	}
	if s.textToRemote || s.textFromRemote {
		ready["textPasteV1"] = "ashell-cliprdr-paste-v1"
		if stamped {
			ready["textClipboardSyncV1"] = "ashell-cliprdr-sync-v1-stamped"
		}
	}
	s.setWake(func() { C.ash_wake(dev.p) })
	defer s.setWake(nil)
	if os.Getenv("ASHELL_RDP_PIPELINE") == "1" && (sharedSupported || s.channel != nil) {
		s.screen.pipeline = true
		s.screen.queueMetrics = os.Getenv("ASHELL_RDP_QUEUE_METRICS") == "1"
		ready["sharedPipeline"] = 1
	}
	if s.mapping != nil {
		ready["directoryMapping"] = s.mapping.grant
		s.mapping.enabled.Store(true)
		defer s.mapping.stop(dev)
	}
	if s.files != nil {
		s.files.ready(ready)
		defer s.files.stop(dev)
	}
	if s.drive != nil && !s.drive.stopped {
		ready["driveClose"] = 1
	}
	if !s.emit("ready", ready) {
		return "RDP_OUTPUT_FAILED"
	}
	defer s.release(dev)
	var nextWarning time.Time
	var previous capabilities
	for s.ctx.Err() == nil {
		// Publish only from the pump, never from a channel callback. The first
		// complete snapshot precedes the first frame even if no channel joined.
		if current := dev.capabilities(); current != previous {
			if !s.emit("capabilities", current.payload()) {
				return "RDP_OUTPUT_FAILED"
			}
			previous = current
		}
		// Sample damage even in NORMAL, before old ACKs or capture. No
		// synchronous graphics dispatch until the next ash_poll.
		stats := C.ash_gfx_checkpoint(dev.p)
		if !dev.recoverGraphics(s, stats.recovery, time.Now()) {
			return reconnectWithoutAVC
		}
		recovering := s.screen.recovery.active()
		if !s.drain(dev) || !s.pollPaste(dev, time.Now(), 0) {
			return "RDP_INPUT_FAILED"
		}
		if s.audio != nil {
			s.publishAudio(dev)
		}
		s.drainClipboard()
		// The optional cursor only uses an empty FIFO. Sample it before a
		// continuous stream of shared descriptors can monopolize that slot.
		earlyCursor := s.screen.pipeline && s.screen.shared != nil
		if !recovering && earlyCursor {
			cursor.publish(s, dev, time.Now())
		}
		if stats.recovery != C.ASH_GFX_NORMAL {
			stats = C.ash_graphics_snapshot(dev.p)
			if recovering {
				stats.codec, stats.decoder = 0, 0
			}
		}
		g := graphics{caps: uint32(stats.caps), measured: stats.measured != 0, rtt: uint32(stats.rtt),
			bandwidth: uint32(stats.bandwidth), pictures: uint32(stats.pictures)}
		if stats.codec == 420 {
			g.codec = "avc420"
		} else if stats.codec == 444 {
			g.codec = "avc444"
		} else if stats.caps == 0 && s.screen.valid {
			g.codec, g.decoder = "gdi", "software"
		}
		if stats.decoder == 2 {
			g.decoder = "hardware"
			g.adapter, g.subresource = uint64(stats.adapter), uint32(stats.subresource)
		} else if stats.decoder == 1 {
			g.decoder = "software"
		}
		switch {
		case disableAVC || stats.failed != 0 || (stats.decoder == 1 && stats.probe&4 != 0):
			g.reason = "device"
		case stats.probe&1 == 0:
			g.reason = "sdk"
		case stats.caps == 0 && s.screen.valid:
			g.reason = "server"
		}
		if m := s.screen.shared; m != nil {
			g.texture = m.texture != nil && m.uploaded
			if m.degraded != "" {
				g.reason = m.degraded
			}
		}
		s.screen.pace.current = g
		if (!recovering && !dev.publish(s)) || !s.frameState(time.Now()) {
			return "RDP_FRAME_FAILED"
		}
		if !recovering && !earlyCursor {
			cursor.publish(s, dev, time.Now())
		}
		if len(s.in) > 0 && !s.drain(dev) {
			return "RDP_INPUT_FAILED"
		}
		if s.files != nil && s.ctx.Err() == nil {
			s.files.pump(dev, time.Now())
		}
		if s.mapping != nil && s.ctx.Err() == nil {
			s.mapping.pump(dev, time.Now())
		}
		if c.DrivePath != "" && C.ash_drive_warning(dev.p) != 0 && !time.Now().Before(nextWarning) {
			s.warnLimit()
			nextWarning = time.Now().Add(time.Second)
		}
		C.ash_drive_mode(dev.p, C.uint32_t(s.driveMode.Load()))
		epoch := s.screen.epoch
		poll := C.ash_poll(dev.p, C.uint32_t(s.screen.pace.wait(time.Now(), &s.screen)))
		if poll <= 0 && s.ctx.Err() == nil && C.ash_graphics_snapshot(dev.p).recovery != C.ASH_GFX_NORMAL {
			return reconnectWithoutAVC
		}
		switch poll {
		case -1:
			return dev.failure(s, "RDP_TRANSPORT_FAILED")
		case 0:
			return dev.failure(s, "")
		}
		if s.screen.epoch != epoch && !s.release(dev) {
			return "RDP_INPUT_FAILED"
		}
	}
	return ""
}

func main() {
	if len(os.Args) != 1 {
		os.Exit(2)
	}
	// Never let library diagnostics or user-selected appenders enter the IPC.
	os.Setenv("WLOG_LEVEL", "OFF")
	os.Exit(serve(os.Stdin, os.Stdout, runNative))
}
