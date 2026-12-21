package main

import (
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"strings"
	"unicode"
	"unicode/utf16"
	"unicode/utf8"
)

const (
	fileCount      = 64
	fileSize       = 256 << 20
	fileTotal      = 1 << 30
	fileChunk      = 64 << 10
	descriptorSize = 592
	toRemote       = "toRemote"
	fromRemote     = "fromRemote"
)

type clipItem struct {
	Name string `json:"name"`
	Size uint64 `json:"size"`
}

func safeClipName(name string) bool {
	if name == "" || len(name) > 200 || !utf8.ValidString(name) || strings.TrimSpace(name) != name ||
		strings.HasSuffix(name, ".") || strings.ContainsAny(name, "<>:\"/\\|?*\ufffd") ||
		strings.IndexFunc(name, func(r rune) bool {
			return unicode.IsControl(r) || unicode.Is(unicode.Cf, r) || unicode.Is(unicode.Zl, r) || unicode.Is(unicode.Zp, r)
		}) >= 0 {
		return false
	}
	stem, _, _ := strings.Cut(name, ".")
	if lower := strings.ToLower(name); strings.HasSuffix(lower, ".lnk") || strings.HasSuffix(lower, ".url") || strings.HasSuffix(lower, ".webloc") {
		return false
	}
	stem = strings.ToUpper(strings.TrimSpace(stem))
	switch stem {
	case "CON", "NUL", "PRN", "AUX", "CLOCK$", "CONIN$", "CONOUT$":
		return false
	}
	if strings.HasPrefix(stem, "COM") || strings.HasPrefix(stem, "LPT") {
		suffix := stem[3:]
		if utf8.RuneCountInString(suffix) == 1 && strings.Contains("0123456789¹²³", suffix) {
			return false
		}
	}
	return true
}

func validItems(items []clipItem) bool {
	if len(items) == 0 || len(items) > fileCount {
		return false
	}
	var total uint64
	for i, item := range items {
		if !safeClipName(item.Name) || item.Size > fileSize {
			return false
		}
		total += item.Size
		if total > fileTotal {
			return false
		}
		for _, earlier := range items[:i] {
			if strings.EqualFold(item.Name, earlier.Name) {
				return false
			}
		}
	}
	return true
}

// FILEDESCRIPTORW has fixed offsets on the wire, irrespective of host ABI.
func encodeDescriptors(items []clipItem) []byte {
	if !validItems(items) {
		return nil
	}
	b := make([]byte, 4+len(items)*descriptorSize)
	le := binary.LittleEndian
	le.PutUint32(b, uint32(len(items)))
	for i, item := range items {
		d := b[4+i*descriptorSize:]
		le.PutUint32(d, 0x44) // FD_ATTRIBUTES | FD_FILESIZE
		le.PutUint32(d[36:], 0x80)
		le.PutUint32(d[68:], uint32(item.Size))
		for j, u := range utf16.Encode([]rune(item.Name)) {
			le.PutUint16(d[72+j*2:], u)
		}
	}
	return b
}

func decodeDescriptors(b []byte) []clipItem {
	le := binary.LittleEndian
	if len(b) < 4 {
		return nil
	}
	n := le.Uint32(b)
	if n == 0 || n > fileCount || len(b) != 4+int(n)*descriptorSize {
		return nil
	}
	items := make([]clipItem, n)
	for i := range items {
		d := b[4+i*descriptorSize : 4+(i+1)*descriptorSize]
		flags, attr := le.Uint32(d), le.Uint32(d[36:])
		// Allow time metadata, progress UI, Unicode, and ordinary file attributes only.
		if flags&0x44 != 0x44 || flags&^uint32(0x8000407c) != 0 ||
			attr == 0 || attr&^uint32(0xa1) != 0 || le.Uint32(d[64:]) != 0 {
			return nil
		}
		var units [260]uint16
		end := -1
		for j := range units {
			u := le.Uint16(d[72+2*j:])
			if u == 0 && end < 0 {
				end = j
			}
			if u != 0 && end >= 0 {
				return nil
			}
			units[j] = u
		}
		if end <= 0 {
			return nil
		}
		// Invalid surrogate sequences decode to U+FFFD, forbidden in safeClipName.
		items[i] = clipItem{string(utf16.Decode(units[:end])), uint64(le.Uint32(d[68:]))}
	}
	if !validItems(items) {
		return nil
	}
	return items
}

type fileCommand struct {
	kind, id, direction                             string
	epoch, revision, request, index, offset, length uint32
	items                                           []clipItem
	data                                            []byte
}

func parseFileCommand(kind string, p []byte) (*fileCommand, error) {
	if len(p) > 96<<10 {
		return nil, invalid
	}
	f := &fileCommand{kind: kind}
	keys := map[string]any{"epoch": &f.epoch}
	var encoded string
	var raw json.RawMessage
	if kind != "fileClipboardReset" {
		keys["offerId"] = &f.id
	}
	switch kind {
	case "fileClipboardReset", "fileClipboardCancel":
	case "fileClipboardPrepare", "fileClipboardCommit":
		keys["direction"] = &f.direction
		keys["revision"] = &f.revision
	case "fileClipboardRead", "fileClipboardData":
		keys["requestId"] = &f.request
		keys["index"] = &f.index
		keys["offset"] = &f.offset
		keys["length"] = &f.length
		if kind == "fileClipboardData" {
			keys["data"] = &encoded
		}
	default:
		return nil, invalid
	}
	var optional map[string]any
	if kind == "fileClipboardPrepare" {
		optional = map[string]any{"items": &raw}
	}
	if fields(p, keys, optional) != nil || f.epoch == 0 {
		return nil, invalid
	}
	if kind == "fileClipboardReset" {
		return f, nil
	}
	if len(f.id) != 32 || strings.Trim(f.id, "0123456789abcdef") != "" {
		return nil, invalid
	}
	switch kind {
	case "fileClipboardPrepare", "fileClipboardCommit":
		if f.revision == 0 || (f.direction != toRemote && f.direction != fromRemote) {
			return nil, invalid
		}
		if kind == "fileClipboardPrepare" && f.direction == toRemote {
			var list []json.RawMessage
			if json.Unmarshal(raw, &list) != nil || len(list) == 0 || len(list) > fileCount {
				return nil, invalid
			}
			for _, item := range list {
				var v clipItem
				if fields(item, map[string]any{"name": &v.Name, "size": &v.Size}, nil) != nil {
					return nil, invalid
				}
				f.items = append(f.items, v)
			}
			if !validItems(f.items) {
				return nil, invalid
			}
		} else if raw != nil {
			return nil, invalid
		}
	case "fileClipboardRead", "fileClipboardData":
		if f.request == 0 || f.index >= fileCount || f.length > fileChunk || f.offset > fileSize-f.length {
			return nil, invalid
		}
		if kind == "fileClipboardData" {
			b, e := base64.StdEncoding.Strict().DecodeString(encoded)
			if e != nil || len(b) != int(f.length) || len(encoded) != base64.StdEncoding.EncodedLen(len(b)) || f.length == 0 {
				return nil, invalid
			}
			f.data = b
		}
	}
	return f, nil
}
