import { frameBudget, type Frame, type RdpRenderer } from "./rdpFrame.ts"

interface Desktop {
  upload(x: number, y: number, width: number, height: number, rgba: Uint8Array): void
  present(): Promise<void>
  lost(): boolean
  free(): void
}
interface WasmModule {
  default(): Promise<unknown>
  createDesktop(canvas: HTMLCanvasElement, gl: boolean): Promise<Desktop>
}

export const webPaths = ["WebGPU", "WebGL2", "Canvas 2D"] as const
export type WebPath = typeof webPaths[number]
let modulePromise: Promise<WasmModule> | undefined

function load() {
  if (!modulePromise) {
    // public/ is optional. Do not generate a static import or a build dependency.
    const url = new URL("/rdp-wasm/rdp_web.js", location.href).href
    modulePromise = import(/* @vite-ignore */ url).then(async (module: WasmModule) => {
      await module.default()
      return module
    }).catch(() => {
      modulePromise = undefined
      throw Error("wasm")
    })
  }
  return modulePromise
}

export function bounded<T>(pending: Promise<T>, ms: number, late?: (value: T) => void): Promise<T> {
  return new Promise((resolve, reject) => {
    let expired = false
    const timer = setTimeout(() => { expired = true; reject(Error("timeout")) }, ms)
    pending.then(value => {
      clearTimeout(timer)
      if (expired) late?.(value)
      else resolve(value)
    }, error => { clearTimeout(timer); reject(error) })
  })
}

function free(gpu: Desktop) {
  try { gpu.free() } catch { /* a trapped Wasm instance cannot be reused */ }
}

// The browser handles PNG independently of the GPU backend. Only the current
// tile needs a CPU readback; raw RGBA goes directly to Wasm.
export function gpuRenderer(name: WebPath, gpu: Desktop, onLoss: () => void, deviceLost?: Promise<unknown>): RdpRenderer {
  let scratch: HTMLCanvasElement | undefined
  let disposed = false, presenting = false, failed = false
  const notify = () => {
    if (disposed || failed) return
    failed = true
    onLoss()
  }
  void deviceLost?.then(notify, notify)
  const check = () => {
    if (disposed) return
    try { if (!gpu.lost()) return } catch { /* device no longer reachable */ }
    notify()
  }
  const health = setInterval(check, 1000)
  return {
    name,
    dispose() {
      if (disposed) return
      clearInterval(health)
      disposed = true
      if (scratch) scratch.width = scratch.height = 0
      // wasm-bindgen holds a borrow until the async method settles.
      if (!presenting) free(gpu)
    },
    async render(frame: Frame, current) {
      if (failed) throw Error("lost")
      let checkpoint = frame.parts.length > 2 ? frameBudget() : undefined
      for (const { x, y, width, height, bytes, codec } of frame.parts) {
        const wait = !codec && checkpoint?.()
        if (wait) await wait
        if (disposed || !current()) return
        if (failed) throw Error("lost")
        if (!codec) {
          gpu.upload(x, y, width, height, bytes)
          continue
        }
        const image = await createImageBitmap(new Blob([bytes], { type: "image/png" }))
        if (checkpoint) checkpoint = frameBudget()
        try {
          if (disposed || !current()) return
          if (image.width !== width || image.height !== height) throw Error("decode")
          scratch ??= document.createElement("canvas")
          if (scratch.width !== width || scratch.height !== height) {
            scratch.width = width
            scratch.height = height
          }
          const ctx = scratch.getContext("2d", { willReadFrequently: true, alpha: false })
          if (!ctx || ctx.isContextLost?.()) throw Error("decode")
          ctx.drawImage(image, 0, 0)
          const rgba = ctx.getImageData(0, 0, width, height).data
          gpu.upload(x, y, width, height, new Uint8Array(rgba.buffer, rgba.byteOffset, rgba.byteLength))
        } finally { image.close() }
      }
      if (disposed || !current()) return
      presenting = true
      try {
        await gpu.present()
        if (failed || (!disposed && gpu.lost())) throw Error("lost")
      } finally {
        presenting = false
        if (disposed) free(gpu)
      }
    },
  }
}

export async function openGpu(canvas: HTMLCanvasElement, path: WebPath, lost: () => void) {
  if (path === "WebGPU" && !(navigator as Navigator & { gpu?: unknown }).gpu) throw Error("webgpu")
  if (path === "WebGL2" && typeof WebGL2RenderingContext === "undefined") throw Error("webgl")
  const module = await bounded(load(), 6000)
  const gpu = await bounded(module.createDesktop(canvas, path === "WebGL2"), 5000, free)
  try {
    let deviceLost: Promise<unknown> | undefined
    if (path === "WebGPU") {
      // Observe only the device configured by this surface. Older browsers
      // without introspection must fall back rather than silently lose frames.
      const context = canvas.getContext("webgpu") as unknown as {
        getConfiguration?(): { device: { lost: Promise<unknown> } } | null
      } | null
      deviceLost = context?.getConfiguration?.()?.device.lost
      if (!deviceLost) throw Error("device")
    }
    return gpuRenderer(path, gpu, lost, deviceLost)
  } catch (error) {
    free(gpu)
    throw error
  }
}
