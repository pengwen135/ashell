type Point = { x: number; y: number }
type Shape = { kind: "default" } | { kind: "hidden" } | {
  kind: "rgba"; width: number; height: number; hotX: number; hotY: number
  pixels: Uint8ClampedArray<ArrayBuffer>
}
type Snapshot = { shape: Shape; position: Point | null }

function inside(n: unknown, limit: number): n is number {
  return typeof n === "number" && Number.isInteger(n) && n >= 0 && n < limit
}
function record(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value)
}

// Ignore other desktop epochs. A malformed current snapshot must never leave
// the local pointer hidden. Bound the encoded length before decoding anything.
export function parseCursor(value: unknown, epoch: number, w: number, h: number): Snapshot | null | undefined {
  if (!record(value) || !inside(value.epoch, 0x100000000) || !value.epoch) return null
  if (value.epoch !== epoch) return
  const { shape, position } = value
  if (!record(shape)) return null
  let point: Point | null = null
  if (position !== null) {
    if (!record(position) || !inside(position.x, w) || !inside(position.y, h)) return null
    point = { x: position.x, y: position.y }
  }
  const { kind, width, height, hotX, hotY, pixels } = shape
  if (kind === "default" || kind === "hidden") return { position: point, shape: { kind } }
  if (kind !== "rgba" || !inside(width, 97) || !width || !inside(height, 97) || !height ||
      !inside(hotX, width) || !inside(hotY, height) || typeof pixels !== "string") return null
  const length = width * height * 4
  if (pixels.length !== 4 * Math.ceil(length / 3)) return null
  try {
    const raw = atob(pixels)
    if (raw.length !== length || btoa(raw) !== pixels) return null
    const bytes = new Uint8ClampedArray(length)
    for (let i = 0; i < length; i++) bytes[i] = raw.charCodeAt(i)
    return { position: point, shape: { kind, width, height, hotX, hotY, pixels: bytes } }
  } catch { return null }
}

// The pointer lives in picture coordinates, independent of desktop rendering.
// Only its own tiny canvas is written. CSS clips and scales both layers together.
export class CursorOverlay {
  private picture: HTMLElement
  private layer?: HTMLCanvasElement
  private snapshot?: Snapshot
  private client?: Point
  private width = 0
  private height = 0

  constructor(picture: HTMLElement) { this.picture = picture }

  private hide() {
    this.picture.removeAttribute("data-remote-pointer")
    if (this.layer) this.layer.hidden = true
  }
  leave() {
    this.client = undefined
    this.hide()
  }
  clear() {
    this.hide()
    this.snapshot = undefined
    this.layer?.remove()
    this.layer = undefined
  }
  update(value: unknown, epoch: number, width: number, height: number) {
    const next = parseCursor(value, epoch, width, height)
    if (next === undefined) return
    if (!next || next.shape.kind === "default") return this.clear()
    this.width = width
    this.height = height
    this.snapshot = next
    const shape = next.shape
    if (shape.kind === "rgba") {
      try {
        const layer = this.layer ??= document.createElement("canvas")
        if (!layer.parentNode) {
          layer.className = "remote-cursor"
          layer.setAttribute("aria-hidden", "true")
          layer.addEventListener("contextlost", () => { if (layer === this.layer) this.clear() })
          this.picture.append(layer)
        }
        if (layer.width !== shape.width) layer.width = shape.width
        if (layer.height !== shape.height) layer.height = shape.height
        const ctx = layer.getContext("2d")
        if (!ctx || ctx.isContextLost?.()) return this.clear()
        ctx.putImageData(new ImageData(shape.pixels, shape.width, shape.height), 0, 0)
        layer.style.width = shape.width * 100 / width + "%"
        layer.style.height = shape.height * 100 / height + "%"
      } catch { return this.clear() }
    }
    this.paint()
  }
  move(x: number, y: number, box?: DOMRect) {
    this.client = { x, y }
    if (!this.snapshot) return
    this.snapshot.position = null
    this.paint(box)
  }
  layout() {
    if (this.client && this.snapshot) this.paint()
  }
  private paint(bounds?: DOMRect) {
    if (!this.client || !this.snapshot) return this.hide()
    const { x, y } = this.client
    const box = bounds ?? this.picture.getBoundingClientRect()
    if (!box.width || !box.height || x < box.left || x >= box.right || y < box.top || y >= box.bottom ||
        document.elementFromPoint(x, y) !== this.picture) return this.hide()
    const { shape } = this.snapshot
    if (shape.kind === "rgba" && this.layer) {
      const hint = this.snapshot.position
      const px = (hint ? hint.x * box.width / this.width : x - box.left) - shape.hotX * box.width / this.width
      const py = (hint ? hint.y * box.height / this.height : y - box.top) - shape.hotY * box.height / this.height
      this.layer.style.transform = `translate3d(${px}px,${py}px,0)`
      this.layer.hidden = false
    } else if (this.layer) this.layer.hidden = true
    if (!this.picture.hasAttribute("data-remote-pointer")) this.picture.setAttribute("data-remote-pointer", "")
  }
}
