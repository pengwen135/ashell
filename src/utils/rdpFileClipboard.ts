import type { RdpCapabilities, RdpControl, RdpFileClipboardItem } from "../api/rdp"
import { component } from "./rdpFiles.ts"
import type { ChannelState } from "./rdpChannels"

export const fileDirections = ["toRemote", "fromRemote"] as const
export type FileDirection = typeof fileDirections[number]
export type FileGrants = Record<FileDirection, boolean>
export type FileBinding = RdpControl & { viewId: string; generation: number }

export function fileSupport(desktop: boolean, caps?: RdpCapabilities): FileGrants {
  const v1 = desktop && caps?.fileClipboardVersion === 1
  return { toRemote: v1 && caps.fileClipboardToRemote === true, fromRemote: v1 && caps.fileClipboardFromRemote === true }
}

export function fileGrant(payload: Record<string, unknown>, supported: FileGrants, prior?: FileGrants): FileGrants {
  const to = payload.fileClipboardToRemote, from = payload.fileClipboardFromRemote
  const valid = payload.fileClipboard === true && typeof to === "boolean" && typeof from === "boolean"
  return {
    toRemote: valid && to === true && supported.toRemote && (!prior || prior.toRemote),
    fromRemote: valid && from === true && supported.fromRemote && (!prior || prior.fromRemote),
  }
}

export function filePermission(value: unknown): ChannelState {
  return value === "allowed" || value === "denied" || value === "negotiating" ? value : "unknown"
}

// A partial update must never pair a new hint with a previous permission.
// Check the raw enum before filePermission normalizes malformed values.
export function fileOutbound(payload: Record<string, unknown>) {
  const hasState = Object.hasOwn(payload, "fileClipboardToRemote")
  const hasHint = Object.hasOwn(payload, "fileClipboardCanAttemptToRemote")
  if (!hasState && !hasHint) return
  const state = hasState ? payload.fileClipboardToRemote : undefined
  const hint = hasHint ? payload.fileClipboardCanAttemptToRemote : false
  return {
    toRemote: filePermission(state === "allowed" && hint !== false ? "unknown" : state),
    canAttempt: state === "unknown" && hint === true,
  }
}

type Command = "rdp_file_clipboard_prepare" | "rdp_file_clipboard_commit" | "rdp_file_clipboard_cancel" | "rdp_clipboard_boundary"
export interface FileClipboardBridge {
  invoke(command: Command, args: Record<string, unknown>): Promise<unknown>
}
interface Offer { offerId: string; count: number; bytesTotal: number; names: string[] }
type End = "changed" | "expired" | "canceled" | "failed"
export interface FileClipboardState {
  // Local-only provenance. Never accept a sequence from the offer or commit response.
  localSequence?: number
  stage: "idle" | "preparing" | "empty" | "review" | "committing" | "offered" | "clipboardReady" |
    "canceling" | "check" | End
  direction?: FileDirection
  offer?: Offer
}

