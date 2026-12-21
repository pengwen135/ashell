package main

import (
	"bytes"
	"encoding/binary"
	"testing"
	"unicode/utf16"
)

type proofFixture struct {
	s                                   driveStamp
	released, blocked, offline, changed bool
	records                             [][]byte
}

func fakeDrive() (*driveObserver, *proofFixture) {
	f := &proofFixture{s: driveStamp{driveObject: driveObject{1, 2}, mtime: 9, ctime: 8}}
	return newDriveObserver(f), f
}
func (f *proofFixture) lookup(string) (driveObject, bool) { return f.s.driveObject, true }
func (f *proofFixture) pin(string) (drivePin, driveStamp, bool) {
	f.released = false
	return f, f.s, true
}
func (f *proofFixture) stamp() (driveStamp, bool)       { return f.s, !f.changed }
func (f *proofFixture) inspect(bool) (driveStamp, bool) { return f.stamp() }
func (f *proofFixture) release()                        { f.released = true }
func (f *proofFixture) shutdown()                       { f.offline = true }
func (f *proofFixture) send(b []byte) bool {
	if f.blocked {
		return false
	}
	f.records = append(f.records, bytes.Clone(b))
	return true
}

func drivePut(b []byte, at int, v uint32) { binary.LittleEndian.PutUint32(b[at:], v) }
func irpHeader(major, file, id uint32) []byte {
	b := make([]byte, 56)
	for i, v := range []uint32{0x49524472, 1, file, id, major} {
		drivePut(b, i*4, v)
	}
	return b
}
func irpCreate(id, access, disp, allocation uint32, path string) []byte {
	b := irpHeader(0, 0, id)
	drivePut(b, 24, access)
	drivePut(b, 28, allocation)
	drivePut(b, 44, disp)
	for _, u := range utf16.Encode([]rune(path + "\x00")) {
		b = binary.LittleEndian.AppendUint16(b, u)
	}
	drivePut(b, 52, uint32(len(b)-56))
	return b
}
func irpRequest(d *driveObserver, b []byte) { d.event(1, b, uint64(len(b))) }
func irpResponse(d *driveObserver, id, status, value uint32, n int) {
	b := make([]byte, n)
	for i, v := range []uint32{0x49434472, 1, id, status, value} {
		drivePut(b, 4*i, v)
	}
	d.event(2, b, uint64(n))
}
func irpWrite(d *driveObserver, file, id, offset, n uint32) {
	b := irpHeader(4, file, id)
	drivePut(b, 24, n)
	drivePut(b, 28, offset)
	d.event(1, b[:36], 56+uint64(n))
}
func irpSet(d *driveObserver, file, id, class, value uint32) {
	b := append(irpHeader(6, file, id), make([]byte, 8)...)
	drivePut(b, 24, class)
	drivePut(b, 28, 8)
	drivePut(b, 56, value)
	irpRequest(d, b)
}
func irpFinish(d *driveObserver, file, id uint32) {
	irpRequest(d, irpHeader(2, file, id))
	irpResponse(d, id, 0, 0, 20)
}

const testDownload = "\\下载\\测试.txt"

func TestDriveCloseProofAndSynchronousReopen(t *testing.T) {
	d, f := fakeDrive()
	irpRequest(d, irpCreate(1, 2, 5, 6, testDownload))
	f.s.size = 6
	irpResponse(d, 1, 0, 2, 21)
	irpWrite(d, 2, 1, 0, 2)
	irpWrite(d, 2, 3, 2, 4)
	irpRequest(d, irpHeader(5, 2, 4))
	irpResponse(d, 4, 0, 0, 20)
	irpResponse(d, 1, 0, 2, 21)
	irpResponse(d, 3, 0, 4, 21)
	irpRequest(d, irpHeader(2, 2, 1))
	if len(f.records) != 0 {
		t.Fatal("published before close")
	}
	irpResponse(d, 1, 0, 0, 20)
	if len(f.records) != 1 || f.released || d.stopped {
		t.Fatal("missing pin")
	}
	r := f.records[0]
	if len(r) != 104 || drive64(r) != 1 || drive64(r[8:]) != 2 || drive64(r[32:]) != 6 || bytes.Contains(r, []byte("测试")) {
		t.Fatal("wire contract")
	}
	irpRequest(d, irpCreate(1, 2, 1, 0, testDownload))
	if len(f.records) != 2 || drive64(f.records[1][8:]) != 1 || !f.released {
		t.Fatal("still ready during reopen")
	}
	irpResponse(d, 1, 0, 3, 21)
	irpWrite(d, 3, 4, 0, 6)
	irpResponse(d, 4, 0, 6, 21)
	irpFinish(d, 3, 1)
	if len(f.records) != 3 || drive64(f.records[2]) != 3 {
		t.Fatal("new generation")
	}
	d.stop()
	if !f.released || !f.offline {
		t.Fatal("shutdown")
	}
}

