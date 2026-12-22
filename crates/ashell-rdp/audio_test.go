package main

import (
	"encoding/json"
	"testing"
)

type audioMock struct {
	volume int
	status int
}

func (d *audioMock) audioOutput(volume int) int {
	if volume >= 0 {
		d.volume = volume
	}
	return d.status
}

func TestAudioVolumeStrictPayload(t *testing.T) {
	for raw, want := range map[string]int{"": 100, "-1": 100, "101": 100, "0": 0, "43": 43} {
		if initialVolume(raw) != want {
			t.Fatal(raw)
		}
	}
	for _, raw := range []string{`{}`, `{"volume":-1}`, `{"volume":101}`, `{"volume":0.5}`,
		`{"volume":null}`, `{"volume":true}`, `{"volume":"1"}`, `{"volume":1,"extra":0}`, `{"volume":1,"volume":0}`} {
		if _, err := parseCommand([]byte(`{"type":"audioVolume","payload":` + raw + `}`)); err == nil {
			t.Fatal(raw)
		}
	}
}

func TestAudioLegacyStateHasOnlyTwoFields(t *testing.T) {
	s := newSession(connect{})
	defer s.cancel()
	s.audio = &audioPlayback{volume: 100, legacy: true}
	s.publishAudio(&audioMock{status: 1})
	var msg struct{ Payload payload }
	if len(s.out) != 1 || json.Unmarshal((<-s.out).event, &msg) != nil ||
		len(msg.Payload) != 2 || msg.Payload["available"] != true || msg.Payload["volume"] != float64(100) {
		t.Fatal("legacy audio state")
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
				Waiting   bool
			}
		}
		if len(s.out) != 1 || json.Unmarshal((<-s.out).event, &msg) != nil || msg.Type != "audioState" ||
			msg.Payload.Volume != volume || d.volume != volume || msg.Payload.Available != (d.status > 0) || msg.Payload.Waiting != (d.status == 0) {
			t.Fatal("audioState", volume)
		}
		s.publishAudio(d)
		if len(s.out) != 0 || s.ctx.Err() != nil {
			t.Fatal("duplicate state or aborted session")
		}
	}
	check(100)
	d.status = -1
	check(100)
	d.status = 1
	check(100)
	for _, volume := range []int{37, 0, 37, 100} {
		b, _ := json.Marshal(payload{"type": "audioVolume", "payload": payload{"volume": volume}})
		c, err := parseCommand(b)
		if err != nil || !s.apply(nil, c) {
			t.Fatal(volume)
		}
		check(volume)
	}
	d.status = 0
	check(100)
}
