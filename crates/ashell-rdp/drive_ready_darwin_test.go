//go:build darwin && cgo && !ios && (amd64 || arm64)

package main

import (
	"io"
	"os"
	"testing"
)

// Only the explicitly launched Rust fixture provides an authenticated socket,
// fresh working directory and pipe barriers. Synthetic IRPs, real APFS fds.
func TestDriveClosePipePeer(t *testing.T) {
	if os.Getenv("ASHELL_RDP_TEST_CLOSE") != "1" {
		t.Skip("requires Rust parent")
	}
	share, err := os.Getwd()
	if err != nil || validateDrive(share) != nil {
		t.Fatal("not a private test drive")
	}
	d := inheritedDrive(share)
	if d == nil {
		t.Fatal("private channel or APFS unavailable")
	}
	defer d.stop()
	step := func(n byte) {
		t.Helper()
		if _, err := os.Stdout.Write([]byte{n}); err != nil {
			t.Fatal("signal")
		}
		var b [1]byte
		if _, err := io.ReadFull(os.Stdin, b[:]); err != nil || b[0] != n {
			t.Fatal("barrier")
		}
	}
	irpRequest(d, irpCreate(1, 2, 2, 0, testDownload))
	f, err := os.OpenFile("下载/测试.txt", os.O_CREATE|os.O_EXCL|os.O_RDWR, 0600)
	if err != nil {
		t.Fatal("create")
	}
	irpResponse(d, 1, 0, 2, 21)
	for i, chunk := range []string{"ab", "cd"} {
		irpWrite(d, 2, 2, uint32(i*2), 2)
		if _, err = f.WriteString(chunk); err != nil {
			t.Fatal("write")
		}
		irpResponse(d, 2, 0, 2, 21)
	}
	irpRequest(d, irpHeader(2, 2, 3))
	if f.Close() != nil {
		t.Fatal("close")
	}
	step(1) // close seen locally, still no protocol completion
	irpResponse(d, 3, 0, 0, 20)
	step(2)
	irpRequest(d, irpCreate(1, 2, 1, 0, testDownload))
	step(3) // invalidation before WinPR is allowed to reopen
	f, err = os.OpenFile("下载/测试.txt", os.O_RDWR, 0)
	if err != nil {
		t.Fatal("open")
	}
	irpResponse(d, 1, 0, 3, 21)
	irpWrite(d, 3, 2, 0, 4)
	if _, err = f.WriteString("efgh"); err != nil {
		t.Fatal("rewrite")
	}
	irpResponse(d, 2, 0, 4, 21)
	irpRequest(d, irpHeader(2, 3, 3))
	if f.Close() != nil {
		t.Fatal("close")
	}
	irpResponse(d, 3, 0, 0, 20)
	step(4)
}
