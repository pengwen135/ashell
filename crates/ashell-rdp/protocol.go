package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"net"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"
)

const (
	jsonKind     = 1
	frameKind    = 2
	maxJSON      = 1 << 20
	maxClipboard = 128 << 10
	maxPixels    = 16 << 20
)

var invalid = errors.New("invalid IPC message")
var legacyFileClipboard = errors.New("missing file clipboard negotiation")

type connect struct {
	Host, Username, Domain, Password, DrivePath string
	Port, Width, Height                         int
	TextClipboard, FileClipboard                bool
	TextToRemote, TextFromRemote                bool
	FileVersion                                 uint32
	FileToRemote, FileFromRemote                bool
	Mapping                                     *mappingGrant
}
type command struct {
	fence                                uint64
	queued                               time.Time
	staleCopy                            bool         // internal only, source had changed before enqueue
	move                                 *pointerMove // internal queue cell, never read from the wire
	ID, Handle                           uint64
	Resource, Fence, Luid                uint64
	Generation                           uint32
	Format                               string
	Epoch, Slot                          uint32
	Type                                 string
	Accept, Remember, Down, Extended     bool
	ScanCode, X, Y, Flags, Width, Height int
	Seq                                  uint32
	Volume                               int
	Text                                 string
	File                                 *fileCommand
	Mapping                              *mappingResult
}

func dimensions(w, h int) bool {
	return w >= 200 && h >= 200 && w <= 8192 && h <= 8192 && w*h <= maxPixels
}

func packet(r io.Reader) ([]byte, error) {
	var header [5]byte
	if _, err := io.ReadFull(r, header[:]); err != nil {
		return nil, err
	}
	n := binary.LittleEndian.Uint32(header[:4])
	if n < 3 || n > maxJSON+1 || header[4] != jsonKind {
		return nil, invalid
	}
	buf := make([]byte, n-1)
	if _, err := io.ReadFull(r, buf); err != nil {
		return nil, invalid
	}
	if !utf8.Valid(buf) {
		return nil, invalid
	}
	return buf, nil
}
func writePacket(w io.Writer, kind byte, b []byte) error {
	var header [5]byte
	binary.LittleEndian.PutUint32(header[:4], uint32(1+len(b)))
	header[4] = kind
	for _, part := range [][]byte{header[:], b} {
		if n, err := w.Write(part); err != nil {
			return err
		} else if n != len(part) {
			return io.ErrShortWrite
		}
	}
	return nil
}