func TestDriveCloseRejectsUnprovenObjects(t *testing.T) {
	for _, tc := range []string{"read", "upload", "nested", "traversal", "unpaired", "delete", "rename", "short", "failed", "sparse", "preallocation", "setAllocation", "badClose", "late", "changed", "replaced", "overlap", "openIf", "otherDevice", "idReuse", "duplicate", "failedCreate"} {
		t.Run(tc, func(t *testing.T) {
			d, f := fakeDrive()
			b := irpCreate(1, 2, 2, 0, testDownload)
			switch tc {
			case "read":
				b = irpCreate(1, 1, 1, 0, testDownload)
			case "upload":
				b = irpCreate(1, 2, 2, 0, "\\上传\\x")
			case "nested":
				b = irpCreate(1, 2, 2, 0, "\\下载\\子\\x")
			case "traversal":
				b = irpCreate(1, 2, 2, 0, "\\下载\\..\\x")
			case "unpaired":
				b[len(b)-4] = 0
				b[len(b)-3] = 0xd8
			case "preallocation":
				drivePut(b, 28, 6)
				f.s.size = 6
			case "openIf":
				drivePut(b, 44, 3)
			}
			irpRequest(d, b)
			if tc == "duplicate" {
				irpRequest(d, b)
			}
			if tc == "failedCreate" {
				irpResponse(d, 1, 1, 0, 21)
			} else {
				irpResponse(d, 1, 0, 2, 21)
			}
			switch tc {
			case "delete", "rename", "setAllocation":
				class := map[string]uint32{"delete": 13, "rename": 10, "setAllocation": 19}[tc]
				irpSet(d, 2, 2, class, 0)
				irpResponse(d, 2, 0, 8, 20)
			case "short", "failed", "sparse", "preallocation":
				off, n, status := uint32(0), uint32(3), uint32(0)
				if tc == "short" {
					n = 2
				}
				if tc == "failed" {
					status = 1
				}
				if tc == "sparse" {
					off = 2
				}
				irpWrite(d, 2, 2, off, 3)
				f.s.size = max(f.s.size, uint64(off+3))
				irpResponse(d, 2, status, n, 21)
			case "changed":
				f.s.ctime++
			case "replaced":
				f.changed = true
			case "overlap", "idReuse":
				irpRequest(d, irpCreate(4, 2, 1, 0, testDownload))
				file := uint32(3)
				if tc == "idReuse" {
					file = 2
				}
				irpResponse(d, 4, 0, file, 21)
				irpFinish(d, file, 5)
			case "otherDevice":
				h := irpHeader(2, 2, 2)
				drivePut(h, 4, 3)
				irpRequest(d, h)
			}
			irpRequest(d, irpHeader(2, 2, 7))
			if tc == "late" {
				irpRequest(d, irpCreate(8, 2, 1, 0, testDownload))
			}
			status := uint32(0)
			if tc == "badClose" {
				status = 1
			}
			irpResponse(d, 7, status, 0, 20)
			if len(f.records) != 0 {
				t.Fatal("unproven close escaped")
			}
		})
	}
}

func TestDriveEmptyAndBackpressure(t *testing.T) {
	for _, truncate := range []bool{true, false} {
		d, f := fakeDrive()
		if truncate {
			f.s.size = 20
		}
		irpRequest(d, irpCreate(1, 2, 5, uint32(f.s.size), testDownload))
		irpResponse(d, 1, 0, 2, 21)
		if truncate {
			irpSet(d, 2, 2, 20, 0)
			f.s.size = 0
			irpResponse(d, 2, 0, 8, 20)
		}
		irpFinish(d, 2, 3)
		if len(f.records) != 1 {
			t.Fatal("missing empty file")
		}
		f.blocked = true
		irpRequest(d, irpCreate(1, 2, 1, 0, testDownload))
		if !d.stopped || !f.offline || !f.released {
			t.Fatal("lost invalidation did not close side channel")
		}
	}
}

