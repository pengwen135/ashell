package main

import (
	"encoding/binary"
	"slices"
	"strings"
	"time"
	"unicode/utf16"
)

// MS-RDPEFS request bodies start after the SDK-owned 24-byte header.
const (
	mapCreate           = 0
	mapClose            = 2
	mapRead             = 3
	mapWrite            = 4
	mapSet              = 6
	ntCollision  uint32 = 0xc0000035
	mapQuery            = 5
	mapVolume           = 10
	mapDirectory        = 12

	ntDenied  uint32 = 0xc0000022
	ntMissing uint32 = 0xc0000034
	ntHandle  uint32 = 0xc0000008
	ntFail    uint32 = 0xc0000001
	ntLimit   uint32 = 0xc000009a
	ntEnd     uint32 = 0x80000006
)

type mappingIRP struct {
	serial, file, major, minor uint32
	body                       []byte
	until                      time.Time
}
type mappingHandle struct {
	path                          []string
	meta                          mappingMeta
	readable                      bool
	pattern                       string
	writer, hasExpected           bool
	expected, written, allocation uint64
}
type mappingTask struct {
	serial, handle, major, class uint32
	op, kind, pattern            string
	opened                       mappingHandle
	length                       uint32
	until                        time.Time
}

func mappingUTF16(b []byte) (string, bool) {
	if len(b)%2 != 0 || len(b) > 4098 {
		return "", false
	}
	units := make([]uint16, len(b)/2)
	for i := range units {
		units[i] = binary.LittleEndian.Uint16(b[2*i:])
	}
	if len(units) > 0 && units[len(units)-1] == 0 {
		units = units[:len(units)-1]
	}
	text := string(utf16.Decode(units))
	// No embedded terminators, malformed surrogate pairs or lossy conversions.
	return text, len(units) <= 2048 && !strings.ContainsAny(text, "\x00\ufffd/")
}

// A single leading backslash is the virtual drive root. Do not clean,
// case-fold, unescape, or resolve any input using the Helper's filesystem.
func mappingPath(text string) ([]string, bool) {
	text = strings.TrimPrefix(text, "\\")
	if text == "" {
		return []string{}, true
	}
	parts := strings.Split(text, "\\")
	if len(parts) > 32 || len(text) > 4096 {
		return nil, false
	}
	for _, part := range parts {
		if !mappingName(part) {
			return nil, false
		}
	}
	return parts, true
}

func mappingPattern(text string, parent []string) (string, bool) {
	if strings.HasPrefix(text, "\\\\") {
		return "", false
	}
	if i := strings.LastIndexByte(text, '\\'); i >= 0 {
		dir, ok := mappingPath(text[:i])
		if !ok || !slices.Equal(dir, parent) {
			return "", false
		}
		text = text[i+1:]
	}
	if text == "*" || text == "*.*" {
		return "*", true
	}
	return text, mappingName(text)
}

