package main

import (
	"encoding/json"
	"testing"
)

type audioMock struct {
	volume    int
	available bool
}

func (d *audioMock) audioOutput(volume int) bool {
	if volume >= 0 {
		d.volume = volume
	}
	return d.available
}

func TestAudioVolumeStrictPayload(t *testing.T) {
	for _, raw := range []string{`{}`, `{"volume":-1}`, `{"volume":101}`, `{"volume":0.5}`,
		`{"volume":null}`, `{"volume":true}`, `{"volume":"1"}`, `{"volume":1,"extra":0}`, `{"volume":1,"volume":0}`} {
		if _, err := parseCommand([]byte(`{"type":"audioVolume","payload":` + raw + `}`)); err == nil {
			t.Fatal(raw)
		}
	}
}

func TestAudioSessionMuteAndUnavailable(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	if s.audio != nil {
		t.Fatal("headless playback")
	}
	s.audio = &audioPlayback{volume: 100}
	d := new(audioMock)
	check := func(volume int) {
		t.Helper()
		s.publishAudio(d)
		var msg struct {
			Type    string
			Payload struct {
				Volume    int
				Available bool
			}
		}
		if len(s.out) != 1 || json.Unmarshal((<-s.out).event, &msg) != nil || msg.Type != "audioState" ||
			msg.Payload.Volume != volume || d.volume != volume || msg.Payload.Available != d.available {
			t.Fatal("audioState", volume)
		}
		s.publishAudio(d)
		if len(s.out) != 0 || s.ctx.Err() != nil {
			t.Fatal("duplicate state or aborted session")
		}
	}
	check(100)
	d.available = true
	check(100)
	for _, volume := range []int{37, 0, 37, 100} {
		b, _ := json.Marshal(payload{"type": "audioVolume", "payload": payload{"volume": volume}})
		c, err := parseCommand(b)
		if err != nil || !s.apply(nil, c) {
			t.Fatal(volume)
		}
		check(volume)
	}
	d.available = false
	check(100)
}
