import type { HostProtocol, RdpProfile } from "../types"

export function hostProtocol(value: unknown): HostProtocol | undefined {
  if (value == null) return "ssh"
  if (value === "ssh" || value === "telnet" || value === "serial" || value === "rdp") return value
}

export function defaultProfile(): RdpProfile {
  return { domain: "", width: 1280, height: 720, scale: "fit", dynamic_resolution: false }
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
