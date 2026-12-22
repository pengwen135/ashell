import { position } from "./rdp.ts"

interface Point { x: number; y: number }
export interface NativeCursorFields {
  cursorVersion: 1
  pointer: (Point & { epoch: number }) | null
}

export interface NativeCursorHost {
  hit(client: Point): Point | undefined
  hideLocal(hidden: boolean): void
}

export function nativePoint(picture: HTMLElement, width: number, height: number, client: Point) {
  const { x, y } = client
  if (!Number.isFinite(x) || !Number.isFinite(y) || document.hidden || !document.hasFocus() ||
      document.elementFromPoint(x, y) !== picture) return
  const point = position(picture.getBoundingClientRect(), width, height, x, y, false)
  if (point && Number.isInteger(point.x) && Number.isInteger(point.y) &&
      point.x < 8192 && point.y < 8192) return point
}

interface Receipt {
  revision: number
  accepted: boolean
  hide?: boolean
}

// One binding, one outstanding pointer layout and one replaceable sample.
// The native renderer owns the shape and hotspot. Only hit coordinates cross IPC.
export class NativeCursor {
  private host: NativeCursorHost
  private submit: () => Promise<void>
  private epoch = 0
  private client?: Point
  private receipt?: Receipt
  private frame?: number
  private busy = false
  private dirty = false
  private hidden = false
  private timeout?: number

  constructor(host: NativeCursorHost, submit: () => Promise<void>) {
    this.host = host
    this.submit = submit
  }

  private cancelTimeout() {
    if (this.timeout !== undefined) window.clearTimeout(this.timeout)
    this.timeout = undefined
  }

  private showLocal() {
    this.cancelTimeout()
    if (this.hidden) this.host.hideLocal(false)
    this.hidden = false
  }

  reset() {
    this.epoch = 0
    this.leave()
  }

  // Revoke the old renderer's receipt without losing a stationary hit sample.
  withdraw() {
    this.epoch = 0
    this.receipt = undefined
    this.showLocal()
  }

  // Called only for a validated, committed full native presentation.
  negotiate(epoch: number, version: unknown) {
    this.withdraw()
    this.epoch = version === 1 && Number.isInteger(epoch) && epoch > 0 && epoch <= 0xffffffff ? epoch : 0
    if (this.epoch) this.schedule()
  }

  move(x: number, y: number) {
    this.client = { x, y }
    // IPC acceptance can precede the GPU fence by many input events.
    // Keep that revision current until both halves of its receipt arrive.
    if (this.epoch && this.frame === undefined) this.flush()
  }

  leave() {
    if (this.frame !== undefined) cancelAnimationFrame(this.frame)
    this.frame = undefined
    this.dirty = false
    const notify = this.epoch && (this.client || this.receipt)
    this.client = undefined
    this.receipt = undefined
    this.showLocal()
    // A background WebView may suspend animation frames.
    if (notify) this.flush()
  }

  private schedule() {
    if (this.frame !== undefined) return
    this.frame = requestAnimationFrame(() => {
      this.frame = undefined
      this.flush()
    })
  }

  private flush() {
    if (this.busy || (this.receipt && (!this.receipt.accepted || this.receipt.hide === undefined))) {
      this.dirty = true
      return
    }
    this.dirty = false
    this.busy = true
    void this.submit().finally(() => {
      this.busy = false
      if (!this.dirty) return
      this.dirty = false
      this.flush()
    })
  }

  // Both geometry and pointer-only invokes use the same increasing revision.
  begin(revision: number): NativeCursorFields | undefined {
    if (!this.epoch) return
    const point = this.client && this.host.hit(this.client)
    this.receipt = point ? { revision, accepted: false } : undefined
    if (!point) this.showLocal()
    // Preserve a confirmed native cursor across moves. Bound the time it can
    // stay hidden without fresh confirmation, even under continuous motion.
    else if (this.timeout === undefined) {
      this.timeout = window.setTimeout(() => {
        this.receipt = undefined
        this.showLocal()
        // Never lose the last movement queued behind a slow GPU fence.
        if (this.dirty) this.flush()
        else this.leave()
      }, 16)
    }
    return { cursorVersion: 1, pointer: point ? { epoch: this.epoch, x: point.x, y: point.y } : null }
  }

  complete(revision: number, accepted: boolean) {
    const receipt = this.receipt
    if (!receipt || revision !== receipt.revision) return
    if (!accepted) return this.leave()
    receipt.accepted = true
    this.apply(receipt)
  }

  feedback(value: unknown, currentRevision: number) {
    const receipt = this.receipt
    if (!receipt || receipt.revision !== currentRevision) return
    if (!value || typeof value !== "object" || Array.isArray(value)) return
    const event = value as Record<string, unknown>
    if (event.epoch !== this.epoch || event.revision !== receipt.revision) return
    if (typeof event.hideLocal !== "boolean" || Object.keys(event).length !== 3) return this.leave()
    receipt.hide = event.hideLocal
    this.apply(receipt)
  }

  private apply(receipt: Receipt) {
    if (!receipt.accepted || receipt.hide === undefined) return
    if (receipt.hide === false) {
      this.showLocal()
      if (this.dirty) this.flush()
      return
    }
    if (!this.client || !this.host.hit(this.client)) return this.leave()
    this.cancelTimeout()
    if (!this.hidden) this.host.hideLocal(true)
    this.hidden = true
    if (this.dirty) this.flush()
  }
}
