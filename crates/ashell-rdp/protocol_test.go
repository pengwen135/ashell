package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

const initial = `{"type":"connect","payload":{"host":"host.invalid","port":3389,"username":"domain\\用户","domain":"","password":"test-secret","width":1280,"height":720,"textClipboard":false,"fileClipboard":false}}`

func TestConnect(t *testing.T) {
	c, err := parseConnect([]byte(initial))
	if err != nil || c.Host != "host.invalid" || c.Domain != "domain" || c.Username != "用户" || c.TextClipboard || c.FileClipboard || c.DrivePath != "" {
		t.Fatal("connect")
	}
	for _, pair := range [][2]string{
		{"3389", "0"}, {"3389", "65536"}, {"720", "8193"}, {`"domain":""`, `"domain":"other"`},
		{"test-secret", ""}, {"test-secret", `a\u0000b`}, {"test-secret", strings.Repeat("x", 4097)},
		{"false", "null"}, {"false", "1"}, {"false", `false,"token":"no"`},
		{"false", `false,"textClipboard":true`}, {"host.invalid", "name/dir"}, {"host.invalid", "a:3389"},
	} {
		if _, err := parseConnect([]byte(strings.Replace(initial, pair[0], pair[1], 1))); err == nil {
			t.Errorf("accepted invalid %s", pair[0])
		}
	}
	if _, err := parseConnect([]byte(initial + " {}")); err == nil {
		t.Fatal("trailing object")
	}
}
func TestFraming(t *testing.T) {
	var b bytes.Buffer
	if writePacket(&b, jsonKind, []byte(initial)) != nil {
		t.Fatal("write")
	}
	wire := b.Bytes()
	if int(binary.LittleEndian.Uint32(wire)) != len(initial)+1 || wire[4] != 1 {
		t.Fatal("header")
	}
	got, err := packet(&b)
	if err != nil || string(got) != initial {
		t.Fatal("read")
	}
	for _, wire := range [][]byte{{0}, {0, 0, 0, 0, 1}, {0xff, 0xff, 0xff, 0xff, 1}, {3, 0, 0, 0, 2, 0, 0},
		{3, 0, 0, 0, 1, '{'}, {3, 0, 0, 0, 1, 255, 255}} {
		if _, e := packet(bytes.NewReader(wire)); e == nil {
			t.Error("invalid packet accepted")
		}
	}
}
func TestCommandValidation(t *testing.T) {
	tests := []struct {
		kind, p string
		ok      bool
	}{
		{"key", `{"scanCode":29,"extended":false,"down":true}`, true},
		{"key", `{"scanCode":29,"extended":false}`, false},
		{"key", `{"scanCode":256,"extended":false,"down":true}`, false},
		{"ack", `{"seq":1}`, true}, {"ack", `{"seq":-1}`, false}, {"ack", `{"seq":0}`, false},
		{"mouse", `{"x":2,"y":1,"flags":36864}`, true}, {"mouse", `{"x":0,"y":1,"flags":65535}`, false},
		{"mouse", `{"x":-1,"y":0,"flags":2048}`, false}, {"resize", `{"width":8192,"height":8192}`, false},
		{"certificateDecision", `{"accept":true,"remember":false}`, true}, {"refresh", "{}", true},
		{"releaseAll", "{}", true}, {"disconnect", "{}", true}, {"text", `{"text":"测试🌸"}`, true},
		{"clipboard", `{"text":"a\u0000"}`, false}, {"clipboard", `{"text":"a","path":"b"}`, false},
		{"textPublish", `{"id":4294967295,"text":"a"}`, true},
		{"textPublish", `{"id":0,"text":"a"}`, false},
		{"textPublish", `{"id":4294967296,"text":"a"}`, false},
		{"textPublish", `{"id":1,"text":"a\u0000"}`, false},
		{"textPublish", `{"id":1,"text":"a","confirm":true}`, false},
		{"textPublish", `{"id":1,"text":""}`, false},
		{"connect", "{}", false}, {"refresh", "null", false}, {"refresh", `{"foo":1}`, false},
	}
	for _, v := range tests {
		_, err := parseCommand([]byte(`{"type":"` + v.kind + `","payload":` + v.p + `}`))
		if (err == nil) != v.ok {
			t.Errorf("%s %s", v.kind, v.p)
		}
	}
}
func TestInvalidStartNeverConnectsOrLeaks(t *testing.T) {
	for _, msg := range []string{strings.Replace(initial, "3389", "0", 1), strings.Replace(initial, `"fileClipboard":false`, `"fileClipboard":true`, 1), strings.Replace(initial, `"port":`, `"drivePath":"..","port":`, 1)} {
		var in, out bytes.Buffer
		writePacket(&in, 1, []byte(msg))
		status := serve(&in, &out, func(*session, *connect) string { t.Fatal("connected"); return "" })
		if status == 0 || strings.Contains(out.String(), "test-secret") {
			t.Fatal("status or secret")
		}
		for _, want := range []string{"error", "closed"} {
			raw, e := packet(&out)
			typ, _, parseErr := envelope(raw)
			if e != nil || parseErr != nil || typ != want {
				t.Fatalf("want %s got %s", want, typ)
			}
		}
	}
}
func TestCancel(t *testing.T) {
	for _, msg := range []string{"", `{"type":"disconnect","payload":{}}`, "{}"} {
		var in, out bytes.Buffer
		writePacket(&in, 1, []byte(initial))
		if msg != "" {
			writePacket(&in, 1, []byte(msg))
		}
		code := serve(&in, &out, func(s *session, c *connect) string {
			select {
			case <-s.ctx.Done():
			case <-time.After(time.Second):
				t.Fatal("no cancel")
			}
			return ""
		})
		if (code != 0) != (msg == "{}") {
			t.Fatalf("cancel %d", code)
		}
		if _, err := io.ReadAll(&out); err != nil {
			t.Fatal(err)
		}
	}
}
func TestDedicatedDrive(t *testing.T) {
	root, err := os.MkdirTemp("", "ashell-rdp-")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(root)
	dir := filepath.Join(root, "share")
	for _, name := range []string{"上传", "下载"} {
		if err := os.MkdirAll(filepath.Join(dir, name), 0700); err != nil {
			t.Fatal(err)
		}
	}
	if validateDrive(dir) != nil {
		t.Fatal("session share rejected")
	}
	path, _ := json.Marshal(dir)
	config, err := parseConnect([]byte(strings.Replace(initial, `"port":`, `"drivePath":`+string(path)+`,"port":`, 1)))
	if err != nil || config.DrivePath != dir {
		t.Fatal("drivePath")
	}
	for _, bad := range []string{".", os.TempDir(), root, filepath.Join(dir, "上传"), dir + string(os.PathSeparator) + ".."} {
		if validateDrive(bad) == nil {
			t.Fatal("accepted unauthorized directory")
		}
	}
	if err := os.Mkdir(filepath.Join(dir, "private"), 0700); err != nil {
		t.Fatal(err)
	}
	if validateDrive(dir) == nil {
		t.Fatal("exposed another directory")
	}
	if err := os.Remove(filepath.Join(dir, "private")); err != nil {
		t.Fatal(err)
	}
	outside := filepath.Join(root, "private")
	if err := os.WriteFile(outside, []byte("private"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.Link(outside, filepath.Join(dir, "上传", "link")); err != nil {
		t.Fatal(err)
	}
	if validateDrive(dir) == nil {
		t.Fatal("accepted hard link")
	}
}

func TestClipboardDirections(t *testing.T) {
	for _, tc := range []struct {
		fields          string
		valid, to, from bool
	}{
		{"false", true, false, false},
		{"true", true, true, true},
		{`true,"textToRemote":true,"textFromRemote":false`, true, true, false},
		{`true,"textToRemote":false,"textFromRemote":true`, true, false, true},
		{`true,"textToRemote":true,"textFromRemote":true`, true, true, true},
		{`false,"textToRemote":false,"textFromRemote":false`, true, false, false},
		{`true,"textToRemote":false,"textFromRemote":false`, false, false, false},
		{`false,"textToRemote":true,"textFromRemote":false`, false, false, false},
		{`true,"textToRemote":true`, false, false, false},
		{`true,"textFromRemote":true,"textToRemote":null`, false, false, false},
		{`true,"textFromRemote":true,"textFromRemote":false,"textToRemote":true`, false, false, false},
	} {
		c, err := parseConnect([]byte(strings.Replace(initial, "false", tc.fields, 1)))
		if (err == nil) != tc.valid || c.TextToRemote != tc.to || c.TextFromRemote != tc.from {
			t.Fatalf("invalid grant %s", tc.fields)
		}
		if !tc.valid {
			continue
		}
		s := newSession(c)
		s.screen.enabled = true
		d := &recordedInput{}
		s.apply(d, command{Type: "clipboard", Text: "out"})
		s.remoteClipboard(clipboardBytes("in"))
		if (len(d.clip) > 0) != tc.to || (len(s.out) > 0) != tc.from {
			t.Fatal(tc.fields)
		}
		before := len(s.out)
		s.cancel()
		s.apply(d, command{Type: "clipboard", Text: "revoked"})
		s.remoteClipboard(clipboardBytes("revoked"))
		if bytes.Equal(d.clip, clipboardBytes("revoked")) || len(s.out) != before {
			t.Fatal("post-cancel clipboard")
		}
	}
}
