// These are observations of the current view's transport, never an RDP
// server health check. Legacy guests can observe only their local relay.
export type ControlLink = "socketConnecting" | "socketOpen" | "socketClosed" | "relayWaiting" | "relayReceived" | "relayClosed"

export function nativeReason(value: unknown) {
  switch (value) {
    case "handover": return
    case "shared_mapping": return "sharedMapping"
    case "shared_transport": return "sharedTransport"
    case "shared_metadata":
    case "shared_invalid": return "sharedInvalid"
    case "shared_epoch":
    case "shared_base":
    case "shared_sequence": return "sharedSequence"
    case "native_busy": return "nativeBusy"
    case "device_unavailable": return "nativeDevice"
    case "device_lost": return "nativeLost"
    case "composition":
    case "unix_surface":
    case "present": return "nativePresent"
    case "cursor_present": return "nativeCursorFailed"
    case "window_hidden": return "nativeHidden"
    case "unix_geometry":
    case "events": return "nativeWindowFailed"
    case "unix_detach": return "nativeDetached"
    case "timeout": return "nativeTimeout"
    default: return "nativeFailed"
  }
}

export function capabilityReason(value: unknown) {
  switch (value) {
    case "RDP_RUNTIME_UNAVAILABLE": return "runtimeUnavailable"
    case "RDP_DISABLED":
    case "forbidden: RDP_DISABLED": return "serviceDisabled"
    case "RDP_HELPER_UNAVAILABLE":
    case "RDP_HELPER_UNAVAILABLE: ashell-rdp is not installed or executable": return "helperMissing"
    default: return "unavailable"
  }
}

// Start at the first successful presentation. A throttled tab can miss
// several ticks. Discard its old window instead of publishing a stale rate.
export function presentationRate(now = () => performance.now()) {
  let start: number | undefined
  let frames = 0
  let value: number | undefined
  function reset() {
    start = value = undefined
    frames = 0
  }
  function stale(time = now()) {
    return start !== undefined && (time < start || time - start > 3000)
  }
  function advance(frame: boolean) {
    const time = now()
    if (stale(time)) {
      reset()
      start = time
    }
    if (frame) {
      start ??= time
      frames++
    } else if (start !== undefined && time - start >= 1000) {
      value = Math.round(frames * 10000 / (time - start)) / 10
      start = time
      frames = 0
    }
    return value
  }
  return { reset, stale, frame: () => advance(true), sample: () => advance(false) }
}
