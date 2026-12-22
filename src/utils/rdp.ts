import type { Host, HostProtocol, RdpProfile } from "../types"

export function hostProtocol(value: unknown): HostProtocol | undefined {
  if (value == null) return "ssh"
  if (value === "ssh" || value === "telnet" || value === "serial" || value === "rdp") return value
}

export function defaultProfile(): RdpProfile {
  return { domain: "", width: 1280, height: 720, scale: "fit", dynamic_resolution: true }
}

export const sharingKeys = ["toRemote", "fromRemote", "fileToRemote", "fileFromRemote"] as const
export type SharingPreferences = Record<typeof sharingKeys[number], boolean>
export function sharingDefaults(enabled = true): SharingPreferences {
  return { toRemote: enabled, fromRemote: enabled, fileToRemote: enabled, fileFromRemote: enabled }
}

// Keep opt-in separate from legacy sharing flags (which can default to true).
export function desktopPreferences(key?: string) {
  const automatic = sharingDefaults(false)
  let audible = 100, muted = false, decided = false
  if (key) {
    try {
      const saved = JSON.parse(localStorage.getItem(key + ".boundary.v1") ?? "null")
      decided = sharingKeys.every(k => typeof saved?.[k] === "boolean")
      if (decided) for (const k of sharingKeys) automatic[k] = saved[k]
    } catch { /* Missing or unreadable consent always means manual. */ }
    try {
      const audio = JSON.parse(localStorage.getItem(key + ".audio.v1") ?? "null")
      if (Number.isInteger(audio?.audible) && audio.audible > 0 && audio.audible <= 100 && typeof audio.muted === "boolean") {
        audible = audio.audible
        muted = audio.muted
      }
    } catch { /* Keep defaults. */ }
  }
  return { automatic, audible, muted, decided }
}
export function saveDesktopPreference(key: string | undefined, field: "audio" | "boundary",
  value: SharingPreferences | { audible: number; muted: boolean }) {
  if (!key) return false
  try {
    localStorage.setItem(key + "." + field + ".v1", JSON.stringify(value))
    return true
  } catch { return false }
}

export function expectedHost(host: Host) {
  const { addr, port, username } = host
  return { addr, port, username, domain: host.rdp_profile?.domain ?? "" }
}
export function sameHost(a: Host, b: Host) {
  return a.id === b.id && a.protocol === "rdp" && b.protocol === "rdp" &&
    JSON.stringify(expectedHost(a)) === JSON.stringify(expectedHost(b))
}

// localStorage is already origin-scoped. Do not put server or account names in keys.
export async function preferenceKey(host: Host) {
  if (host.protocol !== "rdp" || !host.id || !host.addr || !host.port || !host.username) return
  const identity = JSON.stringify([host.id, host.addr, host.port, host.username, host.rdp_profile?.domain ?? ""])
  try {
    const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(identity))
    return "ashell.rdp.sharing.v1." + Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2, "0")).join("")
  } catch { return }
}
// A failed write must not silently restore an older sharing grant on reconnect.
const failedWrites = new Set<string>()
export function readPreferences(key?: string) {
  if (!key || failedWrites.has(key)) return sharingDefaults(false)
  try {
    const raw = localStorage.getItem(key)
    if (raw === null) return sharingDefaults()
    const values = JSON.parse(raw)
    const result = sharingDefaults(false)
    for (const k of sharingKeys) result[k] = values?.[k] === true
    return result
  } catch { return sharingDefaults(false) }
}
export function savePreferences(key: string | undefined, changes: Partial<SharingPreferences>) {
  if (!key) return false
  const values = readPreferences(key)
  for (const k of sharingKeys) if (typeof changes[k] === "boolean") values[k] = changes[k]
  try {
    localStorage.setItem(key, JSON.stringify(values))
    if (sharingKeys.some(k => changes[k] === false)) {
      const { automatic } = desktopPreferences(key)
      if (sharingKeys.some(k => changes[k] === false && automatic[k])) {
        for (const k of sharingKeys) if (changes[k] === false) automatic[k] = false
        if (!saveDesktopPreference(key, "boundary", automatic)) return false
      }
    }
    failedWrites.delete(key)
    return true
  } catch {
    failedWrites.add(key)
    return false
  }
}