type pairedDrive struct {
	*proofFixture
	other *proofFixture
}

func (f pairedDrive) lookup(name string) (driveObject, bool) {
	if name == "B" {
		return f.other.lookup(name)
	}
	return f.proofFixture.lookup(name)
}

func (f pairedDrive) pin(name string) (drivePin, driveStamp, bool) {
	if name == "B" {
		return f.other.pin(name)
	}
	return f.proofFixture.pin(name)
}

func TestDriveIndependentFilesAndPipelinedClose(t *testing.T) {
	_, a := fakeDrive()
	_, b := fakeDrive()
	b.s.ino++
	d := newDriveObserver(pairedDrive{a, b})
	irpRequest(d, irpCreate(1, 2, 5, 0, testDownload))
	irpRequest(d, irpCreate(2, 2, 5, 0, "下载/B"))
	irpResponse(d, 1, 0, 2, 21)
	irpResponse(d, 2, 0, 3, 21)
	irpWrite(d, 2, 4, 0, 3)
	irpWrite(d, 3, 5, 0, 7)
	a.s.size, b.s.size = 3, 7
	irpResponse(d, 4, 0, 3, 21)
	irpRequest(d, irpHeader(2, 3, 6))
	irpResponse(d, 5, 0, 7, 21)
	irpResponse(d, 6, 0, 0, 20)
	set := append(irpHeader(6, 2, 7), make([]byte, 36)...)
	drivePut(set, 24, 4)
	drivePut(set, 28, 36)
	irpRequest(d, set)
	a.s.mtime++
	irpResponse(d, 7, 0, 36, 20)
	irpFinish(d, 2, 8)
	if len(a.records) != 2 || drive64(a.records[0][32:]) != 7 || drive64(a.records[1][32:]) != 3 {
		t.Fatal("crossed completions")
	}
	irpRequest(d, irpCreate(9, 2, 1, 0, testDownload))
	if !a.released || b.released || len(d.issued) != 1 {
		t.Fatal("unrelated proof revoked")
	}
	d.stop()
}

func TestDriveLimitsAndUnexpectedCompletions(t *testing.T) {
	d, f := fakeDrive()
	for i := 0; i < 257; i++ {
		irpRequest(d, irpHeader(5, 0, uint32(i)))
	}
	if !f.offline || len(d.pending) != 0 {
		t.Fatal("unbounded IRPs")
	}
	d, f = fakeDrive()
	irpResponse(d, 7, 0, 3, 21)
	if !f.offline || len(f.records) != 0 {
		t.Fatal("unsolicited response")
	}
}

func TestDriveAmbiguousMutationSequence(t *testing.T) {
	for _, tc := range []string{"failedSet", "outOfOrder", "interveningChange", "missingWrite"} {
		t.Run(tc, func(t *testing.T) {
			d, f := fakeDrive()
			irpRequest(d, irpCreate(1, 2, 5, 0, testDownload))
			irpResponse(d, 1, 0, 2, 21)
			switch tc {
			case "failedSet":
				irpSet(d, 2, 2, 20, 0)
				irpResponse(d, 2, 1, 8, 20)
			case "outOfOrder":
				irpWrite(d, 2, 2, 0, 3)
				irpWrite(d, 2, 3, 0, 3)
				f.s.size = 3
				irpResponse(d, 3, 0, 3, 21)
				irpResponse(d, 2, 0, 3, 21)
			case "interveningChange":
				f.s.ctime++
				irpWrite(d, 2, 2, 0, 1)
				f.s.size = 1
				irpResponse(d, 2, 0, 1, 21)
			case "missingWrite":
				irpWrite(d, 2, 2, 0, 4)
			}
			irpFinish(d, 2, 4)
			if len(f.records) != 0 || !f.released {
				t.Fatal("ambiguous close must retire its pin")
			}
		})
	}
}

func TestDriveRejectedMutationCannotCertifyPrefix(t *testing.T) {
	d, f := fakeDrive()
	irpRequest(d, irpCreate(1, 2, 2, 0, testDownload))
	irpResponse(d, 1, 0, 2, 21)
	irpWrite(d, 2, 2, 0, 1)
	f.s.size = 1
	irpResponse(d, 2, 0, 1, 21)
	d.event(3, irpHeader(4, 2, 3)[:24], 57)
	irpFinish(d, 2, 4)
	if d.stopped || len(f.records) != 0 || !f.released {
		t.Fatal("failed writer certified or session retired")
	}
}
