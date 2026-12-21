import { createApp, h, nextTick, ref } from "/vue"
import RdpScreen from "/screen"

const devices = []
if (globalThis.GPUAdapter) {
  const request = GPUAdapter.prototype.requestDevice
  GPUAdapter.prototype.requestDevice = async function (...args) {
    const device = await request.apply(this, args)
    const info = this.info ?? {}
    devices.push({ device, adapter: [info.vendor, info.architecture, info.device, info.description, info.isFallbackAdapter] })
    return device
  }
}
const events = []
const view = ref()
const original = ref(true)
const app = createApp({
  render: () => h(RdpScreen, {
    ref: view, active: true, visible: true, original: original.value, relay: false,
    obstructed: false, dynamic: false,
    onSend: (type, payload) => events.push([type, payload.seq]),
    onSynced: value => events.push(["synced", value]),
    onFailed: () => events.push(["failed"]),
  }),
})
app.mount("#app")
let W = 320, H = 208
const palette = [[241, 23, 57, 255], [17, 211, 106, 255], [35, 91, 225, 255], [137, 83, 49, 255]]
const changes = [[13, 17, 51, 35, [78, 159, 217, 255]], [287, 177, 33, 31, [246, 204, 37, 255]]]
const tick = () => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve())))
function pixels(w, h, color) {
  const data = new Uint8Array(w * h * 4)
  for (let y = 0; y < h; y++) for (let x = 0; x < w; x++)
    data.set(color ?? palette[Number(x >= w / 2) + 2 * Number(y >= h / 2)], (y * w + x) * 4)
  return data
}
async function packet(epoch, seq, delta) {
  const parts = delta ? changes : [[0, 0, W, H]]
  const words = (...args) => {
    const bytes = new Uint8Array(4 * args.length)
    args.forEach((value,i) => new DataView(bytes.buffer).setUint32(i * 4, value, true))
    return bytes
  }
  const chunks = [words(1, epoch, seq, delta ? seq - 1 : 0, delta ? 0 : 1, parts.length)]
  for (const [codec, [x, y, w, h, color]] of parts.entries()) {
    let bytes = pixels(w, h, color)
    if (codec) {
      const canvas = new OffscreenCanvas(w,h)
      canvas.getContext("2d").putImageData(new ImageData(new Uint8ClampedArray(bytes.buffer),w,h),0,0)
      bytes = new Uint8Array(await (await canvas.convertToBlob({type:"image/png"})).arrayBuffer())
    }
    chunks.push(words(x,y,w,h,codec,bytes.length),bytes)
  }
  return new Blob(chunks).arrayBuffer()
}
function state() {
  const canvas = document.querySelector(".picture canvas")
  const rect = canvas?.getBoundingClientRect()
  const backend = view.value.backend
  let adapter
  if (backend === "WebGPU") adapter = devices.at(-1)?.adapter
  if (backend === "WebGL2") {
    const gl = canvas.getContext("webgl2")
    const ext = gl.getExtension("WEBGL_debug_renderer_info")
    adapter = gl.getParameter(ext?.UNMASKED_RENDERER_WEBGL ?? gl.RENDERER)
  }
  return { backend, adapter, reasons: [...view.value.reasons], events: events.splice(0),
    rect: rect && [rect.x,rect.y,rect.width,rect.height] }
}
window.test = {
  async frame(epoch,seq,delta=false) {
    await view.value.accept(await packet(epoch,seq,delta))
    await tick()
    return state()
  },
  async resize(w,h) {
    W = w
    H = h
    view.value.reset(w,h)
    await tick()
    return state()
  },
  async scale(fit) {
    original.value = !fit
    await nextTick()
    await tick()
    return state()
  },
  async lose() {
    const old = view.value.backend
    if (old === "WebGPU") devices.at(-1).device.destroy()
    else if (old === "WebGL2") {
      const gl = document.querySelector(".picture canvas").getContext("webgl2")
      gl.getExtension("WEBGL_lose_context").loseContext()
    } else throw Error("No GPU context to lose")
    for (let i=0; i<100 && !events.some(e=>e[0]==="refresh"); i++)
      await new Promise(resolve=>setTimeout(resolve,30))
    return state()
  },
  stop() { app.unmount() },
}
await tick()
view.value.reset(W,H,true)
await tick()
events.length = 0
window.ready = true
