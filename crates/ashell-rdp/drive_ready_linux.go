//go:build linux && cgo && !android && (amd64 || arm64)

package main

import (
	"io"
	"os"
	"strconv"
	"syscall"
)

// Only authenticated CLOSE completions from the drive observer can publish.
// A single IN_CLOSE_WRITE cannot identify the writer or prove all handles closed.
type linuxDrive struct{ root, socket int }
type linuxPin struct {
	d          *linuxDrive
	name       string
	fd, writer int
}

func inheritedDrive(path string) *driveObserver {
	fd, cookie := driveSocket()
	if fd < 3 {
		return nil
	}
	t, err := syscall.GetsockoptInt(fd, syscall.SOL_SOCKET, syscall.SO_TYPE)
	if err != nil || t != syscall.SOCK_STREAM {
		return nil
	}
	addr, err := syscall.Getsockname(fd)
	if _, ok := addr.(*syscall.SockaddrUnix); err != nil || !ok {
		return nil
	}
	var hello [33]byte
	n, _, err := syscall.Recvfrom(fd, hello[:], syscall.MSG_PEEK|syscall.MSG_DONTWAIT)
	if err != nil || n != 32 || string(hello[:n]) != cookie {
		return nil
	}
	syscall.CloseOnExec(fd)
	n, _, err = syscall.Recvfrom(fd, hello[:], syscall.MSG_DONTWAIT)
	if err != nil || n != 32 || string(hello[:n]) != cookie {
		syscall.Close(fd)
		return nil
	}
	flags := syscall.O_RDONLY | syscall.O_NONBLOCK | syscall.O_NOFOLLOW | syscall.O_CLOEXEC | syscall.O_DIRECTORY
	share, err := syscall.Open(path, flags, 0)
	if err != nil {
		syscall.Close(fd)
		return nil
	}
	root, err := syscall.Openat(share, "下载", flags, 0)
	syscall.Close(share)
	if err != nil {
		syscall.Close(fd)
		return nil
	}
	return newDriveObserver(&linuxDrive{root, fd})
}

func (d *linuxDrive) lookup(name string) (driveObject, bool) {
	const oPath = 0x200000
	fd, err := syscall.Openat(d.root, name, oPath|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0)
	if err != nil {
		return driveObject{}, err == syscall.ENOENT
	}
	defer syscall.Close(fd)
	var st, dir syscall.Stat_t
	if syscall.Fstat(fd, &st) != nil || syscall.Fstat(d.root, &dir) != nil || st.Dev != dir.Dev ||
		st.Uid != uint32(os.Geteuid()) || st.Nlink != 1 || st.Mode&syscall.S_IFMT != syscall.S_IFREG {
		return driveObject{}, false
	}
	return driveObject{st.Dev, st.Ino}, true
}

// Inspect this helper's descriptors only. Any inaccessible or ambiguous
// descriptor set fails closed. Never borrow or close a WinPR descriptor.
func linuxWriter(target driveObject) (int, bool) {
	dir, err := os.Open("/proc/self/fd")
	if err != nil {
		return -1, false
	}
	defer dir.Close()
	names, err := dir.Readdirnames(513)
	if (err != nil && err != io.EOF) || len(names) > 512 {
		return -1, false
	}
	writer := -1
	for _, name := range names {
		fd, err := strconv.Atoi(name)
		if err != nil || fd < 0 {
			return -1, false
		}
		flags, _, errno := syscall.Syscall(syscall.SYS_FCNTL, uintptr(fd), syscall.F_GETFL, 0)
		if errno != 0 {
			return -1, false
		}
		if flags&syscall.O_ACCMODE == syscall.O_RDONLY {
			continue
		}
		var st syscall.Stat_t
		if syscall.Fstat(fd, &st) != nil {
			return -1, false
		}
		if st.Dev != target.dev || st.Ino != target.ino {
			continue
		}
		if fd < 3 || writer >= 0 || flags&syscall.O_ACCMODE != syscall.O_RDWR || flags&syscall.O_APPEND != 0 {
			return -1, false
		}
		writer = fd
	}
	return writer, true
}

func (d *linuxDrive) pin(name string) (drivePin, driveStamp, bool) {
	fd, err := syscall.Openat(d.root, name, syscall.O_RDONLY|syscall.O_NONBLOCK|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, driveStamp{}, false
	}
	p := &linuxPin{d, name, fd, -1}
	if s, ok := p.stamp(); ok {
		if writer, ok := linuxWriter(s.driveObject); ok && writer >= 3 {
			p.writer = writer
			return p, s, true
		}
	}
	p.release()
	return nil, driveStamp{}, false
}

func (p *linuxPin) stamp() (driveStamp, bool) {
	var st syscall.Stat_t
	obj, ok := p.d.lookup(p.name)
	if !ok || obj.ino == 0 || syscall.Fstat(p.fd, &st) != nil || st.Ino != obj.ino || st.Dev != obj.dev || st.Nlink != 1 {
		return driveStamp{}, false
	}
	return driveStamp{obj, uint64(st.Size), uint64(st.Mtim.Sec), uint64(st.Mtim.Nsec), uint64(st.Ctim.Sec), uint64(st.Ctim.Nsec)}, true
}

func (p *linuxPin) inspect(closed bool) (driveStamp, bool) {
	s, ok := p.stamp()
	if !ok {
		return driveStamp{}, false
	}
	fd, ok := linuxWriter(s.driveObject)
	want := p.writer
	if closed {
		want = -1
	}
	return s, ok && fd == want
}
func (p *linuxPin) release() { syscall.Close(p.fd) }
func (d *linuxDrive) send(b []byte) bool {
	n, err := syscall.SendmsgN(d.socket, b, nil, nil, syscall.MSG_DONTWAIT|syscall.MSG_NOSIGNAL)
	return err == nil && n == len(b)
}
func (d *linuxDrive) shutdown() {
	syscall.Shutdown(d.socket, syscall.SHUT_RDWR)
	syscall.Close(d.socket)
	syscall.Close(d.root)
}
