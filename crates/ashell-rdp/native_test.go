//go:build cgo

package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"testing"
)

// Exercise the actual linked FreeRDP constructors and settings, without
// connecting. A cancelled context is checked again by PreConnect in C.
func TestNativeSetupBeforeConnect(t *testing.T) {
	// The Windows Shell caches known folders for the life of a process.
	// Exercise every grant in a fresh process, as the supervisor does.
	arg := os.Getenv("ASHELL_TEST_NATIVE_GRANT")
	if arg == "" {
		for bits := 0; bits < 20; bits++ {
			cmd := exec.Command(os.Args[0], "-test.run=^TestNativeSetupBeforeConnect$")
			cmd.Env = append(os.Environ(), "ASHELL_TEST_NATIVE_GRANT="+strconv.Itoa(bits))
			if err := cmd.Run(); err != nil {
				t.Fatalf("native setup failed for grant %d", bits)
			}
		}
		return
	}
	bits, err := strconv.Atoi(arg)
	if err != nil || bits < 0 || bits > 19 {
		t.Fatal("invalid grant")
	}
	c, err := parseConnect([]byte(initial))
	if err != nil {
		t.Fatal(err)
	}
	root, err := os.MkdirTemp("", "ashell-rdp-")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(root)
	c.DrivePath = filepath.Join(root, "share")
	for _, name := range []string{"上传", "下载"} {
		if err := os.MkdirAll(filepath.Join(c.DrivePath, name), 0700); err != nil {
			t.Fatal(err)
		}
	}
	if validateDrive(c.DrivePath) != nil {
		t.Fatal("drive")
	}
	for _, key := range []string{"HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"} {
		t.Setenv(key, os.Getenv(key))
	}
	cache := t.TempDir()
	t.Setenv("ASHELL_RDP_SCRATCH", cache)
	input := c
	if bits >= 16 {
		input.Mapping = testGrant()
		if bits >= 18 {
			input.Mapping = createGrant()
		}
		if bits == 16 || bits == 18 {
			bits = 0
			input.DrivePath = ""
		} else {
			bits = 15 // both devices and all independent clipboard directions
		}
	}
	input.TextToRemote = bits&1 != 0
	input.TextFromRemote = bits&2 != 0
	input.TextClipboard = bits&3 != 0
	input.FileToRemote, input.FileFromRemote = bits&4 != 0, bits&8 != 0
	input.FileClipboard = bits&12 != 0
	if input.FileClipboard {
		input.FileVersion = 1
	}
	s := newSession(input)
	s.cancel()
	if code := runNative(s, &input); code != "" || input.Password != "" {
		t.Fatalf("native initialization failed %d %s", bits, code)
	}
	if entries, err := os.ReadDir(cache); err != nil || len(entries) != 0 {
		t.Fatal("helper cache not released")
	}
	if len(s.out) != 0 {
		t.Fatal("unexpected event before connect")
	}
}

func TestPrivateWinPRProfile(t *testing.T) {
	root := t.TempDir()
	for _, key := range []string{"HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"} {
		t.Setenv(key, filepath.Join(root, "untrusted-profile"))
	}
	for _, bad := range []string{"", ".", filepath.Join(root, "absent"), root + string(os.PathSeparator) + ".."} {
		if _, _, _, err := privateProfile(bad); err == nil {
			t.Fatal("accepted invalid scratch")
		}
	}
	home, config, licenses, err := privateProfile(root)
	if err != nil || filepath.Dir(home) != root || os.Getenv("USERPROFILE") != home ||
		config != filepath.Join(home, "AppData", "Roaming", "FreeRDP") || licenses != filepath.Join(config, "licenses") {
		t.Fatal("private profile setup")
	}
	for _, dir := range []string{home, config, licenses, os.Getenv("APPDATA"), os.Getenv("LOCALAPPDATA"),
		os.Getenv("HOME"), os.Getenv("XDG_CONFIG_HOME"), os.Getenv("XDG_CACHE_HOME")} {
		rel, err := filepath.Rel(home, dir)
		st, e := os.Lstat(dir)
		if err != nil || !filepath.IsLocal(rel) || e != nil || !st.IsDir() || !ordinary(st) {
			t.Fatal("profile escaped scratch")
		}
	}
	if _, err := os.Stat(filepath.Join(root, "untrusted-profile")); !os.IsNotExist(err) {
		t.Fatal("inherited profile touched")
	}
}
