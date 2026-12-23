import type { RdpControl } from "../api/rdp"
import { NativeCursor, type NativeCursorFields, type NativeCursorHost } from "./rdpNativeCursor.ts"

export { nativePoint } from "./rdpNativeCursor.ts"

export type NativeBinding = RdpControl & { viewId: string }
export interface PictureRect { x: number; y: number; width: number; height: number }
type SurfaceRect = PictureRect & { overlayRect?: PictureRect }
export interface NativePresented { seq: number; epoch: number; full: boolean; backend: string; cursorVersion?: unknown; perf?: unknown }
type Layout = SurfaceRect & NativeBinding & { revision: number; visible: boolean } & Partial<NativeCursorFields>
export interface NativeBridge {
  layout(layout: Layout): Promise<boolean>
  detach(binding: NativeBinding): Promise<boolean>
}

// Reported presentation paths, independent of local platform capabilities.
export function nativeBackend(value: unknown) {
  if (value === "DX12" || value === "Metal" || value === "Vulkan") return value
}

export function validPresentation(event: NativePresented, cursor: { epoch: number; seq: number; synced: boolean }) {
  if (!event || typeof event !== "object" || Array.isArray(event) ||
      !Number.isSafeInteger(event.seq) || event.seq <= cursor.seq || event.seq > 0xffffffff ||
      !Number.isSafeInteger(event.epoch) || event.epoch < 1 || event.epoch > 0xffffffff ||
      event.epoch < cursor.epoch || typeof event.backend !== "string" || !event.backend) return false
  if (!cursor.synced || event.epoch !== cursor.epoch) return event.full === true && event.epoch > cursor.epoch
  return typeof event.full === "boolean"
}

export function fits(rect: PictureRect, clip: PictureRect) {
  // WebView2 converts each CSS coordinate separately at fractional DPI.
  // Allow one float32 rounding unit when reconstructing the far edge.
  const inside = (end: number, limit: number) =>
    end <= limit + Math.min(0.001, Math.abs(limit) * 2 ** -23)
  return rect.width >= 1 && rect.height >= 1 && inside(clip.x, rect.x) && inside(clip.y, rect.y) &&
    inside(rect.x + rect.width, clip.x + clip.width) && inside(rect.y + rect.height, clip.y + clip.height)
}

// The native child cannot be clipped by DOM stacking contexts. Only promote an
// entirely visible picture. A partially scrolled desktop must stay on the web path.
export function nativeRect(picture: HTMLElement, viewport: HTMLElement, panel?: HTMLElement): SurfaceRect | null | undefined {
  const box = picture.getBoundingClientRect()
  const clip = viewport.getBoundingClientRect()
  // The borderless viewport's client sizes round to whole CSS pixels. Keep
  // fractional fit dimensions unless a scrollbar consumes part of that axis.
  const width = viewport.clientWidth === viewport.offsetWidth ? clip.width : viewport.clientWidth
  const height = viewport.clientHeight === viewport.offsetHeight ? clip.height : viewport.clientHeight
  const visible = {
    left: Math.max(box.left, clip.x, 0), top: Math.max(box.top, clip.y, 0),
    right: Math.min(box.right, clip.x + width, innerWidth),
    bottom: Math.min(box.bottom, clip.y + height, innerHeight),
  }
  if (visible.right - visible.left < 1 || visible.bottom - visible.top < 1) return
  let overlayRect: PictureRect | undefined
  if (panel) {
    const workspace = viewport.closest(".workspace")
    if (!workspace || panel.parentElement !== workspace || !panel.matches("aside[data-rdp-tools]") ||
        !panel.isConnected || panel.getClientRects().length !== 1 || getComputedStyle(panel).visibility !== "visible") return null
    const { x, y, width, height } = panel.getBoundingClientRect()
    const bounds = { x, y, width, height }
    if (![x,y,width,height].every(Number.isFinite) || !fits(bounds, { x: 0, y: 0, width: innerWidth, height: innerHeight }) ||
        !fits(bounds, workspace.getBoundingClientRect())) return null
    if (x < visible.right && x + width > visible.left && y < visible.bottom && y + height > visible.top) {
      // Only this view's panel can make a hole. Never exempt another pane or popup.
      if (!panel.contains(document.elementFromPoint(x + width / 2, y + height / 2))) return null
      overlayRect = bounds
    }
  }
  // Check only the visible portion, including a scrolled original-size canvas.
  const overlays = document.querySelectorAll(
    '[role="dialog"],[role="menu"],[aria-modal="true"],.n-popover,.n-dropdown-menu,.n-modal-mask,' +
    '[data-rdp-tools],.hosts-panel,.local-files-panel,.ai-panel,.hostinfo-panel,.forward-panel,.tmux-panel,.sftp-panel,' +
    '.n-drawer,.n-drawer-mask,.qc-backdrop,.settings-modal,.broadcast-popover,.n-message,.n-notification,.n-tooltip,.n-base-select-menu,.n-dialog,.n-loading-bar-container',
  )
  for (const overlay of overlays) {
    if (overlay === panel || overlay.contains(picture)) continue
    const full = document.fullscreenElement
    if (full?.contains(picture) && !full.contains(overlay) && !overlay.matches(":modal")) continue
    const r = overlay.getBoundingClientRect()
    if (r.width && r.height && r.right - visible.left > .001 && visible.right - r.left > .001 &&
        r.bottom - visible.top > .001 && visible.bottom - r.top > .001 && getComputedStyle(overlay).visibility !== "hidden") {
      return null
    }
  }
  // WebView2 can round the last half pixel to the exclusive window edge.
  const right = Math.min(innerWidth - 1, visible.right - .5)
  const bottom = Math.min(innerHeight - 1, visible.bottom - .5)
  for (const x of [visible.left + .5, (visible.left + visible.right) / 2, right]) {
    for (const y of [visible.top + .5, (visible.top + visible.bottom) / 2, bottom]) {
      const hit = document.elementFromPoint(x, y)
      if (overlayRect && panel?.contains(hit) && x >= overlayRect.x && x < overlayRect.x + overlayRect.width &&
          y >= overlayRect.y && y < overlayRect.y + overlayRect.height) continue
      if (!hit || !picture.contains(hit)) return null
    }
  }
  if (!fits(box, { x: clip.x, y: clip.y, width, height }) ||
      !fits(box, { x: 0, y: 0, width: innerWidth, height: innerHeight })) return
  return { x: box.x, y: box.y, width: box.width, height: box.height, ...(overlayRect ? { overlayRect } : {}) }
}

