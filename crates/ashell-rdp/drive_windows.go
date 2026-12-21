package main

import (
	"os"
	"path/filepath"
	"strings"
	"syscall"
)

func ordinary(info os.FileInfo) bool {
	stat, ok := info.Sys().(*syscall.Win32FileAttributeData)
	return ok && stat.FileAttributes&syscall.FILE_ATTRIBUTE_REPARSE_POINT == 0
}
func singleLink(name string, _ os.FileInfo) bool {
	f, e := os.Open(name)
	if e != nil {
		return false
	}
	defer f.Close()
	var info syscall.ByHandleFileInformation
	return syscall.GetFileInformationByHandle(syscall.Handle(f.Fd()), &info) == nil && info.NumberOfLinks == 1 && info.FileAttributes&syscall.FILE_ATTRIBUTE_REPARSE_POINT == 0
}
func privateTemp(root string) bool {
	if strings.HasPrefix(root, "\\") {
		return false
	}
	parent, e := os.Stat(filepath.Dir(root))
	temp, e2 := os.Stat(os.TempDir())
	return e == nil && e2 == nil && os.SameFile(parent, temp)
}