export function parseAccount(value: string, domain: string) {
  const parts = value.trim().split("\\")
  const username = parts.pop()!.trim()
  domain = domain.trim()
  if (!username || parts.length > 1 || /[\\@/]/.test(domain)) return
  if (parts.length) {
    const prefix = parts[0]!.trim()
    if (!prefix || /[@/]/.test(prefix) || (domain && prefix.toLowerCase() !== domain.toLowerCase())) return
    domain = prefix
  }
  if (username.includes("@")) {
    if (!/^[^@]+@[^@]+$/.test(username) || (domain && domain.toLowerCase() !== username.split("@")[1]!.toLowerCase())) return
    domain = ""
  }
  return { username, domain }
}

export function validSize(w: number, h: number) {
  return [w, h].every(n => Number.isInteger(n) && n >= 200 && n <= 8192) && w * h <= 16_777_216
}

type DisplaySize = Pick<RdpProfile, "width" | "height" | "scale">
function displayConfig({ width, height, scale, dynamic_resolution }: RdpProfile) {
  return JSON.stringify([width, height, scale, dynamic_resolution])
}
export function readDisplay(key: string | undefined, profile: RdpProfile): DisplaySize | undefined {
  if (!key) return
  try {
    const saved = JSON.parse(localStorage.getItem(key + ".display.v1") ?? "null")
    if (saved?.config !== displayConfig(profile) || !validSize(saved.width, saved.height) ||
        (saved.scale !== "fit" && saved.scale !== "original")) return
    const { width, height } = profile.dynamic_resolution ? saved : profile
    return { width, height, scale: saved.scale }
  } catch { return }
}
export function saveDisplay(key: string | undefined, profile: RdpProfile, { width, height, scale }: DisplaySize) {
  if (!key || !validSize(width, height) || (scale !== "fit" && scale !== "original")) return false
  try {
    localStorage.setItem(key + ".display.v1", JSON.stringify({ config: displayConfig(profile), width, height, scale }))
    return true
  } catch { return false }
}

type ImeBox = Pick<DOMRect, "left" | "top" | "width" | "height">
// The textarea sits outside the scrolling viewport, in its own CSS pixel space.
export function imePosition(anchor: { x: number; y: number }, picture: ImeBox, viewport: ImeBox) {
  const left = picture.left - viewport.left, top = picture.top - viewport.top
  const x0 = Math.max(0, left), y0 = Math.max(0, top)
  const x1 = Math.min(viewport.width, left + picture.width) - 1
  const y1 = Math.min(viewport.height, top + picture.height) - 1
  if (x1 < x0 || y1 < y0) return
  return {
    x: Math.max(x0, Math.min(x1, left + anchor.x * picture.width)),
    y: Math.max(y0, Math.min(y1, top + anchor.y * picture.height)),
  }
}

export function position(rect: Pick<DOMRect, "left" | "top" | "width" | "height">,
  width: number, height: number, x: number, y: number, dragging: boolean) {
  if (!rect.width || !rect.height) return
  x = Math.floor((x - rect.left) * width / rect.width)
  y = Math.floor((y - rect.top) * height / rect.height)
  if (!dragging && (x < 0 || y < 0 || x >= width || y >= height)) return
  return { x: Math.max(0, Math.min(width - 1, x)), y: Math.max(0, Math.min(height - 1, y)) }
}