// Serialize platform calls, coalesce obsolete geometry, and fence results of
// pending invokes when a tab closes or changes ownership during the await.
export class NativeSurface {
  private operation = Promise.resolve()
  private revision = 0
  private lifetime = 0
  private desired?: NativeBinding
  private signature = ""
  private box?: SurfaceRect
  readonly pointer?: NativeCursor
  private attached = false
  private transitioning = false
  private bridge: NativeBridge
  private changed: (mode: "switch" | "web" | "native" | "failed" | "unsafe", wasBound?: boolean, overlayFailed?: boolean) => void

  constructor(bridge: NativeBridge, changed: NativeSurface["changed"], host?: NativeCursorHost) {
    this.bridge = bridge
    this.changed = changed
    if (host) this.pointer = new NativeCursor(host, () => this.updatePointer())
  }

  get reserved() { return this.transitioning || !!this.desired || this.attached }
  get active() { return !this.transitioning && !!this.desired && this.attached }
  get switching() { return this.transitioning }

  matches(binding: NativeBinding) {
    return this.active && binding === this.desired
  }

  feedback(payload: unknown) {
    if (this.active) this.pointer?.feedback(payload, this.revision)
  }

  private updatePointer() {
    const binding = this.desired, stamp = this.revision
    this.operation = this.operation.then(async () => {
      if (!binding || !this.matches(binding) || !this.box || stamp !== this.revision) return
      const revision = stamp + 1
      const fields = this.pointer?.begin(revision)
      if (!fields) return
      this.revision = revision
      let accepted = false
      try {
        accepted = await this.bridge.layout({ ...binding, ...this.box, visible: true, revision, ...fields }) === true
      } catch { /* A pointer failure must not tear down the desktop. */ }
      if (this.matches(binding) && revision === this.revision) this.pointer?.complete(revision, accepted)
    })
    return this.operation
  }

  // The server has dropped this surface or its owning socket is gone.
  // Fence late IPC completions without waiting on a now-invalid token.
  retire() {
    this.pointer?.reset()
    ++this.revision
    ++this.lifetime
    this.desired = undefined
    this.attached = this.transitioning = false
    this.signature = ""
  }

  private async remove(binding: NativeBinding, lifetime: number) {
    try { if (await this.bridge.detach(binding) === true) return true }
    catch { /* An IPC error cannot prove that the child surface is gone. */ }
    if (this.lifetime === lifetime) {
      // A queued resize must not mask a real failure to detach.
      ++this.revision
      this.desired = undefined
      this.transitioning = true
      this.changed("unsafe")
    }
    return false
  }

  place(binding: NativeBinding, box: SurfaceRect, dpi: number, force = false) {
    const hole = box.overlayRect
    const signature = [box.x, box.y, box.width, box.height, dpi, hole?.x, hole?.y, hole?.width, hole?.height].join(",")
    if (!force && this.desired === binding && signature === this.signature) return this.operation
    if (this.desired && this.desired !== binding) void this.detach()
    // Geometry is not a new stream. Rust may reuse the texture without
    // producing a full frame or a new epoch for a window move.
    if (!this.transitioning && !this.desired) {
      this.pointer?.reset()
      this.transitioning = true
      this.changed("switch")
    }
    this.desired = binding
    this.box = box
    this.signature = signature
    const revision = ++this.revision
    const lifetime = this.lifetime
    this.operation = this.operation.then(async () => {
      if (revision !== this.revision) return
      let accepted = false
      try {
        accepted = await this.bridge.layout({ ...binding, ...box, visible: true, revision, ...this.pointer?.begin(revision) }) === true
      } catch { /* a missing or failed native command must fall back */ }
      // A queued detach still owns a successful in-flight bind.
      if (accepted && lifetime === this.lifetime) this.attached = true
      if (revision !== this.revision) return
      this.pointer?.complete(revision, accepted)
      if (!accepted) {
        this.pointer?.reset()
        this.transitioning = true
        this.desired = undefined
        this.changed("switch")
        const wasBound = this.attached
        if (await this.remove(binding, lifetime) && lifetime === this.lifetime) {
          this.attached = false
          if (revision !== this.revision) return
          this.transitioning = false
          this.changed("failed", wasBound, !!box.overlayRect)
        }
      } else if (this.transitioning) {
        this.transitioning = false
        this.changed("native")
      }
    })
    return this.operation
  }

  detach() {
    this.pointer?.reset()
    const binding = this.desired
    if (!binding) return this.operation
    const lifetime = this.lifetime
    const revision = ++this.revision
    this.desired = undefined
    this.transitioning = true
    this.changed("switch")
    this.operation = this.operation.then(async () => {
      const wasBound = this.attached
      if (await this.remove(binding, lifetime) && lifetime === this.lifetime) {
        this.attached = false
        if (revision !== this.revision) return
        this.transitioning = false
        this.changed("web", wasBound)
      }
    })
    return this.operation
  }
}
