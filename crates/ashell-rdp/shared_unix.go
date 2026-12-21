//go:build cgo && (linux || darwin) && (amd64 || arm64) && !android && !ios

package main

/*
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/uio.h>
#include <unistd.h>
#ifdef __APPLE__
#include <libproc.h>
#include <sys/proc_info.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <sys/mman.h>
#endif

// Check the inherited socket and private greeting before taking ownership.
// Never close, read or change flags on a lease marker, pipe or stdio.
static int ash_channel(int fd, const void* cookie) {
#if defined(__APPLE__) && !defined(PROC_PIDFDPSHMINFO)
    // This SDK cannot distinguish POSIX shared memory from an ordinary file.
    return 0;
#endif
    struct sockaddr_un addr = {0};
    socklen_t len = sizeof(addr);
    int type = 0;
    socklen_t n = sizeof(type);
    unsigned char hello[33];
    if (fd < 3 || getsockopt(fd, SOL_SOCKET, SO_TYPE, &type, &n) || type != SOCK_DGRAM ||
        getsockname(fd,(struct sockaddr*)&addr,&len) || addr.sun_family != AF_UNIX ||
        memcmp(addr.sun_path,(char[sizeof(addr.sun_path)]){0},sizeof(addr.sun_path)) ||
        recv(fd,hello,sizeof(hello),MSG_DONTWAIT|MSG_PEEK) != 32 ||
        memcmp(cookie,hello,32)) return 0;
    return !fcntl(fd,F_SETFD,FD_CLOEXEC) &&
        recv(fd,hello,sizeof(hello),MSG_DONTWAIT)==32 && !memcmp(cookie,hello,32);
}

// One datagram, one descriptor. Collect and close even the visible prefix
// of malformed/truncated ancillary data. The kernel drops excess rights.
static int ash_slot(int channel, const unsigned char* expected, size_t size) {
    unsigned char tag[21];
    union { struct cmsghdr align; unsigned char bytes[128]; } control = {0};
    struct iovec iov = {tag,sizeof(tag)};
    struct msghdr msg = {0};
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.bytes;
    msg.msg_controllen = sizeof(control.bytes);
    int flags = MSG_DONTWAIT;
#ifdef __linux__
    flags |= MSG_CMSG_CLOEXEC;
#endif
    ssize_t n;
    do { n = recvmsg(channel,&msg,flags); } while (n < 0 && errno == EINTR);
    if (n < 0) return -1;
    int fd = -1;
    int bad = n != 20 || memcmp(tag,expected,20) || (msg.msg_flags & (MSG_CTRUNC|MSG_TRUNC));
    for (struct cmsghdr* c = CMSG_FIRSTHDR(&msg); c; c = CMSG_NXTHDR(&msg,c)) {
        if (c->cmsg_level != SOL_SOCKET || c->cmsg_type != SCM_RIGHTS || c->cmsg_len < CMSG_LEN(0) ||
            c->cmsg_len > (size_t)(control.bytes + msg.msg_controllen - (unsigned char*)c)) {
            bad = 1;
            continue;
        }
        size_t len = c->cmsg_len - CMSG_LEN(0);
        if (len != sizeof(int)) bad = 1;
        for (size_t i = 0; i + sizeof(int) <= len; i += sizeof(int)) {
            int received;
            memcpy(&received, (unsigned char*)CMSG_DATA(c)+i, sizeof(received));
            if (fd != -1) { close(received); bad = 1; }
            else fd = received;
        }
    }
    if (fd == -1) return -1;
    struct stat st;
    int mode = fcntl(fd,F_GETFL);
    if (bad || fd < 3 || mode < 0 || (mode & O_ACCMODE) != O_RDWR || (mode & O_APPEND) ||
        fcntl(fd,F_SETFD,FD_CLOEXEC) || fstat(fd,&st) || st.st_uid != geteuid()) goto reject;
#ifdef __linux__
    int seals = fcntl(fd,F_GET_SEALS);
    int required = F_SEAL_SEAL|F_SEAL_GROW|F_SEAL_SHRINK;
    if (!S_ISREG(st.st_mode) || st.st_nlink || st.st_size != (off_t)size ||
        seals < 0 || (seals & required) != required || (seals & F_SEAL_WRITE)) goto reject;
#elif defined(PROC_PIDFDPSHMINFO)
    struct pshm_fdinfo info;
    long page = sysconf(_SC_PAGESIZE);
    if (page <= 0 || proc_pidfdinfo(getpid(),fd,PROC_PIDFDPSHMINFO,&info,sizeof(info)) != sizeof(info) ||
        (st.st_size != (off_t)size && st.st_size != (off_t)((size+page-1)/page*page))) goto reject;
#else
    // Without a reliable object type check never map an arbitrary file.
    goto reject;
#endif
    return fd;
reject:
    close(fd);
    return -1;
}

static void* ash_attach(int fd, size_t size) {
#ifdef __APPLE__
    void* v = mmap(NULL,size,PROT_READ|PROT_WRITE,MAP_SHARED,fd,0);
    return v == MAP_FAILED ? NULL : v;
#else
    return NULL;
#endif
}
static void ash_detach(int fd, void* v, size_t size) {
#ifdef __APPLE__
    if (v) munmap(v,size);
#endif
    close(fd);
}

// Never construct a slice over memory the peer can change. Return storage
// faults to the protocol loop instead of taking a signal on an mmap store.
static int ash_store(int fd, void* v, const unsigned char* data, size_t size) {
#ifdef __APPLE__
    return v && size <= UINT32_MAX && mach_vm_write(mach_task_self(),(mach_vm_address_t)v,
        (vm_offset_t)data,(mach_msg_type_number_t)size) == KERN_SUCCESS;
#else
    size_t pos = 0;
    while (pos < size) {
        ssize_t n = pwrite(fd,data+pos,size-pos,(off_t)pos);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return 0;
        pos += n;
    }
    return 1;
#endif
}
*/
import "C"

