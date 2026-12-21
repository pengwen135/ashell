package main

type capability string

const (
	unknown     capability = "unknown"
	negotiating capability = "negotiating"
	allowed     capability = "allowed"
	denied      capability = "denied"
)

type capabilities struct {
	drive, clip, display capability
}

func (c capability) confirmed() any {
	switch c {
	case allowed, denied:
		return c == allowed
	default:
		return nil
	}
}

func (c capabilities) payload() payload {
	return payload{
		"fileTransfer": c.drive.confirmed(), "fileTransferState": c.drive,
		"textClipboard": c.clip.confirmed(), "textClipboardState": c.clip,
		"dynamicResolution": c.display == allowed, "dynamicResolutionState": c.display,
	}
}
