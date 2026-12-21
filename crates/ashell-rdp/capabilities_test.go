package main

import (
	"encoding/json"
	"testing"
)

func TestSessionCapabilities(t *testing.T) {
	for _, state := range []capability{unknown, negotiating, allowed, denied} {
		c := capabilities{state, state, state}
		raw, err := json.Marshal(c.payload())
		var p payload
		if err != nil || json.Unmarshal(raw, &p) != nil || len(p) != 6 {
			t.Fatal("snapshot shape")
		}
		for _, k := range []string{"textClipboard", "fileTransfer", "dynamicResolution"} {
			var want any
			if k == "dynamicResolution" || state == allowed || state == denied {
				want = state == allowed
			}
			if v, ok := p[k]; !ok || v != want || p[k+"State"] != string(state) {
				t.Fatalf("unexpected %s for %s", k, state)
			}
		}
	}
}
