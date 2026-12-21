//go:build !windows

package main

import (
	"os"
	"syscall"
)

func ordinary(info os.FileInfo) bool {
	stat, ok := info.Sys().(*syscall.Stat_t)
	return ok && stat.Uid == uint32(os.Geteuid())
}
func singleLink(_ string, info os.FileInfo) bool {
	stat, ok := info.Sys().(*syscall.Stat_t)
	return ok && stat.Nlink == 1
}
func privateTemp(root string) bool {
	// The parent may have a different TMPDIR (especially macOS). It clears
	// the child's environment, so check ownership and privacy on the actual dir.
	info, e := os.Lstat(root)
	return e == nil && info.Mode().Perm() == 0700 && ordinary(info)
}
