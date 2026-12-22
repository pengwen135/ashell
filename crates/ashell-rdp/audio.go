package main

import "encoding/json"

type audioPlayback struct {
	volume, applied int
	available, sent bool
}

type audioDevice interface {
	audioOutput(volume int) bool
}

// The pump coalesces slider changes. Never stall input or abort a session
// because the parent has not drained an advisory state update.
func (s *session) publishAudio(device audioDevice) {
	a := s.audio
	volume := -1
	if !a.sent || a.applied != a.volume {
		volume = a.volume
	}
	available := device.audioOutput(volume)
	if (a.sent && a.available == available && a.applied == a.volume) || len(s.out)+2 >= cap(s.out) {
		return
	}
	b, err := json.Marshal(payload{"type": "audioState", "payload": payload{"volume": a.volume, "available": available}})
	if err != nil {
		return
	}
	select {
	case s.out <- output{event: b}:
		a.sent, a.available, a.applied = true, available, a.volume
	default:
	}
}
