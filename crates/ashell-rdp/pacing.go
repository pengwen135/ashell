package main

import "time"

type graphics struct {
	codec, decoder, reason string
	rtt, bandwidth         uint32
	measured, texture      bool
	caps, pictures         uint32
	adapter                uint64
	subresource            uint32
}

type pacing struct {
	mode                      string
	target                    int
	next, interaction, adjust time.Time
	last, previous            time.Time
	cost                      time.Duration
	blocked                   bool
	current, reported         graphics
	reportedMode              string
	reportedTarget            int
	reportAfter               time.Time
}

func validMode(mode string) bool {
	return mode == "auto" || mode == "30" || mode == "60"
}

func (p *pacing) input(now time.Time) {
	if !now.Before(p.interaction) {
		p.adjust = time.Time{}
	}
	p.interaction = now.Add(350 * time.Millisecond)
}

func (p *pacing) rate(now time.Time) int {
	if p.mode == "30" {
		return 30
	}
	if p.mode == "60" {
		return 60
	}
	if !p.adjust.IsZero() && now.Before(p.adjust) {
		return p.target
	}
	p.adjust = now.Add(250 * time.Millisecond)
	limit := 60
	if !now.Before(p.interaction) && (p.last.IsZero() || now.Sub(p.last) > 100*time.Millisecond) {
		limit = 30
	}
	if p.blocked || p.cost > 24*time.Millisecond || p.current.rtt > 150 ||
		(p.current.bandwidth != 0 && p.current.bandwidth < 4000) {
		limit = 30
	}
	if p.cost > 45*time.Millisecond || p.current.rtt > 350 {
		limit = 20
	}
	p.blocked = false
	return limit
}

func (p *pacing) due(now time.Time, d *desktop) bool {
	if rate := p.rate(now); rate != p.target {
		p.target = rate
		if !p.last.IsZero() {
			p.next = p.last.Add((time.Second + time.Duration(rate-1)) / time.Duration(rate))
		}
	}
	if !d.painted || now.Before(p.next) {
		return false
	}
	if !d.canCapture() {
		p.blocked = true
		return false
	}
	return true
}

func (p *pacing) published(now time.Time) {
	p.previous, p.last = p.last, now
	p.next = now.Add((time.Second + time.Duration(p.target-1)) / time.Duration(p.target))
}

func (p *pacing) receipt(now time.Time, ahead bool) {
	start := p.last
	if ahead {
		start = p.previous
	}
	if !start.IsZero() {
		elapsed := now.Sub(start)
		p.cost = (3*p.cost + elapsed) / 4
	}
}

func (p *pacing) wait(now time.Time, d *desktop) int {
	if !d.canCapture() {
		return 8
	}
	return min(8, max(1, int((p.next.Sub(now)+time.Millisecond-1)/time.Millisecond)))
}

func (s *session) frameState(now time.Time) bool {
	p := &s.screen.pace
	g := p.current
	if p.mode == "" || len(s.out)+3 >= cap(s.out) ||
		(p.reportedMode == p.mode && (now.Before(p.reportAfter) ||
			(p.reported == g && p.reportedTarget == p.target))) {
		return true
	}
	state := payload{"mode": p.mode, "targetFps": p.target, "sharedTexture": g.texture}
	if g.codec != "" {
		state["codec"] = g.codec
	}
	if g.decoder != "" {
		state["decoder"] = g.decoder
	}
	if g.reason != "" {
		state["fallbackReason"] = g.reason
	}
	if g.measured {
		state["rttMs"] = g.rtt
	}
	state["capsVersion"], state["hardwarePictures"] = g.caps, g.pictures
	if g.adapter != 0 && g.decoder == "hardware" {
		state["decodeLuid"], state["firstSubresource"] = g.adapter, g.subresource
	}
	p.reported, p.reportedMode, p.reportedTarget = g, p.mode, p.target
	p.reportAfter = now.Add(250 * time.Millisecond)
	return s.emit("frameState", state)
}
