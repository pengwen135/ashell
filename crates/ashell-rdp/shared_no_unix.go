//go:build !cgo || (!linux && !darwin) || (!amd64 && !arm64) || android || ios

package main

const unixFrames = false

func inheritedFrames() frameChannel { return nil }
