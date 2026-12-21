package main

import (
	"encoding/base64"
	"encoding/binary"
	"slices"
	"strings"
)

const mappingMaxFile = 256 << 20

// v2 authorizes only FILE_CREATE. OPEN_IF, SUPERSEDE and both overwrite
// dispositions are never translated, even if the leaf appears absent.
func (m *directoryMapping) createIRP(q mappingIRP) (*mappingTask, payload, uint32) {
	b, le := q.body, binary.LittleEndian
	if !m.grant.creates() || q.major != mapCreate || q.minor != 0 || q.file != 0 || q.serial == 0 || q.serial > mappingMaxRequests ||
		len(b) < 32 || len(b) > 4130 || le.Uint32(b[20:]) != 2 || int(le.Uint32(b[28:])) != len(b)-32 {
		return nil, nil, ntDenied
	}
	access, options, size := le.Uint32(b), le.Uint32(b[24:]), le.Uint64(b[4:])
	// Access flags never translate to host permissions. No DELETE, security
	// writes, directory, delete-on-close, backup intent or reparse options.
	if access&0x40000002 == 0 || access&^uint32(0xc012019f) != 0 ||
		le.Uint32(b[12:])&^uint32(0xa0) != 0 || le.Uint32(b[16:])&^uint32(7) != 0 ||
		options&^uint32(0x87e) != 0 || options&0x30 == 0x30 {
		return nil, nil, ntDenied
	}
	text, ok := mappingUTF16(b[32:])
	parts, valid := mappingPath(text)
	if !ok || !valid || len(parts) == 0 {
		return nil, nil, ntDenied
	}
	for _, component := range parts {
		if strings.HasPrefix(component, ".") {
			return nil, nil, ntDenied
		}
	}
	switch strings.ToLower(parts[len(parts)-1]) {
	case "desktop.ini", "autorun.inf", "thumbs.db":
		return nil, nil, ntDenied
	}
	if len(m.handles) >= mappingMaxHandles || size > mappingMaxFile {
		return nil, nil, ntLimit
	}
	handle := uint32(0x40000000) + q.serial
	h := mappingHandle{writer: true, expected: size, hasExpected: size != 0}
	t := &mappingTask{serial: q.serial, handle: handle, major: q.major, op: "create", opened: h, until: q.until}
	return t, payload{"epoch": m.grant.Epoch, "requestId": q.serial, "op": t.op, "handle": handle, "components": parts, "allocation": size}, 0
}

// Any malformed or unsupported operation against a staging handle is
// ordered as an abort, never a local failure followed by a successful CLOSE.
func (m *directoryMapping) writerIRP(q mappingIRP, h mappingHandle) (*mappingTask, payload, uint32) {
	b, le := q.body, binary.LittleEndian
	t := &mappingTask{serial: q.serial, handle: q.file, major: q.major, op: "abort", until: q.until}
	p := payload{"epoch": m.grant.Epoch, "requestId": q.serial, "handle": q.file}
	if q.minor == 0 && len(b) >= 32 {
		switch q.major {
		case mapWrite:
			n, offset := le.Uint32(b), le.Uint64(b[4:])
			if n == 0 || n > mappingMaxRead || int(n) != len(b)-32 || offset != h.written ||
				offset+uint64(n) > mappingMaxFile || (h.allocation != 0 && offset+uint64(n) > h.allocation) || (h.hasExpected && offset+uint64(n) > h.expected) {
				break
			}
			t.op, t.length = "write", n
			p["offset"], p["data"] = offset, base64.StdEncoding.EncodeToString(b[32:])
			h.written += uint64(n)
			h.meta.size = h.written
		case mapQuery, mapVolume:
			if len(b) != 32 || le.Uint32(b[4:]) != 0 {
				break
			}
			class := le.Uint32(b)
			if q.major == mapQuery && slices.Contains([]uint32{4, 5, 35}, class) || q.major == mapVolume && slices.Contains([]uint32{1, 3, 4, 5, 7}, class) {
				t.op, t.class = "stat", class
			}
		case mapSet:
			// Class 19 can be rounded to allocation units. It is not EOF.
			// Never resize, truncate or pad an incomplete staging file.
			class := le.Uint32(b)
			if len(b) != 40 || le.Uint32(b[4:]) != 8 || (class != 19 && class != 20) {
				break
			}
			size := le.Uint64(b[32:])
			if size > mappingMaxFile || size < h.written {
				break
			}
			if class == 19 {
				if size == 0 || size < h.allocation || (h.hasExpected && size < h.expected) {
					break
				}
				t.op, p["size"], h.allocation = "allocate", size, size
				break
			}
			if h.hasExpected && size != h.expected || h.allocation != 0 && (size == 0 || size > h.allocation) {
				break
			}
			t.op = "expect"
			p["size"] = size
			h.hasExpected, h.expected = true, size
		case mapClose:
			if len(b) == 32 && ((h.hasExpected && h.expected == h.written) || (!h.hasExpected && (h.allocation == 0 || h.allocation == h.written))) {
				t.op = "finish"
				p["size"] = h.written
			}
		}
	}
	t.opened = h
	p["op"] = t.op
	return t, p, 0
}

// Report synthetic capacity only. Rust enforces the actual lower quotas.
func mappingCreateVolume(class uint32, b []byte) {
	if b == nil {
		return
	}
	le := binary.LittleEndian
	switch class {
	case 3, 7:
		for i := 4; i < len(b)-8; i += 8 {
			le.PutUint64(b[i:], (1<<30)/4096)
		}
	case 4:
		le.PutUint32(b[8:], 0)
	case 5:
		le.PutUint32(b[4:], 6)
	}
}