function exact(value: unknown, keys: string[]): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value) &&
    Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key))
}
function validId(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{32}$/.test(value)
}
function offerPath(value: unknown, kind: string, binding: FileBinding) {
  if (typeof value !== "string" || /[\ud800-\udfff]/u.test(value) || value.length > 1024 ||
      new TextEncoder().encode(value).length > 1024) return
  if (kind === "imageDib") return value === "clipboard.dib" ? value : undefined
  if (!value || /^[\\/]/u.test(value) || /^[a-zA-Z]:/u.test(value) || value.includes("/")) return
  const parts = value.split("\\")
  if (parts.length > 16 || [...value].length > 259 || !parts.every(part => component(part) && part !== "." && part !== "..")) return
  if (parts.some(part => part === binding.controlToken || part === binding.sid || part === binding.viewId)) return
  return parts.join("/")
}
function readOffer(value: unknown, binding: FileBinding): Offer {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw Error("check")
  const offerValue = value as Record<string, unknown>
  if (!validId(offerValue.offerId) ||
      !Number.isSafeInteger(offerValue.count) || !Number.isSafeInteger(offerValue.bytesTotal) ||
      typeof offerValue.bytesTotal !== "number" || offerValue.bytesTotal < 0) throw Error("check")
  const hasNames = exact(value, ["offerId","count","bytesTotal","names"])
  const hasItems = exact(value, ["offerId","count","bytesTotal","items"])
  if (hasNames === hasItems) throw Error("check")
  const entries: { name: unknown; kind: string }[] = hasNames && Array.isArray(offerValue.names)
    ? offerValue.names.map(name => ({ name, kind: "file" }))
    : hasItems && Array.isArray(offerValue.items) ? offerValue.items.map((item: RdpFileClipboardItem) => {
      if (!item || typeof item !== "object" || Array.isArray(item) ||
          ![exact(item, ["name","size"]), exact(item, ["name","size","kind"])].some(Boolean) ||
          !Number.isSafeInteger(item.size) || (item.size as number) < 0) throw Error("check")
      const kind = item.kind === undefined ? "file" : item.kind
      if (kind !== "file" && kind !== "directory" && kind !== "imageDib") throw Error("check")
      if (kind === "directory" && item.size !== 0) throw Error("check")
      if (kind === "imageDib" && ((item.size as number) < 40 || (item.size as number) > 16 * 1024 * 1024)) throw Error("check")
      if (kind === "file" && (item.size as number) > 256 * 1024 * 1024) throw Error("check")
      return { name: item.name, kind }
    }) : []
  if (!entries.length || entries.length !== offerValue.count || entries.length > 64) throw Error("check")
  const names: string[] = []
  const kinds: string[] = []
  for (const entry of entries) {
    const name = offerPath(entry.name, entry.kind, binding)
    if (!name || name === offerValue.offerId) throw Error("check")
    names.push(name)
    kinds.push(entry.kind)
  }
  if (hasItems) {
    const set = new Set(names.map(name => name.toLocaleLowerCase("en-US")))
    for (let i = 0; i < names.length; i++) {
      const parts = names[i]!.split("/")
      for (let depth = 1; depth < parts.length; depth++) {
        if (!set.has(parts.slice(0, depth).join("/").toLocaleLowerCase("en-US"))) throw Error("check")
      }
    }
  }
  return { offerId: offerValue.offerId, count: names.length, bytesTotal: offerValue.bytesTotal, names }
}

async function nativeBridge(): Promise<FileClipboardBridge> {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) throw Error("unavailable")
  return import("@tauri-apps/api/core")
}

export function clipboardSequence(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value > 0 && value <= 0xffffffff
}

// A single WebView can host multiple panes. Order focus changes across them,
// including a blur while the old activation is still in flight.
let activityQueue = Promise.resolve()
export function clipboardActivity(binding: FileBinding, action: "activate" | "deactivate",
  current: () => boolean, bridge?: FileClipboardBridge) {
  const task = activityQueue.then(async () => {
    const host = bridge ?? await nativeBridge()
    if (!current()) return false
    const result = await host.invoke("rdp_clipboard_boundary", { ...binding, action })
    return current() && result === true
  }).catch(() => false)
  activityQueue = task.then(() => {})
  return task
}

export const pendingClipboardFrame = Symbol("pendingClipboardFrame")
type BoundaryAction = { action: "snapshot" } | { action: "read"; sequence: number } |
  { action: "write" | "manualWrite"; sequence: number; text: string }
export async function clipboardBoundary(binding: FileBinding, action: BoundaryAction,
  current: () => boolean, bridge?: FileClipboardBridge) {
  const host = bridge ?? await nativeBridge()
  if (!current()) throw Error("stale")
  const result = await host.invoke("rdp_clipboard_boundary", { ...binding, ...action })
  if (current() && action.action === "snapshot" && exact(result, ["pendingFrame"]) && result.pendingFrame === true)
    throw pendingClipboardFrame
  if (!current() || !exact(result, action.action === "read" ? ["sequence","kind","text"] : ["sequence","kind"]) ||
      !clipboardSequence(result.sequence) || typeof result.kind !== "string" ||
      !["text","files","other","own"].includes(result.kind) ||
      ((action.action === "write" || action.action === "manualWrite") && result.kind !== "own") ||
      (action.action === "read" &&
        (result.sequence !== action.sequence || result.kind !== "text" || typeof result.text !== "string"))) throw Error("changed")
  return { sequence: result.sequence, kind: result.kind, text: typeof result.text === "string" ? result.text : undefined }
}

