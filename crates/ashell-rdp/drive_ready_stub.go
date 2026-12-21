//go:build (!darwin && !linux) || !cgo || ios || android || (!amd64 && !arm64)

package main

func inheritedDrive(string) *driveObserver { return nil }