func (m *directoryMapping) translate(q mappingIRP) (*mappingTask, payload, uint32) {
	if q.serial == 0 || q.serial > mappingMaxRequests {
		return nil, nil, ntDenied
	}
	if m.grant.creates() {
		if h := m.handles[q.file]; h.writer {
			return m.writerIRP(q, h)
		}
		if q.major == mapCreate && len(q.body) >= 32 && binary.LittleEndian.Uint32(q.body[20:]) == 2 {
			return m.createIRP(q)
		}
	}
	b := q.body
	// Like FreeRDP's drive_process_irp_directory_control, decline a change
	// subscription without reporting a permission failure or opening a watcher.
	if q.major == mapDirectory && q.minor == 2 && len(b) == 32 {
		if h, ok := m.handles[q.file]; ok && h.readable && h.meta.directory {
			return nil, nil, 0xc00000bb // STATUS_NOT_SUPPORTED
		}
	}
	if len(b) < 32 || len(b) > 4130 ||
		(q.major == mapDirectory && q.minor != 1) || (q.major != mapDirectory && q.minor != 0) {
		return nil, nil, ntDenied
	}
	le := binary.LittleEndian
	t := &mappingTask{serial: q.serial, handle: q.file, major: q.major, until: q.until}
	p := payload{"epoch": m.grant.Epoch, "requestId": q.serial}
	h, exists := m.handles[q.file]
	if q.major != mapCreate && !exists {
		return nil, nil, ntHandle
	}
	switch q.major {
	case mapCreate:
		access, options := le.Uint32(b), le.Uint32(b[24:])
		// GENERIC_READ, SYNCHRONIZE, READ_CONTROL, read attributes/EA,
		// traverse and read/list only. FILE_OPEN alone never creates a file.
		// Directory backup intent is only a hint here. Rust receives the
		// same pinned directory request, never native options or privileges.
		if options&1 != 0 {
			options &^= 0x4000
		}
		allocation := le.Uint64(b[4:])
		if q.file != 0 || access&^uint32(0x801200a9) != 0 ||
			(allocation != 0 && allocation != ^uint64(0)) || le.Uint32(b[12:])&^uint32(0xb7) != 0 ||
			le.Uint32(b[16:])&^uint32(7) != 0 || le.Uint32(b[20:]) != 1 ||
			options&^uint32(0x87d) != 0 || options&0x41 == 0x41 || options&0x30 == 0x30 ||
			le.Uint32(b[28:]) != uint32(len(b)-32) {
			return nil, nil, ntDenied
		}
		if len(m.handles) >= mappingMaxHandles {
			return nil, nil, ntLimit
		}
		text, ok := mappingUTF16(b[32:])
		if !ok {
			return nil, nil, ntDenied
		}
		// Permit one directory terminator without folding UNC or empty components.
		if options&1 != 0 && len(text) > 1 && !strings.HasPrefix(text, "\\\\") {
			text = strings.TrimSuffix(text, "\\")
		}
		parts, ok := mappingPath(text)
		if !ok {
			return nil, nil, ntDenied
		}
		t.kind = "any"
		if options&1 != 0 || len(parts) == 0 {
			t.kind = "directory"
		}
		if options&0x40 != 0 {
			if len(parts) == 0 {
				return nil, nil, ntDenied
			}
			t.kind = "file"
		}
		// The serial is monotonic for this device. FileIds are never recycled.
		t.handle = 0x40000000 + q.serial
		t.opened = mappingHandle{path: parts, readable: access&0x80000001 != 0}
		t.op = "open"
		p["components"], p["kind"], p["readable"] = parts, t.kind, t.opened.readable
	case mapRead:
		if len(b) != 32 || !h.readable || h.meta.directory {
			return nil, nil, ntDenied
		}
		n, off := le.Uint32(b), le.Uint64(b[4:])
		if n == 0 || off > h.meta.size {
			return nil, nil, ntDenied
		}
		t.op = "read"
		t.length = uint32(min(uint64(n), h.meta.size-off))
		if t.length > mappingMaxRead {
			return nil, nil, ntDenied
		}
		if uint64(t.length) > mappingMaxBytes-m.bytes {
			return nil, nil, ntLimit
		}
		p["offset"], p["length"] = off, t.length
	case mapQuery, mapVolume:
		if len(b) != 32 || le.Uint32(b[4:]) != 0 {
			return nil, nil, ntDenied
		}
		t.class = le.Uint32(b)
		if q.major == mapQuery && !slices.Contains([]uint32{4, 5, 35}, t.class) ||
			q.major == mapVolume && !slices.Contains([]uint32{1, 3, 4, 5, 7}, t.class) {
			return nil, nil, ntDenied
		}
		// Revalidate even the handle used to query synthetic volume metadata.
		t.op = "stat"
	case mapDirectory:
		if !h.readable || !h.meta.directory || b[4] > 1 || le.Uint32(b[5:]) != uint32(len(b)-32) {
			return nil, nil, ntDenied
		}
		t.class = le.Uint32(b)
		if !slices.Contains([]uint32{1, 2, 3, 12}, t.class) {
			return nil, nil, ntDenied
		}
		if m.entries >= mappingMaxEntries {
			return nil, nil, ntLimit
		}
		if b[4] == 1 {
			text, ok := mappingUTF16(b[32:])
			if !ok {
				return nil, nil, ntDenied
			}
			t.pattern, ok = mappingPattern(text, h.path)
			if !ok {
				return nil, nil, ntDenied
			}
		} else {
			if len(b) != 32 || h.pattern == "" {
				return nil, nil, ntDenied
			}
			t.pattern = h.pattern
		}
		t.op = "list"
		p["restart"], p["pattern"] = b[4] == 1, t.pattern
	case mapClose:
		if len(b) != 32 {
			return nil, nil, ntDenied
		}
		t.op = "close"
	default:
		return nil, nil, ntDenied
	}
	p["op"], p["handle"] = t.op, t.handle
	return t, p, 0
}

