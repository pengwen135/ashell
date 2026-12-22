package main

import (
	"encoding/json"
	"strconv"
)

func initialVolume(raw string) int {
	v, err := strconv.Atoi(raw)
	if err != nil || v < 0 || v > 100 || strconv.Itoa(v) != raw {
		return 100
	}
	return v
}

type audioPlayback struct {
	volume, applied int
	available, sent bool
	waiting, legacy bool
}

type audioDevice interface {
	audioOutput(volume int) int
}

// The pump coalesces slider changes. Never stall input or abort a session
// because the parent has not drained an advisory state update.
func (s *session) publishAudio(device audioDevice) {
	a := s.audio
	volume := -1
	if !a.sent || a.applied != a.volume {
		volume = a.volume
	}
	status := device.audioOutput(volume)
	available, waiting := status > 0, status == 0
	if (a.sent && a.available == available && a.waiting == waiting && a.applied == a.volume) || len(s.out)+2 >= cap(s.out) {
		return
	}
	state := payload{"volume": a.volume, "available": available}
	if !a.legacy {
		state["waiting"] = waiting
	}
	b, err := json.Marshal(payload{"type": "audioState", "payload": state})
	if err != nil {
		return
	}
	select {
	case s.out <- output{event: b}:
		a.sent, a.available, a.applied, a.waiting = true, available, a.volume, waiting
	default:
	}
}
