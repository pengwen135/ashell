package main

import (
	"os"
	"path/filepath"
	"strings"
)

// The parent creates a private tempfile::TempDir per session. Only its share
// child is public. In particular its staging area is not an RDPDR drive.
func validateDrive(path string) error {
	if path == "" {
		return nil
	}
	if !filepath.IsAbs(path) || filepath.Clean(path) != path || filepath.Base(path) != "share" {
		return invalid
	}
	root := filepath.Dir(path)
	name := filepath.Base(root)
	suffix, ok := strings.CutPrefix(name, "ashell-rdp-")
	if !ok || len(suffix) < 6 || len(suffix) > 64 {
		return invalid
	}
	for _, ch := range suffix {
		if !(ch >= 'a' && ch <= 'z' || ch >= 'A' && ch <= 'Z' || ch >= '0' && ch <= '9' || ch == '-' || ch == '_') {
			return invalid
		}
	}
	if !privateTemp(root) {
		return invalid
	}
	for _, dir := range []string{root, path, filepath.Join(path, "上传"), filepath.Join(path, "下载")} {
		info, e := os.Lstat(dir)
		if e != nil || !info.IsDir() || info.Mode()&os.ModeSymlink != 0 || !ordinary(info) {
			return invalid
		}
	}
	entries, e := os.ReadDir(path)
	if e != nil || len(entries) != 2 {
		return invalid
	}
	// Uploads may already have been published before attach. Reject link
	// objects and special files before handing any path to the drive plugin.
	remaining := 512*16 + 3
	return filepath.WalkDir(path, func(name string, entry os.DirEntry, err error) error {
		remaining--
		if err != nil || remaining < 0 || strings.Count(name[len(path):], string(os.PathSeparator)) > 17 {
			return invalid
		}
		info, err := entry.Info()
		if err != nil || !ordinary(info) || info.Mode()&os.ModeSymlink != 0 {
			return invalid
		}
		if !info.IsDir() && (!info.Mode().IsRegular() || !singleLink(name, info)) {
			return invalid
		}
		return nil
	})
}
