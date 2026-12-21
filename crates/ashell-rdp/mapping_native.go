//go:build cgo

package main

/*
#include "bridge.h"
*/
import "C"

import (
	"time"
	"unsafe"
)

//export goMappingGuard
func goMappingGuard(token C.uintptr_t, retire C.int) C.int {
	s := callback(token)
	m := s.mapping
	if m == nil {
		return 0
	}
	if retire != 0 {
		m.stopped.Store(true)
	}
	return flag(!m.stopped.Load() && s.ctx.Err() == nil)
}

func (d device) mapPoll() (mappingIRP, capability, bool) {
	// Polling is on the hot frame path. Reuse one bounded scratch buffer.
	buf := d.pumpBuffer
	q := C.ash_map_poll(d.p, (*C.uint8_t)(unsafe.Pointer(&buf[0])))
	state := unknown
	switch q.state {
	case C.ASH_NEGOTIATING:
		state = negotiating
	case C.ASH_ALLOWED:
		state = allowed
	case C.ASH_DENIED:
		state = denied
	}
	if q.size > C.ASH_MAP_INPUT {
		return mappingIRP{}, unknown, true
	}
	return mappingIRP{serial: uint32(q.serial), file: uint32(q.file), major: uint32(q.major),
		minor: uint32(q.minor), body: buf[:q.size], until: time.Now().Add(time.Duration(q.remaining_ms) * time.Millisecond)}, state, q.retired != 0
}
func (d device) mapReply(serial, status uint32, data []byte) bool {
	return C.ash_map_reply(d.p, C.uint32_t(serial), C.uint32_t(status),
		(*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(data))), C.size_t(len(data))) != 0
}
func (d device) mapStop() { C.ash_map_stop(d.p) }
