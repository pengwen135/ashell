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

const perfFields = ["drawMs", "queueMs", "merged", "rttMs"] as const
type Perf = Partial<Record<typeof perfFields[number], number>>
export function nativePerf(value: unknown) {
  const result: Perf = {}
  if (value && typeof value === "object" && !Array.isArray(value)) {
    for (const key of perfFields) {
      const n = (value as Record<string, unknown>)[key]
      if (typeof n === "number" && Number.isFinite(n) && n >= 0) result[key] = n
    }
  }
  return result
}

function samples() {
  const values: number[] = []
  let count = 0
  return {
    add(ms: number) {
      if (Number.isFinite(ms) && ms >= 0) values[count++ % 512] = ms
    },
    snapshot() {
      const sorted = values.slice().sort((a, b) => a - b)
      return { count, samples: sorted.length, p95Ms: sorted[Math.ceil(sorted.length * .95) - 1] }
    },
  }
}
export type Cover = "panel" | "overlay" | "hidden" | "clipped" | "clear"
export function presentationStats() {
  const input = samples(), userDispatch = samples(), canvas = samples()
  const moveWait = samples(), moveDispatch = samples()
  let perf: Perf = {}
  let cover: Cover = "clear", lastCover: Cover = "clear", recoveries = 0
  let recoveredFrom: Cover | undefined
  let recoveredBy: "native" | "canvas" | undefined
  let pending = false
  return {
    input(ms: number, trusted = false) {
      input.add(ms)
      if (trusted) userDispatch.add(ms)
    },
    canvas: canvas.add,
    move(wait: number, dispatch: number) {
      moveWait.add(wait)
      moveDispatch.add(dispatch)
    },
    native(value: unknown) { perf = nativePerf(value) },
    cover(next: Cover) {
      if (next === cover) return
      cover = next
      if (next !== "clear" && next !== "clipped") { lastCover = next; pending = true }
    },
    presented(path: "native" | "canvas") {
      if (pending && (cover === "clear" || cover === "clipped")) {
        pending = false
        recoveredFrom = lastCover
        recoveredBy = path
        recoveries++
      }
    },
    snapshot(fps?: number) {
      const { rttMs, ...native } = perf
      return {
        local: { input: input.snapshot(), userDispatch: userDispatch.snapshot(), canvas: canvas.snapshot(), native,
          moveWait: moveWait.snapshot(), moveDispatch: moveDispatch.snapshot(),
          fps: typeof fps === "number" && Number.isFinite(fps) && fps >= 0 ? fps : undefined },
        remote: { rttMs },
        visibility: { cover, lastCover, recoveries, recoveredFrom, recoveredBy },
      }
    },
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
