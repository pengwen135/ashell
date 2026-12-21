//go:build !cgo || !windows || (!amd64 && !arm64)

package main

const sharedSupported = false

func openShared(command) (*surface, error) { return nil, invalid }
