//go:build cgo && windows && (amd64 || arm64)

package main

/*
#include <windows.h>
#include <stdint.h>
typedef struct ash_slot_gpu ash_slot_gpu;
ash_slot_gpu* ash_gpu_open(uintptr_t, uintptr_t, UINT64, UINT, UINT, UINT*, HRESULT*);
void ash_gpu_close(ash_slot_gpu*);
int ash_gpu_write(ash_slot_gpu*, const BYTE*, size_t, UINT, const UINT*, UINT, UINT, UINT*, HRESULT*);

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
	m := &surface{id: c.ID, generation: c.Generation, luid: c.Luid}
	if c.Type == "textureBind" {
		var stage C.UINT
		var status C.HRESULT
		p := C.ash_gpu_open(C.uintptr_t(c.Resource), C.uintptr_t(c.Fence), C.UINT64(c.Luid), C.UINT(c.Width), C.UINT(c.Height), &stage, &status)
		m.stage, m.status = uint32(stage), uint32(status)
		if p != nil {
			m.texture = &dxSlot{p, m}
		} else if stage == 2 {
			m.degraded = "adapter"
		} else {
			m.degraded = "device"
		}
	}
	if view == nil {
		m.closeTexture()
		return nil, invalid
	}
	m.data = unsafe.Slice((*byte)(view), n)
	m.unmap = func() { C.UnmapViewOfFile(C.LPCVOID(view)) }
	return m, nil
}

type dxSlot struct {
	p *C.ash_slot_gpu
	m *surface
}

func (d *dxSlot) close() { C.ash_gpu_close(d.p) }
func (d *dxSlot) write(data []byte, stride int, ranges [][6]uint32, seq uint32) bool {
	var stage C.UINT
	var status C.HRESULT
	ok := len(data) > 0 && len(ranges) > 0 && C.ash_gpu_write(d.p, (*C.BYTE)(unsafe.Pointer(&data[0])), C.size_t(len(data)), C.UINT(stride), (*C.UINT)(unsafe.Pointer(&ranges[0])), C.UINT(len(ranges)), C.UINT(seq), &stage, &status) != 0
	d.m.stage, d.m.status = uint32(stage), uint32(status)
	return ok
}
