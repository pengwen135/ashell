//go:build cgo && windows && (amd64 || arm64)

package main

/*
#include <windows.h>
#include <stdint.h>

// The parent duplicated only section mapping rights into this process.
// Mapping retains the section, so close the transferred handle even on failure.
static void* ash_map_frame(uintptr_t handle, size_t length) {
    void* view = MapViewOfFile((HANDLE)handle, FILE_MAP_WRITE, 0, 0, length);
    CloseHandle((HANDLE)handle);
    return view;
}
*/
import "C"
import "unsafe"

const sharedSupported = true

func openShared(c command) (*surface, error) {
	n := c.Width * c.Height * 4
	view := C.ash_map_frame(C.uintptr_t(c.Handle), C.size_t(n))
	if view == nil {
		return nil, invalid
	}
	return &surface{id: c.ID, data: unsafe.Slice((*byte)(view), n), unmap: func() { C.UnmapViewOfFile(C.LPCVOID(view)) }}, nil
}
