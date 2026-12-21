package main

import "io"

func serve(r io.Reader, w io.Writer, run func(*session, *connect) string) int {
	data, err := packet(r)
	if err == io.EOF {
		return 0
	}
	c, parseErr := parseConnect(data)
	clear(data)
	s := newSession(c)
	go s.writeLoop(w)
	defer s.finish()
	switch {
	case parseErr == legacyFileClipboard:
		s.report("RDP_FILE_CLIPBOARD_UNAVAILABLE")
		return 2
	case err != nil || parseErr != nil:
		s.report("RDP_INVALID_IPC")
		return 2
	case validateDrive(c.DrivePath) != nil:
		s.report("RDP_DRIVE_DENIED")
		return 2
	}
	go s.readLoop(r)
	if code := run(s, &c); code != "" {
		s.report(code)
		return 1
	}
	if s.badInput.Load() {
		return 2
	}
	return 0
}
