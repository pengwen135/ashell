function sliceBytes(data: ArrayBuffer, offset: number, length: number) {
  return new Uint8Array(data, offset, length)
}

function contextLost(context: CanvasRenderingContext2D & { isContextLost?: () => boolean }) {
  return context.isContextLost?.() === true
}

export interface FrameCursor { epoch: number; seq: number; synced: boolean }
export interface FramePart {
  x: number; y: number; width: number; height: number; codec: number; bytes: ReturnType<typeof sliceBytes>
}
export interface Frame {
  epoch: number; seq: number; full: boolean; parts: FramePart[]
}

// Validate the complete batch before changing the displayed surface.
export function parseFrame(data: ArrayBuffer, width: number, height: number, cursor: FrameCursor): Frame | undefined {
  const view = new DataView(data)
  let offset = 0
  function read() {
    const value = view.getUint32(offset, true)
    offset += 4
    return value
  }
  const pixels = width * height
  if (!pixels || pixels > 16_777_216 || data.byteLength > 72 * 1024 * 1024 || read() !== 1) throw Error("frame")
  const epoch = read(), seq = read(), base = read(), full = read(), count = read()
  if (!epoch || !seq || full > 1 || (full && base !== 0) || !count || count > 4096) throw Error("header")
  if (epoch < cursor.epoch || seq <= cursor.seq || (!cursor.synced && epoch === cursor.epoch)) return
  if (!full && (!cursor.synced || cursor.epoch !== epoch || base !== cursor.seq || seq !== base + 1)) throw Error("gap")
  const parts: FramePart[] = []
  // One bounded rectangle of the exact desktop area already proves full coverage.
  const coverage = full && count > 1 ? new Uint8Array(pixels) : undefined
  let area = 0
  for (let i = 0; i < count; i++) {
    const x = read(), y = read(), w = read(), h = read(), codec = read(), length = read()
    area += w * h
    if (!w || !h || x + w > width || y + h > height || area > pixels ||
        codec > 1 || !length || offset + length > data.byteLength) throw Error("bounds")
    if (codec === 0 && length !== 4 * w * h) throw Error("rgba")
    if (codec === 1 && (length < 45 || view.getUint32(offset) !== 0x89504e47 ||
        view.getUint32(offset + 4) !== 0x0d0a1a0a || view.getUint32(offset + 8) !== 13 ||
        view.getUint32(offset + 12) !== 0x49484452 || view.getUint32(offset + 16) !== w ||
        view.getUint32(offset + 20) !== h || view.getUint8(offset + 24) > 8)) throw Error("png")
    if (coverage) {
      for (let line = y; line < y + h; line++) {
        const start = line * width + x
        coverage.fill(1, start, start + w)
      }
    }
    parts.push({ x, y, width: w, height: h, codec, bytes: sliceBytes(data, offset, length) })
    offset += length
  }
  if (offset !== data.byteLength || (full && area !== pixels) || coverage?.includes(0)) throw Error("incomplete")
  return { epoch, seq, full: !!full, parts }
}

export interface RdpRenderer {
  name: string
  render(frame: Frame, current: () => boolean): Promise<void>
  dispose(): void
}

// Keep short batches synchronous. Yield between tiles, never in the visible
// publication step, so pending input can run without exposing partial frames.
export function frameBudget(now = () => performance.now()) {
  let started = now()
  return () => {
    if (now() - started < 4) return
    return new Promise<void>(resolve => setTimeout(() => {
      started = now()
      resolve()
    }, 0))
  }
}

// Stage each batch offscreen so a failed decode never publishes partial changes.
export function canvasRenderer(target: HTMLCanvasElement): RdpRenderer {
  const staging = document.createElement("canvas")
  return {
    name: "Canvas 2D",
    dispose() { staging.width = staging.height = 0 },
    async render(frame, current) {
      if (staging.width !== target.width || staging.height !== target.height) {
        staging.width = target.width
        staging.height = target.height
      }
      const ctx = staging.getContext("2d", { alpha: false })
      const output = target.getContext("2d", { alpha: false })
      if (!ctx || !output || contextLost(ctx) || contextLost(output)) throw Error("canvas")
      let checkpoint = frame.parts.length > 2 ? frameBudget() : undefined
      for (const { x, y, width, height, bytes, codec } of frame.parts) {
        if (!codec) {
          const wait = checkpoint?.()
          if (wait) {
            await wait
            if (!current()) return
          }
          ctx.putImageData(new ImageData(new Uint8ClampedArray(bytes.buffer, bytes.byteOffset, bytes.length), width, height), x, y)
        } else {
          const image = await createImageBitmap(new Blob([bytes], { type: "image/png" }))
          if (checkpoint) checkpoint = frameBudget()
          try {
            if (!current()) return
            if (image.width !== width || image.height !== height) throw Error("decode")
            ctx.drawImage(image, x, y)
          } finally { image.close() }
        }
      }
      if (!current()) return
      if (contextLost(ctx) || contextLost(output)) throw Error("canvas")
      if (frame.full) output.drawImage(staging, 0, 0)
      else for (const { x, y, width, height } of frame.parts) {
        output.drawImage(staging, x, y, width, height, x, y, width, height)
      }
    },
  }
}