// Exact names and types only. A duplicate key must not override a previous grant.
func fields(data []byte, required map[string]any, optional map[string]any) error {
	d := json.NewDecoder(bytes.NewReader(data))
	if t, e := d.Token(); e != nil || t != json.Delim('{') {
		return invalid
	}
	for d.More() {
		key, e := d.Token()
		name, ok := key.(string)
		if e != nil || !ok {
			return invalid
		}
		dest, ok := required[name]
		if !ok {
			dest, ok = optional[name]
			delete(optional, name)
		}
		if !ok {
			return invalid
		}
		delete(required, name)
		var raw json.RawMessage
		if d.Decode(&raw) != nil || bytes.Equal(raw, []byte("null")) || json.Unmarshal(raw, dest) != nil {
			return invalid
		}
		if v, ok := dest.(*string); ok && strings.IndexByte(*v, 0) >= 0 {
			return invalid
		}
	}
	if t, err := d.Token(); err != nil || t != json.Delim('}') || len(required) != 0 {
		return invalid
	}
	if _, err := d.Token(); err != io.EOF {
		return invalid
	}
	return nil
}
func envelope(data []byte) (string, json.RawMessage, error) {
	var typ string
	var payload json.RawMessage
	err := fields(data, map[string]any{"type": &typ, "payload": &payload}, nil)
	return typ, payload, err
}
func parseConnect(data []byte) (connect, error) {
	typ, p, err := envelope(data)
	var c connect
	if err != nil || typ != "connect" {
		return c, invalid
	}
	defer clear(p)
	optional := map[string]any{"drivePath": &c.DrivePath, "textToRemote": &c.TextToRemote, "textFromRemote": &c.TextFromRemote}
	optional["fileClipboardVersion"] = &c.FileVersion
	optional["fileClipboardToRemote"] = &c.FileToRemote
	optional["fileClipboardFromRemote"] = &c.FileFromRemote
	var mapping json.RawMessage
	optional["directoryMapping"] = &mapping
	err = fields(p, map[string]any{
		"host": &c.Host, "port": &c.Port, "username": &c.Username, "domain": &c.Domain, "password": &c.Password,
		"width": &c.Width, "height": &c.Height, "textClipboard": &c.TextClipboard, "fileClipboard": &c.FileClipboard,
	}, optional)
	if mapping != nil {
		defer clear(mapping)
		grant := new(mappingGrant)
		extras := map[string]any{"writeScope": &grant.WriteScope}
		if fields(mapping, map[string]any{"version": &grant.Version, "epoch": &grant.Epoch,
			"mode": &grant.Mode, "remoteName": &grant.RemoteName}, extras) != nil || !grant.valid() || (len(extras) == 0) != grant.creates() {
			return connect{}, invalid
		}
		c.Mapping = grant
	}
	_, noTo := optional["textToRemote"]
	_, noVersion := optional["fileClipboardVersion"]
	_, noFileTo := optional["fileClipboardToRemote"]
	_, noFileFrom := optional["fileClipboardFromRemote"]
	if !noVersion || !noFileTo || !noFileFrom {
		if noVersion || noFileTo || noFileFrom || c.FileVersion != 1 ||
			!c.FileClipboard || !(c.FileToRemote || c.FileFromRemote) {
			return connect{}, invalid
		}
	}
	_, noFrom := optional["textFromRemote"]
	if noTo && noFrom {
		// A legacy parent grants both directions with the aggregate switch.
		c.TextToRemote, c.TextFromRemote = c.TextClipboard, c.TextClipboard
	} else if noTo || noFrom || (c.TextToRemote || c.TextFromRemote) != c.TextClipboard {
		return connect{}, invalid
	}
	if err != nil || !dimensions(c.Width, c.Height) || c.Port < 1 || c.Port > 65535 || len(c.Host) == 0 || len(c.Host) > 253 ||
		strings.ContainsAny(c.Host, "/\\@[]?#") || strings.IndexFunc(c.Host, func(r rune) bool { return unicode.IsControl(r) || unicode.IsSpace(r) }) >= 0 ||
		(strings.Contains(c.Host, ":") && net.ParseIP(c.Host) == nil) ||
		strings.TrimSpace(c.Username) == "" || len(c.Username) > 512 || len(c.Domain) > 255 || len(c.Password) == 0 || len(c.Password) > 4096 ||
		strings.IndexFunc(c.Username+c.Domain, unicode.IsControl) >= 0 || strings.ContainsAny(c.Domain, "@\\/") ||
		len(c.DrivePath) > 32768 || strings.IndexByte(c.DrivePath, 0) >= 0 {
		return connect{}, invalid
	}
	if domain, user, ok := strings.Cut(c.Username, "\\"); ok {
		if domain == "" || user == "" || strings.Contains(user, "\\") || (c.Domain != "" && !strings.EqualFold(c.Domain, domain)) {
			return connect{}, invalid
		}
		c.Domain, c.Username = domain, user
	}
	if strings.Contains(c.Username, "@") && c.Domain != "" {
		return connect{}, invalid
	}
	if c.FileClipboard && noVersion {
		return connect{}, legacyFileClipboard
	}
	return c, nil
}
func parseCommand(data []byte) (command, error) {
	typ, p, e := envelope(data)
	c := command{Type: typ}
	if e != nil {
		return c, invalid
	}
	var keys map[string]any
	switch typ {
	case "directoryMappingResult", "directoryMappingRevoke":
		defer clear(p)
		c.Mapping, e = parseMappingResult(typ, p)
		return c, e
	case "certificateDecision":
		keys = map[string]any{"accept": &c.Accept, "remember": &c.Remember}
	case "sharedBind", "textureBind":
		keys = map[string]any{"id": &c.ID, "width": &c.Width, "height": &c.Height, "epoch": &c.Epoch}
		if typ == "textureBind" {
			keys["resource"], keys["fence"], keys["luid"], keys["generation"], keys["format"] = &c.Resource, &c.Fence, &c.Luid, &c.Generation, &c.Format
		}
		if !unixFrames {
			keys["handle"] = &c.Handle
		}
	case "sharedRefresh":
		keys = map[string]any{"id": &c.ID, "epoch": &c.Epoch}
	case "sharedStop":
		keys = map[string]any{"id": &c.ID}
	case "sharedRelease":
		keys = map[string]any{"id": &c.ID, "slot": &c.Slot, "epoch": &c.Epoch, "seq": &c.Seq}
	case "disconnect", "refresh", "releaseAll", "driveStop", "driveLimit", "driveResume":
	case "ack":
		keys = map[string]any{"seq": &c.Seq}
	case "resize":
		keys = map[string]any{"width": &c.Width, "height": &c.Height}
	case "mouse":
		keys = map[string]any{"x": &c.X, "y": &c.Y, "flags": &c.Flags}
	case "key":
		keys = map[string]any{"scanCode": &c.ScanCode, "extended": &c.Extended, "down": &c.Down}
	case "textPaste", "textPublish":
		keys = map[string]any{"id": &c.ID, "text": &c.Text}
	case "frameMode":
		keys = map[string]any{"mode": &c.Text}
	case "audioVolume":
		keys = map[string]any{"volume": &c.Volume}
	case "textPasteCommit", "textReset":
		keys = map[string]any{"id": &c.ID}
	case "text", "clipboard":
		keys = map[string]any{"text": &c.Text}
	default:
		defer clear(p)
		c.File, e = parseFileCommand(typ, p)
		return c, e
	}
	if fields(p, keys, nil) != nil {
		return c, invalid
	}
	switch typ {
	case "frameMode":
		if !validMode(c.Text) {
			return c, invalid
		}
	case "audioVolume":
		if c.Volume < 0 || c.Volume > 100 {
			return c, invalid
		}
	case "sharedBind", "textureBind":
		if typ == "textureBind" && (!sharedSupported || c.Generation != c.Epoch || c.Format != "rgba8" || c.Luid == 0 ||
			c.Resource == 0 || c.Resource > 0xffffffff || c.Resource&3 != 0 || c.Fence == 0 || c.Fence > 0xffffffff || c.Fence&3 != 0 ||
			c.Handle == c.Resource || c.Handle == c.Fence || c.Resource == c.Fence) {
			return command{}, invalid
		}
		if c.ID == 0 || c.Epoch == 0 || !dimensions(c.Width, c.Height) ||
			(!unixFrames && (!sharedSupported || c.Handle == 0 || c.Handle > 0xffffffff || c.Handle&3 != 0)) {
			return command{}, invalid
		}
	case "sharedRefresh", "sharedStop":
		if (!sharedSupported && !unixFrames) || c.ID == 0 || (typ == "sharedRefresh" && c.Epoch == 0) {
			return command{}, invalid
		}
	case "sharedRelease":
		if (!sharedSupported && !unixFrames) || c.ID == 0 || c.Epoch == 0 || c.Seq == 0 || c.Slot != 0 {
			return command{}, invalid
		}
	case "key":
		if c.ScanCode < 1 || c.ScanCode > 255 {
			return c, invalid
		}
	case "ack":
		if c.Seq == 0 {
			return c, invalid
		}
	case "resize":
		if !dimensions(c.Width, c.Height) {
			return c, invalid
		}
	case "mouse":
		if c.X < 0 || c.Y < 0 || c.X >= 8192 || c.Y >= 8192 || !validPointer(c.Flags) {
			return c, invalid
		}
	case "text":
		if len(c.Text) > 4096 {
			return c, invalid
		}
	case "textReset":
		if c.ID == 0 {
			return c, invalid
		}
	case "textPaste", "textPublish", "textPasteCommit":
		if c.ID == 0 || c.ID > 0xffffffff || (typ != "textPasteCommit" && (len(c.Text) == 0 || len(c.Text) > maxClipboard)) {
			return c, invalid
		}
	case "clipboard":
		if len(c.Text) > maxClipboard {
			return c, invalid
		}
	}
	return c, nil
}
func validPointer(f int) bool {
	switch f {
	case 0x800, 0x1000, 0x2000, 0x4000, 0x9000, 0xa000, 0xc000:
		return true
	}
	return (f&^0x1ff == 0x200 || f&^0x1ff == 0x400) && f&0x1ff != 0
}