// The binding stays inside the adapter. Only validated display metadata reaches Vue.
export function createFileClipboard(access: (direction: FileDirection) => FileBinding | undefined,
  render: (snapshot: FileClipboardState) => void, bridge?: FileClipboardBridge) {
  let state: FileClipboardState = { stage: "idle" }
  let retiredCommit: FileClipboardState | undefined
  let owner: FileBinding | undefined
  // Only reviews have an automatic release. Keep its exact binding and ID
  // separate from the mutable presentation metadata and the next controller.
  let reviewRelease: (() => void) | undefined
  function discard(host: FileClipboardBridge, binding: FileBinding, offerId: string) {
    try {
      void host.invoke("rdp_file_clipboard_cancel", { ...binding, offerId }).catch(() => {})
    } catch { /* Cleanup is best effort. Native expiry remains authoritative. */ }
  }

  // A WS end or a newer receipt can overtake a retired prepare, even after
  // timeout. Bound the history without retaining tokens, names or promises.
  let sequence = 0, evictedThrough = 0
  const seen = new Map<string, { at: number; end?: End }>()
  function remember(id: string, end?: End) {
    seen.delete(id)
    if (seen.size >= 32) {
      const oldest = seen.keys().next().value!
      evictedThrough = seen.get(oldest)!.at
      seen.delete(oldest)
    }
    seen.set(id, { at: sequence, end })
  }
  // Only an already dispatched inbound commit can be waiting on the system
  // dialog. Focus never starts or repeats a command.
  let dialog: { request: FileClipboardState; blurred: boolean; wake?: () => void } | undefined
  function clearDialog() {
    const waiting = dialog
    dialog = undefined
    waiting?.wake?.()
  }
  function focusChanged(focused: boolean) {
    if (dialog) {
      dialog.blurred = !focused
      if (focused) dialog.wake?.()
    } else if (!focused) leave()
  }
  function publish(next: FileClipboardState, retired?: FileClipboardState) {
    retiredCommit = retired
    clearDialog()
    state = next
    if (!next.offer && next.stage !== "preparing") owner = undefined
    if (next.stage !== "review") reviewRelease = undefined
    render(next)
  }
  function reset() {
    const release = reviewRelease
    publish({ stage: "idle" })
    release?.()
  }
  function leave() {
    if (state.stage === "preparing" || state.stage === "review") reset()
    else if (state.stage === "committing" || state.stage === "canceling") {
      publish({ ...state, stage: "check" }, state.stage === "committing" ? state : undefined)
    }
    // A published offer must survive the switch to the system file manager.
  }
  function current(request: FileClipboardState) {
    if (request !== state || !request.direction || !owner) return false
    const binding = access(request.direction)
    return binding?.sid === owner.sid && binding.controlToken === owner.controlToken &&
      binding.viewId === owner.viewId && binding.generation === owner.generation
  }
  async function invoke(request: FileClipboardState, command: Command, extra: Record<string, unknown>,
    prepared?: (host: FileClipboardBridge, value: unknown, expired: boolean) => void,
    copyDeadline?: number) {
    let expired = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const run = async () => {
      const host = bridge ?? await nativeBridge()
      if (expired || !current(request)) throw Error("stale")
      if (copyDeadline !== undefined) {
        if (performance.now() >= copyDeadline) throw Error("check")
        dialog = { request, blurred: false }
      }
      const value = await host.invoke(command, { ...owner, ...extra })
      // Observe the actual prepare promise even when the deadline won the race.
      if (prepared) return prepared(host, value, expired)
      // The native receipt may arrive before the webview regains focus.
      // Keep this wait inside the original command timeout.
      const waiting = dialog
      if (waiting?.request === request && waiting.blurred)
        await new Promise<void>(resolve => { waiting.wake = resolve })
      return value
    }
    try {
      return await Promise.race([run(), new Promise<never>((_, reject) => {
        timer = setTimeout(() => { expired = true; reject(Error("check")) }, 30000)
      })])
    } finally {
      clearTimeout(timer)
      if (dialog?.request === request) clearDialog()
    }
  }
  async function prepare(direction: FileDirection, localSequence?: number, receiptCurrent?: () => boolean) {
    if (localSequence !== undefined && !clipboardSequence(localSequence)) return
    const replace = localSequence !== undefined && (state.stage === "offered" || state.stage === "clipboardReady")
    if (!fileDirections.includes(direction) || (state.offer && state.stage !== "review" && !replace) || state.stage === "preparing") return
    const binding = access(direction)
    if (!binding || ![binding.sid, binding.controlToken, binding.viewId].every(
      value => typeof value === "string" && /^[a-zA-Z0-9_-]{1,128}$/.test(value)) ||
      !Number.isSafeInteger(binding.generation) || binding.generation < 1) return
    const { sid, controlToken, viewId, generation } = binding
    const captured = { sid, controlToken, viewId, generation }
    const release = reviewRelease
    const started = ++sequence
    owner = captured
    const request: FileClipboardState = { stage: "preparing", direction }
    publish(request)
    release?.()
    try {
      let automaticReview: FileClipboardState | undefined
      const extra = localSequence === undefined ? { direction } : { direction, sequence: localSequence }
      await invoke(request, "rdp_file_clipboard_prepare", extra, (host, value, expired) => {
        const active = !expired && current(request)
        if (value === null) {
          if (active) publish({ stage: "empty" })
          return
        }
        const offer = readOffer(value, captured)
        const { offerId } = offer
        const prior = seen.get(offerId)
        // If evidence was evicted during this request, defer to native expiry.
        const overtaken = prior && (prior.end || prior.at >= started) ? prior : undefined
        if (overtaken || started <= evictedThrough) {
          if (active) publish({ stage: overtaken?.end ?? "check" })
          return
        }
        if (state.offer?.offerId === offerId) return
        remember(offerId)
        if (!active) return discard(host, captured, offerId)
        reviewRelease = () => discard(host, captured, offerId)
        publish({ stage: "review", direction, offer, ...(localSequence === undefined ? {} : { localSequence }) })
        if (localSequence !== undefined) automaticReview = state
      })
      if (automaticReview) await commit(automaticReview, false, receiptCurrent)
    } catch { if (current(request)) publish({ stage: "check" }) }
  }
  async function commit(review: FileClipboardState, nativeConfirmation = false, receiptCurrent?: () => boolean) {
    const { direction, offer } = review
    if (!offer || review.stage !== "review" || !current(review)) return
    const request: FileClipboardState = { ...review, stage: "committing", direction, offer }
    const nativeCopy = direction === "fromRemote" && nativeConfirmation === true
    const deadline = nativeCopy ? performance.now() + 30000 : undefined
    publish(request)
    try {
      const value = await invoke(request, "rdp_file_clipboard_commit", { offerId: offer.offerId, direction }, undefined, deadline)
      // A focus change may have retired the UI after dispatch. Only reconcile the
      // exact original offer, never start or repeat a command in the background.
      const retired = retiredCommit === request && state.stage === "check" && state.offer === offer && state.direction === direction
      if (!(current(request) || (retired && receiptCurrent?.())) ||
          (deadline !== undefined && performance.now() >= deadline)) throw Error("check")
      const stage = direction === "toRemote" ? "offered" : "clipboardReady"
      if (!exact(value, ["offerId","direction","status"]) || value.offerId !== offer.offerId ||
          value.direction !== direction || value.status !== stage) throw Error("check")
      publish({ ...request, stage })
    } catch {
      if (nativeCopy ? request === state : current(request)) publish({ ...request, stage: "check" })
    }
  }
  async function cancel(snapshot: FileClipboardState) {
    if (!snapshot.offer || snapshot.stage === "canceling" || !current(snapshot)) return
    const request: FileClipboardState = { ...snapshot, stage: "canceling" }
    publish(request)
    try {
      const value = await invoke(request, "rdp_file_clipboard_cancel", { offerId: snapshot.offer.offerId })
      if (current(request)) publish(value === true ? { stage: "canceled" } : { ...request, stage: "check" })
    } catch { if (current(request)) publish({ ...request, stage: "check" }) }
  }
  function ended(payload: Record<string, unknown>) {
    if (!exact(payload, ["offerId","reason"])) return
    const { offerId, reason } = payload
    if (!validId(offerId) || (reason !== "changed" && reason !== "canceled" && reason !== "expired" && reason !== "failed")) return
    remember(offerId, reason)
    if (state.offer?.offerId === offerId) publish({ stage: reason })
  }
  return { prepare, commit, cancel, ended, leave, reset, focusChanged }
}
