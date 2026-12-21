export type ChannelState = "unknown" | "negotiating" | "allowed" | "denied"
const channels = ["fileTransfer", "textClipboard", "dynamicResolution"] as const
type Channels = Record<typeof channels[number], ChannelState>

export function initialChannels(): Channels {
  return { fileTransfer: "unknown", textClipboard: "unknown", dynamicResolution: "unknown" }
}

// HTTP describes the installation. Only session events can confirm the peer.
export function mergeChannels(previous: Channels, payload: Record<string, unknown>): Channels {
  const next = { ...previous }
  for (const key of channels) {
    const state = payload[key + "State"]
    const value = payload[key]
    if (state === undefined && value === undefined) continue
    const display = key === "dynamicResolution"
    if (state === undefined) {
      // Older DISP booleans only described current usability.
      next[key] = value === true ? "allowed" : value === false && !display ? "denied" : "unknown"
    } else if (state === "allowed" || state === "denied" || state === "negotiating" || state === "unknown") {
      const expected = display || state === "allowed" || state === "denied" ? state === "allowed" : null
      next[key] = value === undefined || value === expected ? state : "unknown"
    } else next[key] = "unknown"
  }
  return next
}
