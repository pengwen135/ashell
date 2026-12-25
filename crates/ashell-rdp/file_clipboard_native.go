//go:build cgo

package main

/*
#include "bridge.h"
*/
import "C"
import "unsafe"

func fileState(n C.int) capability {
	switch n {
	case C.ASH_ALLOWED:
		return allowed
	case C.ASH_NEGOTIATING:
		return negotiating
	case C.ASH_DENIED:
		return denied
	default:
		return unknown
	}
}

func (d device) filePoll(buf []byte) fileSnapshot {
	p := C.ash_file_poll(d.p, (*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(buf))), C.size_t(len(buf)))
	events := [...]int{C.ASH_FILE_DESCRIPTOR: gotList, C.ASH_FILE_BYTES: gotBytes, C.ASH_FILE_NEED_LIST: needList,
		C.ASH_FILE_NEED_SIZE: needSize, C.ASH_FILE_NEED_RANGE: needRange, C.ASH_FILE_FAILED: fileFailed,
		C.ASH_FILE_IMAGE: gotImage, C.ASH_FILE_NEED_IMAGE: needImage}
	ev := fileFailed
	if p.event >= 0 && int(p.event) < len(events) {
		ev = events[p.event]
	}
	return fileSnapshot{revision: uint32(p.revision), to: fileState(p.to), from: fileState(p.from),
		transport: p.transport != 0, published: p.published != 0, failed: p.failed != 0, event: ev, index: uint32(p.index), offset: uint32(p.offset), length: uint32(p.length)}
}

func (d device) fileAction(rev uint32, op int, index, offset, length uint32, data []byte) int {
	ops := [...]C.int{stopFiles: C.ASH_FILE_STOP, resetFiles: C.ASH_FILE_RESET, getList: C.ASH_FILE_FETCH,
		offerList: C.ASH_FILE_OFFER, getSize: C.ASH_FILE_SIZE, getRange: C.ASH_FILE_RANGE, answerFile: C.ASH_FILE_REPLY,
		rejectSource: C.ASH_FILE_REJECT_SOURCE, imageRange: C.ASH_FILE_IMAGE_RANGE, offerImage: C.ASH_FILE_OFFER_IMAGE}
	return int(C.ash_file_action(d.p, C.uint32_t(rev), ops[op], C.uint32_t(index), C.uint32_t(offset),
		C.uint32_t(length), (*C.uint8_t)(unsafe.Pointer(unsafe.SliceData(data))), C.size_t(len(data))))
}
