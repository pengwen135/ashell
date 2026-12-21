//go:build (darwin || linux) && cgo && !ios && !android && (amd64 || arm64)

package main

import (
	"encoding/hex"
	"os"
	"strconv"
	"strings"
)

func driveSocket() (int, string) {
	const key = "ASHELL_RDP_DRIVE_CLOSE"
	value := os.Getenv(key)
	if value == "" {
		return -1, ""
	}
	_ = os.Unsetenv(key)
	fields := strings.Split(value, ":")
	if len(fields) != 3 || fields[0] != "1" || len(fields[2]) != 32 {
		return -1, ""
	}
	fd, err := strconv.ParseUint(fields[1], 10, 31)
	if err != nil || fd < 3 || strconv.FormatUint(fd, 10) != fields[1] {
		return -1, ""
	}
	if _, err = hex.DecodeString(fields[2]); err != nil {
		return -1, ""
	}
	return int(fd), fields[2]
}