import (
	"encoding/binary"
	"os"
	"runtime"
	"strconv"
	"strings"
	"syscall"
	"unsafe"
)

const unixFrames = true

type unixChannel struct {
	fd   int
	last uint64
}

func inheritedFrames() frameChannel {
	value := os.Getenv("ASHELL_RDP_SHARED_SOCKET")
	if value == "" {
		return nil
	}
	_ = os.Unsetenv("ASHELL_RDP_SHARED_SOCKET")
	return takeChannel(value)
}

func takeChannel(value string) frameChannel {
	fields := strings.Split(value, ":")
	if len(fields) != 3 || fields[0] != "1" || len(fields[2]) != 32 {
		return nil
	}
	fd, err := strconv.ParseUint(fields[1], 10, 31)
	if err != nil || fd < 3 || strconv.FormatUint(fd, 10) != fields[1] {
		return nil
	}
	cookie := []byte(fields[2])
	if C.ash_channel(C.int(fd), unsafe.Pointer(&cookie[0])) != 1 {
		return nil
	}
	return &unixChannel{fd: int(fd)}
}

func (ch *unixChannel) close() {
	if ch.fd >= 3 {
		_ = syscall.Close(ch.fd)
		ch.fd = -1
	}
}

func (ch *unixChannel) bind(c command) (*surface, error) {
	if ch.fd < 3 || c.ID <= ch.last || c.Epoch == 0 || c.Handle != 0 || !dimensions(c.Width, c.Height) {
		return nil, invalid
	}
	var tag [20]byte
	binary.LittleEndian.PutUint64(tag[:], c.ID)
	binary.LittleEndian.PutUint32(tag[8:], c.Epoch)
	binary.LittleEndian.PutUint32(tag[12:], uint32(c.Width))
	binary.LittleEndian.PutUint32(tag[16:], uint32(c.Height))
	n := c.Width * c.Height * 4
	size := C.size_t(n)
	fd := C.ash_slot(C.int(ch.fd), (*C.uchar)(unsafe.Pointer(&tag[0])), size)
	if fd < 0 {
		return nil, invalid
	}
	ch.last = c.ID
	view := C.ash_attach(fd, size)
	if runtime.GOOS == "darwin" && view == nil {
		C.ash_detach(fd, nil, size)
		return nil, invalid
	}
	return &surface{
		id: c.ID, data: make([]byte, n),
		store: func(data []byte) error {
			if len(data) == 0 || len(data) > n || C.ash_store(fd, view, (*C.uchar)(unsafe.Pointer(&data[0])), C.size_t(len(data))) != 1 {
				return invalid
			}
			return nil
		},
		unmap: func() { C.ash_detach(fd, view, size) },
	}, nil
}