const codes = new Map<string, number>()
function row(start: number, keys: string) {
  keys.split(" ").forEach((key, index) => codes.set(key, start + index))
}
row(1, "Escape Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7 Digit8 Digit9 Digit0 Minus Equal Backspace Tab")
row(16, "KeyQ KeyW KeyE KeyR KeyT KeyY KeyU KeyI KeyO KeyP BracketLeft BracketRight Enter ControlLeft")
row(30, "KeyA KeyS KeyD KeyF KeyG KeyH KeyJ KeyK KeyL Semicolon Quote Backquote ShiftLeft Backslash")
row(44, "KeyZ KeyX KeyC KeyV KeyB KeyN KeyM Comma Period Slash ShiftRight NumpadMultiply AltLeft Space CapsLock")
row(59, "F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 NumLock ScrollLock Numpad7 Numpad8 Numpad9 NumpadSubtract Numpad4 Numpad5 Numpad6 NumpadAdd Numpad1 Numpad2 Numpad3 Numpad0 NumpadDecimal")
row(86, "IntlBackslash F11 F12")
row(0x11c, "NumpadEnter ControlRight")
row(0x135, "NumpadDivide")
row(0x138, "AltRight")
row(0x147, "Home ArrowUp PageUp")
row(0x14b, "ArrowLeft")
row(0x14d, "ArrowRight")
row(0x14f, "End ArrowDown PageDown Insert Delete")
row(0x15b, "MetaLeft MetaRight ContextMenu")
export function scan(code: string, down: boolean) {
  const value = codes.get(code)
  if (value) return { scanCode: value & 255, extended: value > 255, down }
}

export function rdpStreamUrl(base: string, origin?: string) {
  const url = new URL("/api/rdp/stream", base)
  if (url.username || url.password || (origin !== undefined
    ? url.protocol !== "wss:" || "https://" + url.host !== origin
    : !["127.0.0.1", "[::1]", "localhost"].includes(url.hostname) || !["ws:", "wss:"].includes(url.protocol)))
    throw Error("HTTPS / WSS")
  return url.href
}

export function rdpEnvelope(sid: string, viewId: string, requestId: number, type: string, payload: object, generation = 1) {
  return JSON.stringify({ version: 1, type, sid, viewId, generation, requestId, payload })
}

export function attachTicket(ticket: string, viewId: string) {
  if (!ticket || !viewId) throw Error("attach")
  return JSON.stringify({ type: "attach", ticket, viewId })
}

export function readEvent(raw: string, sid: string, viewId: string, generation = 1) {
  const event = JSON.parse(raw)
  if (event.version !== 1 || event.sid !== sid || event.viewId !== viewId || !Number.isSafeInteger(event.generation) ||
      event.generation !== (event.type === "ownership" ? generation + 1 : generation) ||
      (typeof event.requestId !== "string" && !Number.isSafeInteger(event.requestId)) || typeof event.type !== "string") throw Error("envelope")
  if (!event.payload || typeof event.payload !== "object" || Array.isArray(event.payload)) {
    // Only the current owner can clear a hidden pointer with a malformed snapshot.
    if (event.type !== "cursor") throw Error("envelope")
    event.payload = {}
  }
  return event
}

export function validPaste(text: string) {
  return !!text && text.length <= 131072 && !text.includes("\0") &&
    new TextEncoder().encode(text).length <= 131072
}

export function sharingRequest(directional: boolean, drive: boolean, textToRemote: boolean, textFromRemote: boolean,
  files?: { toRemote: boolean; fromRemote: boolean }) {
  const fileClipboardToRemote = files?.toRemote === true, fileClipboardFromRemote = files?.fromRemote === true
  const fileClipboard = fileClipboardToRemote || fileClipboardFromRemote
  return {
    drive, fileClipboard, textClipboard: textToRemote || textFromRemote,
    ...(fileClipboard ? { fileClipboardToRemote, fileClipboardFromRemote } : {}),
    ...(directional ? { textToRemote, textFromRemote } : {}),
  }
}

// A legacy aggregate bit cannot grant a new window either direction.
// Home also intersects a returned grant with the user's original choices.
export function textGrant(payload: Record<string, unknown>, directional: boolean,
  guest: boolean, priorTo: boolean, priorFrom: boolean) {
  const enabled = payload.textClipboard === true
  const explicit = directional && typeof payload.textToRemote === "boolean" &&
    typeof payload.textFromRemote === "boolean"
  const legacyHome = !guest && !directional && payload.textToRemote === undefined && payload.textFromRemote === undefined
  return {
    to: enabled && (guest || priorTo) && (legacyHome || (explicit && payload.textToRemote === true)),
    from: enabled && (guest || priorFrom) && (legacyHome || (explicit && payload.textFromRemote === true)),
  }
}
