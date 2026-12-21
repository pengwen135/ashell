//go:build linux && cgo && !android && (amd64 || arm64)

package main

import (
	"os"
	"testing"
)

func TestLinuxDrivePinRequiresUniqueWriterAndNoReopen(t *testing.T) {
	dir := t.TempDir()
	root, err := os.Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer root.Close()
	d := linuxDrive{int(root.Fd()), -1}
	open := func() *os.File {
		f, e := os.OpenFile(dir+"/item", os.O_CREATE|os.O_RDWR, 0600)
		if e != nil {
			t.Fatal(e)
		}
		return f
	}
	a, b := open(), open()
	if _, _, ok := d.pin("item"); ok {
		t.Fatal("two writers")
	}
	b.Close()
	p, _, ok := d.pin("item")
	if !ok {
		t.Fatal("unique writer")
	}
	defer p.release()
	if _, ok = p.inspect(true); ok {
		t.Fatal("still open")
	}
	a.Close()
	if _, ok = p.inspect(true); !ok {
		t.Fatal("missing close")
	}
	c := open()
	defer c.Close()
	if _, ok = p.inspect(true); ok {
		t.Fatal("reopened")
	}
}