func mappingWide(text string) []byte {
	units := utf16.Encode([]rune(text))
	b := make([]byte, len(units)*2)
	for i, v := range units {
		binary.LittleEndian.PutUint16(b[i*2:], v)
	}
	return b
}
func mapBlock(n int) []byte {
	b := make([]byte, 4+n)
	binary.LittleEndian.PutUint32(b, uint32(n))
	return b
}
func (m mappingMeta) attr() uint32 {
	if m.directory {
		return 0x11
	}
	return 1
}
func (m mappingMeta) times(b []byte) {
	for i := 0; i < 32; i += 8 {
		binary.LittleEndian.PutUint64(b[i:], (m.modified+11644473600000)*10000)
	}
}
func (m mappingMeta) info(class uint32) []byte {
	le := binary.LittleEndian
	switch class {
	case 4:
		b := mapBlock(36)
		m.times(b[4:])
		le.PutUint32(b[36:], m.attr())
		return b
	case 5:
		b := mapBlock(22)
		le.PutUint64(b[4:], m.size)
		le.PutUint64(b[12:], m.size)
		le.PutUint32(b[20:], 1)
		if m.directory {
			b[25] = 1
		}
		return b
	case 35:
		b := mapBlock(8)
		le.PutUint32(b[4:], m.attr())
		return b
	}
	return nil
}

// Match drive_file.c's packed RDPEFS structure, including the 93-byte
// FileBothDirectoryInformation prefix (no native struct alignment).
func (m mappingMeta) entry(class uint32, name string) []byte {
	wide := mappingWide(name)
	prefix := map[uint32]int{1: 64, 2: 68, 3: 93, 12: 12}[class]
	if prefix == 0 {
		return nil
	}
	b := mapBlock(prefix + len(wide))
	d := b[4:]
	le := binary.LittleEndian
	if class == 12 {
		le.PutUint32(d[8:], uint32(len(wide)))
	} else {
		m.times(d[8:])
		le.PutUint64(d[40:], m.size)
		le.PutUint64(d[48:], m.size)
		le.PutUint32(d[56:], m.attr())
		le.PutUint32(d[60:], uint32(len(wide)))
	}
	copy(d[prefix:], wide)
	return b
}

// Never expose the local volume label, serial, filesystem or free space.
func mappingVolume(class uint32) []byte {
	le := binary.LittleEndian
	switch class {
	case 1:
		name := mappingWide("AShellDir")
		b := mapBlock(17 + len(name))
		le.PutUint32(b[16:], uint32(len(name)))
		copy(b[21:], name)
		return b
	case 3, 7:
		n := 24
		if class == 7 {
			n = 32
		}
		b := mapBlock(n)
		le.PutUint64(b[4:], mappingMaxBytes/4096)
		le.PutUint32(b[n-4:], 8)
		le.PutUint32(b[n:], 512)
		return b
	case 4:
		b := mapBlock(8)
		le.PutUint32(b[4:], 7)
		le.PutUint32(b[8:], 2)
		return b
	case 5:
		name := mappingWide("AShell")
		b := mapBlock(12 + len(name))
		le.PutUint32(b[4:], 0x80006)
		le.PutUint32(b[8:], 200)
		le.PutUint32(b[12:], uint32(len(name)))
		copy(b[16:], name)
		return b
	}
	return nil
}
