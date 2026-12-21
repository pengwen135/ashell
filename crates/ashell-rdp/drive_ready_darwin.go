//go:build darwin && cgo && !ios && (amd64 || arm64)

package main

/*
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/proc_info.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

static int close_socket(int fd, const char* cookie) {
    int type = 0, on = 1;
    struct sockaddr_un addr = {0};
    socklen_t n = sizeof(type), len = sizeof(addr);
    char hello[33];
    if (fd < 3 || getsockopt(fd, SOL_SOCKET, SO_TYPE, &type, &n) || type != SOCK_STREAM ||
        getsockname(fd, (struct sockaddr*)&addr, &len) || addr.sun_family != AF_UNIX ||
        memcmp(addr.sun_path, (char[sizeof(addr.sun_path)]){0}, sizeof(addr.sun_path)) ||
        recv(fd, hello, sizeof(hello), MSG_DONTWAIT | MSG_PEEK) != 32 ||
        memcmp(hello, cookie, 32)) return 0;
    return !fcntl(fd, F_SETFD, FD_CLOEXEC) &&
        !setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof(on)) &&
        recv(fd, hello, sizeof(hello), MSG_DONTWAIT) == 32 && !memcmp(hello, cookie, 32);
}

static int close_root(const char* path) {
    int flags = O_DIRECTORY | O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC;
    int share = open(path, flags);
    if (share < 0) return -1;
    int root = openat(share, "下载", flags);
    close(share);
    if (root < 0) return -1;
    struct statfs fs;
    if (fstatfs(root, &fs) || !(fs.f_flags & MNT_LOCAL) ||
        (fs.f_flags & MNT_IGNORE_OWNERSHIP) || strcmp(fs.f_fstypename, "apfs")) {
        close(root);
        return -1;
    }
    return root;
}

static int close_stat(int root, const char* name, int pin, uint64_t* stamp) {
    struct stat s, current, dir;
    if (fstatat(root, name, &s, AT_SYMLINK_NOFOLLOW))
        return pin < 0 && errno == ENOENT ? 0 : -1;
    if (!S_ISREG(s.st_mode) || s.st_nlink != 1 || s.st_uid != geteuid() ||
        fstat(root, &dir) || s.st_dev != dir.st_dev) return -1;
    if (pin >= 0) {
        if (fstat(pin, &current) || current.st_dev != s.st_dev || current.st_ino != s.st_ino ||
            current.st_nlink != 1) return -1;
        s = current;
    }
    stamp[0] = (uint32_t)s.st_dev;
    stamp[1] = s.st_ino;
    stamp[2] = s.st_size;
    stamp[3] = s.st_mtimespec.tv_sec;
    stamp[4] = s.st_mtimespec.tv_nsec;
    stamp[5] = s.st_ctimespec.tv_sec;
    stamp[6] = s.st_ctimespec.tv_nsec;
    return 1;
}

static int close_pin(int root, const char* name) {
    return openat(root, name, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
}

// WinPR FileCreateFileA uses unbuffered wb+/rb+ for these accesses. Never
// borrow the SDK fd for reading or closing. Only inspect this helper's own
// descriptor metadata. Refuse truncated enumeration or competing writers.
static int close_writer(int pin) {
    struct proc_fdinfo fds[512];
    struct stat target;
    if (fstat(pin, &target)) return -2;
    int bytes = proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, fds, sizeof(fds));
    if (bytes <= 0 || (size_t)bytes >= sizeof(fds) || bytes % sizeof(fds[0])) return -2;
    int writer = -1;
    for (size_t i = 0; i < (size_t)bytes / sizeof(fds[0]); i++) {
        if (fds[i].proc_fdtype != PROX_FDTYPE_VNODE) continue;
        int fd = fds[i].proc_fd;
        int flags = fcntl(fd, F_GETFL);
        if (flags < 0) return -2;
        if ((flags & O_ACCMODE) == O_RDONLY) continue;
        struct stat s;
        if (fstat(fd, &s)) return -2;
        if (s.st_dev != target.st_dev || s.st_ino != target.st_ino) continue;
        if (writer >= 0 || fd < 3 || (flags & O_ACCMODE) != O_RDWR || (flags & O_APPEND)) return -2;
        writer = fd;
    }
    return writer;
}
*/
import "C"

import (
	"syscall"
	"unsafe"
)

type darwinDrive struct{ root, socket C.int }
type darwinPin struct {
	d          *darwinDrive
	leaf       *C.char
	fd, writer C.int
}

func inheritedDrive(path string) *driveObserver {
	fd, key := driveSocket()
	if fd < 0 {
		return nil
	}
	cookie := C.CString(key)
	defer C.free(unsafe.Pointer(cookie))
	if C.close_socket(C.int(fd), cookie) == 0 {
		return nil
	}
	share := C.CString(path)
	defer C.free(unsafe.Pointer(share))
	root := C.close_root(share)
	if root < 0 {
		_ = syscall.Close(int(fd))
		return nil
	}
	return newDriveObserver(&darwinDrive{root, C.int(fd)})
}

func (d *darwinDrive) lookup(name string) (driveObject, bool) {
	leaf := C.CString(name)
	defer C.free(unsafe.Pointer(leaf))
	var s [7]C.uint64_t
	ok := C.close_stat(d.root, leaf, -1, &s[0])
	return driveObject{uint64(s[0]), uint64(s[1])}, ok >= 0
}
func (d *darwinDrive) pin(name string) (drivePin, driveStamp, bool) {
	p := &darwinPin{d: d, leaf: C.CString(name)}
	p.fd = C.close_pin(d.root, p.leaf)
	if p.fd >= 0 {
		p.writer = C.close_writer(p.fd)
		if p.writer >= 3 {
			if s, ok := p.stamp(); ok {
				return p, s, true
			}
		}
	}
	p.release()
	return nil, driveStamp{}, false
}
func (p *darwinPin) stamp() (driveStamp, bool) {
	var a [7]C.uint64_t
	if C.close_stat(p.d.root, p.leaf, p.fd, &a[0]) != 1 {
		return driveStamp{}, false
	}
	return driveStamp{driveObject{uint64(a[0]), uint64(a[1])}, uint64(a[2]), uint64(a[3]), uint64(a[4]), uint64(a[5]), uint64(a[6])}, true
}
func (p *darwinPin) inspect(closed bool) (driveStamp, bool) {
	expected := p.writer
	if closed {
		expected = -1
	}
	if C.close_writer(p.fd) != expected {
		return driveStamp{}, false
	}
	return p.stamp()
}
func (p *darwinPin) release() {
	if p.fd >= 0 {
		C.close(p.fd)
	}
	C.free(unsafe.Pointer(p.leaf))
}
func (d *darwinDrive) send(b []byte) bool {
	return C.send(d.socket, unsafe.Pointer(&b[0]), C.size_t(len(b)), C.MSG_DONTWAIT) == C.ssize_t(len(b))
}
func (d *darwinDrive) shutdown() {
	C.shutdown(d.socket, C.SHUT_RDWR)
	C.close(d.socket)
	C.close(d.root)
}
