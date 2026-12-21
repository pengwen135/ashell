<script setup lang="ts">
import { computed, nextTick, onMounted, onBeforeUnmount, ref, shallowReactive, watch } from "vue"
import { useI18n } from "vue-i18n"
import { position, scan, validSize } from "@/utils/rdp"
import { createRdpIme } from "@/utils/rdpIme"
import { CursorOverlay } from "@/utils/rdpCursor"
import { NativeSurface, nativeBackend, nativeRect, nativePoint, validPresentation, type NativeBinding, type NativePresented } from "@/utils/rdpNative"
import { bounded, openGpu, webPaths } from "@/utils/rdpWeb"
import { nativeReason, presentationRate, type ControlLink } from "@/utils/rdpDiagnostics"
import { isTauri } from "@/utils/platform"
import { canvasRenderer, parseFrame, type FrameCursor, type RdpRenderer } from "@/utils/rdpFrame"

const props = defineProps<{ active: boolean; visible: boolean; dynamic: boolean; original: boolean; obstructed: boolean; relay: boolean; link: ControlLink; nativePaused?: boolean }>()
const emit = defineEmits<{
  send: [type: string, payload: object]
  synced: [ready: boolean]
  failed: [reason?: "detach"]
}>()
const { t } = useI18n()
const canvas = ref<HTMLDivElement>()
const input = ref<HTMLTextAreaElement>()
const viewport = ref<HTMLElement>()
const width = ref(0), height = ref(0), vw = ref(0), vh = ref(0)
const localIme = ref(true)
const pageVisible = ref(!document.hidden)
// A returning home tab can be hidden or have a zero-sized split. The
// preview must still draw the full desktop into its own backing canvas.
const preview = ref(false)
const shown = computed(() => preview.value || (props.visible && pageVisible.value && vw.value > 0 && vh.value > 0))
const ready = ref(false)
const scale = computed(() => props.original ? 1 : Math.min(vw.value / width.value, vh.value / height.value) || 1)
const style = computed(() => ({ width: width.value * scale.value + "px", height: height.value * scale.value + "px" }))
const keys = new Set<string>()
let buttons = 0
let moveFrame = 0
let latestMove: { x: number; y: number; flags: number } | undefined
let renderer: RdpRenderer | undefined
let revision = 0, failures = 0, drawing = false
// A ready event already promises a full frame. ResizeObserver can report
// the first visible viewport after that frame arrives on the socket.
let awaitingInitial = false
let initialFrame: ArrayBuffer | undefined
let cursor: FrameCursor = { epoch: 0, seq: 0, synced: false }
let pointerLayer: CursorOverlay | undefined
// A pointerdown can precede Vue activating this split pane. Keep only the
// local hit until activation, never forward a background input event.
let pendingHit: { x: number; y: number; epoch: number } | undefined
function remoteCursor(payload: unknown) {
  if (!cursor.synced || !ready.value || !target || native.reserved || pane.covered || preview.value ||
      props.relay || disposed || !shown.value) return
  if (!enabled()) pointerLayer?.leave()
  pointerLayer?.update(payload, cursor.epoch, width.value, height.value)
}
function leavePicture() {
  pendingHit = undefined
  pointerLayer?.leave()
  native.pointer?.leave()
}
function blurPicture() { leavePicture(); release() }
function trackPointer(e: PointerEvent | WheelEvent) {
  if ("pointerType" in e && e.pointerType === "touch") return leavePicture()
  if (!props.active && ready.value) {
    leavePicture()
    if (cursor.synced && !props.nativePaused && !props.relay && !props.obstructed && !pane.covered &&
        !preview.value && !disposed && shown.value && document.hasFocus() &&
        document.elementFromPoint(e.clientX, e.clientY) === canvas.value)
      pendingHit = { x: e.clientX, y: e.clientY, epoch: cursor.epoch }
    return
  }
  if (native.reserved) {
    if (!pane.binding || props.nativePaused || !props.visible || props.obstructed || props.relay ||
        preview.value || pane.covered || disposed || !document.hasFocus() ||
        document.elementFromPoint(e.clientX, e.clientY) !== canvas.value) return leavePicture()
    native.pointer?.move(e.clientX, e.clientY)
    return
  }
  if (!enabled()) return leavePicture()
  pointerLayer?.move(e.clientX, e.clientY)
}
function layoutPointer() {
  if (enabled() && !native.reserved) pointerLayer?.layout()
  else if (!native.reserved) leavePicture()
}
let observer: ResizeObserver, resizeTimer: number, clock: number
function send(type: string, payload: object = {}) { emit("send", type, payload) }
function cancelMove() {
  cancelAnimationFrame(moveFrame)
  moveFrame = 0
  latestMove = undefined
}
const ime = createRdpIme(canCommit, text => send("text", { text }))
function canCommit() {
  return !disposed && !props.nativePaused && localIme.value && enabled() && document.activeElement === input.value
}
function resetIme() {
  ime.reset()
  if (input.value) input.value.value = ""
}
function release() {
  cancelMove()
  if (keys.size || buttons) send("releaseAll")
  keys.clear()
  buttons = 0
  resetIme()
}
function invalidate() {
  pendingHit = undefined
  cursorOffer = undefined
  native.pointer?.reset()
  pointerLayer?.clear()
  release()
  revision++
  resetRate()
  // A canceled Wasm present may still hold its Rust borrow.
  if (drawing) discardRenderer()
  drawing = false
  cursor.synced = ready.value = false
  emit("synced", false)
}
const backend = ref("")
const reasons = ref<string[]>([])
// Keep the binding object itself unproxied. NativeSurface compares its identity.
const pane = shallowReactive({ binding: undefined as NativeBinding | undefined, disabled: false, covered: false, clipped: false })
let suspending = false
let skippedWhileCovered = false
let disposed = false
let target: HTMLCanvasElement | undefined
let webIndex = 0, rebuilds = 0, layoutFrame = 0, nativeTimer = 0
let pendingPresentation: { event: NativePresented; owner?: NativeBinding; delta?: NativePresented } | undefined
let cursorOffer: { event: NativePresented; owner: NativeBinding } | undefined
let overlays: MutationObserver | undefined
const unlisten: Array<() => void> = []

const rate = presentationRate()
const fps = ref<number>()
const lastPath = ref("")
const lastRate = ref<number>()
const receivedFrame = ref(false)
const obscured = computed(() => !!pane.binding && !pane.disabled && (props.obstructed || pane.covered))
const paused = computed(() => !shown.value || !pageVisible.value || props.relay || preview.value || obscured.value)
const pictureState = computed(() => {
  if (preview.value) return "preview"
  if (obscured.value) return "nativePaused"
  if (paused.value) return "picturePaused"
  if (!ready.value) return receivedFrame.value ? "pictureRecovering" : "firstFrame"
  return "pictureReady"
})
const diagnostics = computed(() => {
  const historical = obscured.value && !!lastPath.value
  return {
    path: historical ? lastPath.value : ready.value ? backend.value : "",
    fps: historical ? lastRate.value : paused.value || !ready.value ? undefined : fps.value,
    historical, picture: pictureState.value,
    clipped: !!pane.binding && !pane.disabled && !obscured.value && pane.clipped,
  }
})
// Keep the existing connected marker tied to a published picture while
// naming exactly which link is open. The drawer reports the link separately.
const statusText = computed(() => {
  const current = ready.value && !paused.value
  const link = current && props.link === "socketOpen" ? "socketConnected"
    : current && props.link === "relayReceived" ? "relayConnected" : props.link
  return [
    current ? backend.value : t("rdp." + pictureState.value), width.value + "×" + height.value,
    (current ? fps.value ?? "—" : "—") + " FPS", t("rdp." + link),
  ].join(" · ")
})
function resetRate() {
  if (!obscured.value || rate.stale()) lastRate.value = undefined
  rate.reset()
  fps.value = undefined
}
function sampleRate() {
  if (!ready.value || paused.value || disposed) return
  fps.value = lastRate.value = rate.sample()
}
watch(paused, resetRate, { flush: "sync" })
watch(() => pageVisible.value && props.visible && !props.relay, visible => {
  if (visible) return
  lastPath.value = ""
  lastRate.value = undefined
}, { flush: "sync" })

function reason(message: string) {
  if (!reasons.value.includes(message)) reasons.value.push(message)
}

function discardRenderer() {
  pointerLayer?.clear()
  const prior = renderer
  renderer = undefined
  target = undefined
  prior?.dispose()
  backend.value = ""
}

const native: NativeSurface = new NativeSurface({
  async layout(layout) {
    const { invoke } = await import("@tauri-apps/api/core")
    if (layout.cursorVersion !== 1) pendingPresentation = undefined
    return bounded(invoke<boolean>("rdp_native_layout", { layout }), 10000)
  },
  async detach(binding) {
    const { invoke } = await import("@tauri-apps/api/core")
    return bounded(invoke<boolean>("rdp_native_detach", { ...binding }), 5000)
  },
}, mode => {
  if (disposed) return
  clearTimeout(nativeTimer)
  if (mode === "switch") {
    clearTimeout(resizeTimer)
    pendingPresentation = undefined
    invalidate()
    discardRenderer()
    return
  }
  if (mode === "unsafe") {
    if (width.value && (pane.binding || suspending)) emit("failed", "detach")
    return
  }
  if (mode === "failed") {
    pane.disabled = true
    pane.covered = false
    reason(t("rdp.nativeFailed"))
  }
  if (!width.value || !shown.value || props.relay) return
  if (mode === "native") {
    const first = pendingPresentation
    pendingPresentation = undefined
    if (first) {
      nativePresented(first.event, first.owner)
      if (first.delta) nativePresented(first.delta, first.owner)
    }
    if (!ready.value) awaitNativeFrame()
  } else refresh()
}, {
  hit(client) {
    if (!pane.binding || !native.matches(pane.binding) || props.nativePaused || disposed ||
        pane.disabled || !cursor.synced || !enabled() || !canvas.value) return
    return nativePoint(canvas.value, width.value, height.value, client)
  },
  hideLocal(hidden) {
    canvas.value?.toggleAttribute("data-native-pointer", hidden)
  },
})

function awaitNativeFrame() {
  clearTimeout(nativeTimer)
  // Rust requests a full frame on promotion. Two different CSS rectangles
  // can round to the same physical pane, in which case Rust keeps the surface.
  nativeTimer = window.setTimeout(() => {
    if (!native.active || ready.value || disposed || !shown.value || props.relay) return
    send("refresh")
    nativeTimer = window.setTimeout(() => nativeFallback("timeout"), 6000)
  }, 1000)
}
function currentBinding(owner?: NativeBinding) {
  return !!owner && !!pane.binding && native.matches(pane.binding) && owner.sid === pane.binding.sid &&
    owner.controlToken === pane.binding.controlToken && owner.viewId === pane.binding.viewId
}
function nativeCursor(payload: unknown, owner: NativeBinding) {
  if (!currentBinding(owner)) return
  if (props.nativePaused || !cursor.synced || disposed || !enabled()) return native.pointer?.leave()
  native.feedback(payload)
}
function nativePresented(event: NativePresented, owner?: NativeBinding) {
  if (!pane.binding || preview.value || !native.reserved || props.relay || !shown.value || pane.disabled || disposed) return
  if (owner && (owner.sid !== pane.binding.sid || owner.viewId !== pane.binding.viewId ||
      owner.controlToken !== pane.binding.controlToken)) return
  // IPC can resolve after the first WS presentations. Keep only the latest
  // full frame and delta, and never revive a grant lost between them.
  const pending = !native.active ? pendingPresentation : undefined
  const prior = pending?.delta ?? pending?.event
  if (!validPresentation(event, prior ? { epoch: prior.epoch, seq: prior.seq, synced: true } : cursor)) {
    if (pending) pending.owner = undefined
    cursorOffer = undefined
    native.pointer?.withdraw()
    return
  }
  if (!native.active) {
    if (event.full) pendingPresentation = { event, owner: props.nativePaused ? undefined : owner }
    else if (pending) {
      pending.delta = event
      if (!owner || props.nativePaused || event.backend !== pending.event.backend ||
          (event.cursorVersion !== undefined && event.cursorVersion !== 1)) pending.owner = undefined
    }
    return
  }
  clearTimeout(nativeTimer)
  const path = nativeBackend(event.backend)
  const authorized = currentBinding(owner) && !props.nativePaused && !props.obstructed && !pane.covered
  // Deltas normally omit the version. They can maintain a negotiated path,
  // but can neither grant it nor carry a receipt across a backend change.
  if (event.full || !authorized || !path || cursorOffer?.event.backend !== path ||
      (event.cursorVersion !== undefined && event.cursorVersion !== 1)) {
    cursorOffer = undefined
    native.pointer?.withdraw()
  }
  backend.value = path ? "Native wgpu · " + path : t("rdp.nativeUnknown")
  // Rust has already consumed and acknowledged this batch.
  presented(event.epoch, event.seq)
  if (!event.full || !owner || !path || !authorized || event.cursorVersion !== 1) return
  cursorOffer = { event, owner }
  const negotiate = () => { if (cursorOffer?.event === event) resumePointer() }
  // The first synced event moves the parent from waiting to online. Vue
  // propagates the resulting active prop on its next update.
  if (props.active) negotiate()
  else void nextTick(negotiate)
}
function resumePointer() {
  const offer = cursorOffer
  if (!offer || !currentBinding(offer.owner) || !props.active || props.nativePaused ||
      !shown.value || props.relay || props.obstructed || pane.covered || preview.value || disposed ||
      !cursor.synced || cursor.epoch !== offer.event.epoch) return
  native.pointer?.negotiate(offer.event.epoch, offer.event.cursorVersion)
}
function nativeFallback(detail?: unknown) {
  if (!native.reserved || disposed) return
  pane.disabled = true
  pane.covered = false
  const key = nativeReason(detail)
  if (key) reason(t("rdp." + key))
  void native.detach()
}
function place(force = false) {
  if (disposed || !pane.binding || pane.disabled || !width.value || !shown.value ||
      props.obstructed || props.relay || !canvas.value || !viewport.value) {
    return native.detach()
  }
  const rect = nativeRect(canvas.value, viewport.value)
  if (rect === null && !pane.covered) blurPicture()
  pane.clipped = rect === undefined
  pane.covered = rect === null
  if (!pane.covered && skippedWhileCovered) {
    skippedWhileCovered = false
    if (!rect && !native.reserved) refresh()
  }
  if (!rect) return native.detach()
  return native.place(pane.binding, rect, window.devicePixelRatio, force)
}
function queueLayout() {
  if (!layoutFrame && !disposed && pane.binding && !pane.disabled) {
    layoutFrame = requestAnimationFrame(() => { layoutFrame = 0; void place() })
  }
}
function refresh() {
  invalidate()
  if (shown.value && width.value && !props.relay && !native.reserved) send("refresh")
}
async function bindNative(binding?: NativeBinding) {
  pane.binding = binding
  if (binding) return place(true)
  suspending = true
  try { await native.detach() } finally { suspending = false }
}
function activate(binding?: NativeBinding) {
  resetRate()
  preview.value = false
  if (binding) {
    reasons.value = reasons.value.filter(text => text !== t("rdp.canvasOnly"))
    void bindNative(binding)
  } else if (isTauri) reason(t("rdp.canvasOnly"))
}
function retireNative() {
  resetRate()
  lastPath.value = ""
  lastRate.value = undefined
  pane.binding = undefined
  clearTimeout(nativeTimer)
  pendingPresentation = undefined
  if (!native.reserved) return
  native.retire()
  invalidate()
  discardRenderer()
}
function reset(w = 0, h = 0, fresh = false, binding?: NativeBinding, readOnly = false, initial = false) {
  if (!w || fresh || readOnly) leavePicture()
  awaitingInitial = initial && !binding && !readOnly && !props.relay
  initialFrame = undefined
  preview.value = readOnly
  invalidate()
  discardRenderer()
  canvas.value?.replaceChildren()
  pendingPresentation = undefined
  pane.clipped = pane.covered = skippedWhileCovered = false
  lastPath.value = ""
  lastRate.value = undefined
  if (fresh || !w) {
    receivedFrame.value = false
    cursor = { epoch: 0, seq: 0, synced: false }
    webIndex = rebuilds = 0
    reasons.value = isTauri && w && !binding && !readOnly ? [t("rdp.canvasOnly")] : []
    pane.disabled = false
  }
  if (!w || pane.binding?.viewId !== binding?.viewId || pane.binding?.sid !== binding?.sid ||
      pane.binding?.controlToken !== binding?.controlToken) {
    void native.detach()
    if (!w) native.retire()
    pane.binding = binding
  }
  width.value = w
  height.value = h
  failures = 0
  if (w) {
    void nextTick(() => {
      void place(true)
      if (native.active && !ready.value) awaitNativeFrame()
    })
    scheduleResize()
  }
}
function presented(epoch: number, seq: number) {
  if (epoch !== cursor.epoch) { resetIme(); resetRate() }
  cursor = { epoch, seq, synced: true }
  receivedFrame.value = true
  if (!paused.value) {
    if (lastPath.value !== backend.value) resetRate()
    lastPath.value = backend.value
    fps.value = lastRate.value = rate.frame()
  }
  failures = 0
  if (!ready.value) {
    ready.value = true
    scheduleResize()
    emit("synced", true)
  }
}
function rebuild() {
  if (disposed || native.reserved || !renderer) return
  const name = renderer.name
  invalidate()
  discardRenderer()
  // Permit one rebuild on the same backend before trying the next one.
  if (++rebuilds > 1) {
    reason(name + " · " + t("rdp.deviceLost"))
    webIndex++
    rebuilds = 0
  }
  if (webIndex >= webPaths.length) emit("failed")
  else refresh()
}
async function initialize(current: () => boolean) {
  while (current() && webIndex < webPaths.length) {
    const path = webPaths[webIndex]!
    // A canvas cannot switch between WebGPU, WebGL and 2D contexts.
    const element = document.createElement("canvas")
    element.width = width.value
    element.height = height.value
    function lost(event?: Event) {
      event?.preventDefault()
      if (target === element) rebuild()
    }
    element.addEventListener("webglcontextlost", lost)
    element.addEventListener("contextlost", lost)
    try {
      const next = path === "Canvas 2D" ? canvasRenderer(element) : await openGpu(element, path, lost)
      if (!current()) { next.dispose(); return }
      renderer = next
      target = element
      return
    } catch (error) {
      if (!current()) return
      const missing = error instanceof Error && error.message === "wasm"
      reason(missing ? t("rdp.noWasm") : path + " · " + t("rdp.gpuFailed"))
      webIndex = missing ? webPaths.length - 1 : webIndex + 1
      rebuilds = 0
    }
  }
}

async function accept(data: ArrayBuffer) {
  if (awaitingInitial && !disposed && !props.relay) {
    if (!shown.value) {
      initialFrame = data
      return
    }
    initialFrame = undefined
    awaitingInitial = false
  }
  if (disposed || !shown.value || !width.value || native.reserved || props.relay) return
  // Keep the first complete canvas snapshot while a native pane is covered.
  // With one unacknowledged frame the helper coalesces further changes.
  if (pane.binding && !pane.disabled && (props.obstructed || pane.covered) && ready.value) {
    skippedWhileCovered = true
    return
  }
  const stamp = revision
  const current = () => revision === stamp && shown.value && !native.reserved && !disposed && !props.relay
  try {
    if (drawing) throw Error("overlap")
    const frame = parseFrame(data, width.value, height.value, cursor)
    if (!frame || (preview.value && (!frame.full || ready.value))) return
    drawing = true
    if (frame.full && ready.value) {
      pointerLayer?.clear()
      release()
      ready.value = false
      emit("synced", false)
    }
    if (!renderer) await initialize(current)
    if (!current()) return
    if (!renderer || !target) { emit("failed"); return }
    try {
      await bounded(renderer.render(frame, current), 10000)
    } catch {
      if (!current()) return
      // A preview cannot issue refresh. Replay the same validated full frame
      // on a fresh canvas if the optional GPU path failed during submission.
      if (preview.value && renderer.name !== "Canvas 2D") {
        reason(renderer.name + " · " + t("rdp.gpuFailed"))
        drawing = false
        discardRenderer()
        webIndex = webPaths.length - 1
        await accept(data)
      } else if (preview.value) emit("failed")
      else rebuild()
      return
    }
    if (!current()) return
    if (canvas.value!.firstChild !== target) canvas.value!.replaceChildren(target)
    backend.value = renderer.name
    drawing = false
    send("ack", { seq: frame.seq })
    presented(frame.epoch, frame.seq)
  } catch {
    if (!current()) return
    if (++failures > 2) emit("failed")
    else refresh()
  }
}
let resizeDeferred = false
function scheduleResize() {
  clearTimeout(resizeTimer)
  resizeDeferred = false
  if (preview.value || !props.dynamic || !shown.value || !ready.value) return
  resizeTimer = window.setTimeout(() => {
    if (!ready.value || props.relay || pane.covered) return
    if (props.obstructed) { resizeDeferred = true; return }
    const w = Math.round(vw.value), h = Math.round(vh.value)
    if (shown.value && props.dynamic && validSize(w, h) && (width.value !== w || height.value !== h))
      send("resize", { width: w, height: h })
  }, 300)
}
function visibility() {
  if (document.hidden) {
    native.pointer?.leave()
    resetIme()
  }
  pageVisible.value = !document.hidden
}
watch(() => shown.value && !props.relay, value => {
  if (preview.value) return
  if (awaitingInitial && value) {
    if (initialFrame) void accept(initialFrame)
    return
  }
  invalidate()
  if (!value) { void native.detach(); return }
  void nextTick(() => {
    if (!shown.value || props.relay || disposed || drawing || ready.value) return
    void place()
    if (!native.reserved) refresh()
  })
})
watch(() => [props.relay, props.obstructed], () => {
  if (props.relay || props.obstructed) {
    blurPicture()
    void native.detach()
  } else queueLayout()
}, { flush: "sync" })
watch(style, () => { queueLayout(); layoutPointer() }, { flush: "post" })
// Negotiation may finish while the display drawer still blocks input.
watch(() => props.dynamic, scheduleResize)
watch(() => props.nativePaused || !props.visible, paused => {
  if (paused) {
    if (pendingPresentation) pendingPresentation.owner = undefined
    cursorOffer = undefined
    leavePicture()
    native.pointer?.reset()
    resetIme()
  }
}, { flush: "sync" })
watch(() => props.obstructed, blocked => { if (!blocked && resizeDeferred) scheduleResize() })
watch(() => props.active, active => {
  if (active) {
    resumePointer()
    const hit = pendingHit
    pendingHit = undefined
    if (hit && hit.epoch === cursor.epoch && cursor.synced && enabled() && !props.nativePaused &&
        !disposed && document.elementFromPoint(hit.x, hit.y) === canvas.value) {
      if (native.reserved) native.pointer?.move(hit.x, hit.y)
      else pointerLayer?.move(hit.x, hit.y)
    }
    return
  }
  // Rebuilding makes the parent temporarily non-interactive. The old
  // snapshot is gone, but a stationary pointer is still over this picture.
  if (ready.value || !shown.value || props.relay || props.obstructed) leavePicture()
  release()
}, { flush: "sync" })
onMounted(() => {
  pointerLayer = new CursorOverlay(canvas.value!)
  observer = new ResizeObserver(([entry]) => {
    if (!entry) return
    vw.value = entry.contentRect.width
    vh.value = entry.contentRect.height
    queueLayout()
    scheduleResize()
  })
  observer.observe(viewport.value!)
  if (isTauri) {
    overlays = new MutationObserver(records => {
      // Cursor-only changes must not schedule a native layout or promotion.
      const pointerOnly = (node: Node) => node instanceof HTMLCanvasElement && node.className === "remote-cursor"
      if (records.some(r => r.type === "attributes" ? !pointerOnly(r.target) :
        ![...r.addedNodes, ...r.removedNodes].every(pointerOnly))) queueLayout()
    })
    overlays.observe(document.body, { childList: true, subtree: true, attributes: true,
      attributeFilter: ["class", "style", "open", "hidden"] })
    document.addEventListener("scroll", queueLayout, true)
    document.addEventListener("transitionend", queueLayout, true)
    document.addEventListener("fullscreenchange", queueLayout)
    window.addEventListener("resize", queueLayout)
    void import("@tauri-apps/api/window").then(({ getCurrentWindow }) => {
      const win = getCurrentWindow()
      const relayout = () => { void place(true) }
      for (const listener of [win.onMoved(relayout), win.onScaleChanged(relayout), win.onResized(relayout)]) {
        void listener.then(stop => { if (disposed) stop(); else unlisten.push(stop) })
          .catch(() => nativeFallback("events"))
      }
    }).catch(() => nativeFallback("events"))
  }
  window.addEventListener("blur", blurPicture)
  document.addEventListener("visibilitychange", visibility)
  clock = window.setInterval(sampleRate, 1000)
})
onBeforeUnmount(() => {
  invalidate()
  disposed = true
  void native.detach()
  discardRenderer()
  clearTimeout(nativeTimer)
  cancelAnimationFrame(layoutFrame)
  overlays?.disconnect()
  document.removeEventListener("scroll", queueLayout, true)
  document.removeEventListener("transitionend", queueLayout, true)
  document.removeEventListener("fullscreenchange", queueLayout)
  window.removeEventListener("resize", queueLayout)
  for (const stop of unlisten) stop()
  observer.disconnect()
  clearInterval(clock)
  clearTimeout(resizeTimer)
  window.removeEventListener("blur", blurPicture)
  document.removeEventListener("visibilitychange", visibility)
})

function enabled() { return !preview.value && ready.value && !pane.covered && !props.obstructed && !props.relay && props.active && shown.value && document.hasFocus() }
function pointer(e: PointerEvent | WheelEvent) {
  trackPointer(e)
  if (!enabled()) return
  const point = position(canvas.value!.getBoundingClientRect(), width.value, height.value, e.clientX, e.clientY, !!buttons)
  if (!point) return
  let flags = 0x800
  if ("deltaY" in e) {
    const horizontal = Math.abs(e.deltaX) > Math.abs(e.deltaY)
    const delta = horizontal ? e.deltaX : -e.deltaY
    if (!delta) return
    flags = (horizontal ? 0x400 : 0x200) | ((delta < 0 ? -120 : 120) & 511)
  } else if (e.type !== "pointermove") {
    const button = [0x1000, 0x4000, 0x2000][e.button]
    if (!button) return
    if (e.type === "pointerdown") {
      e.preventDefault()
      input.value?.focus({ preventScroll: true })
      canvas.value!.setPointerCapture(e.pointerId)
      buttons |= button
      flags = button | 0x8000
    } else {
      if (!(buttons & button)) return
      buttons &= ~button
      flags = button
    }
  }
  if (flags === 0x800) {
    latestMove = { ...point, flags }
    if (!moveFrame) moveFrame = requestAnimationFrame(() => {
      if (latestMove && enabled()) send("mouse", latestMove)
      moveFrame = 0
    })
  } else {
    cancelMove()
    send("mouse", { ...point, flags })
  }
}
function key(e: KeyboardEvent) {
  if (!enabled() || document.activeElement !== input.value) return
  const down = e.type === "keydown"
  if (down && !e.isComposing && e.keyCode !== 229) ime.nextEdit()
  if (localIme.value && down && (e.isComposing || e.keyCode === 229 ||
    (!e.ctrlKey && !e.metaKey && !e.altKey && (e.key.length === 1 || e.key === "Dead" || e.key === "Shift")))) return
  e.preventDefault()
  const payload = scan(e.code, down)
  if (!payload || (!down && !keys.has(e.code))) return
  if (down) keys.add(e.code)
  else keys.delete(e.code)
  send("key", payload)
}
function finishComposition(e: CompositionEvent) {
  ime.end(e.data)
  if (input.value) input.value.value = ""
}
function commit(e: Event) {
  const { isComposing, inputType } = e as InputEvent
  const field = input.value
  if (!field) return
  ime.input(field.value, isComposing, inputType)
  if (!isComposing || !canCommit()) field.value = ""
}
function combo() {
  if (!enabled()) return
  release()
  const chord = ["ControlLeft", "AltLeft", "Delete"]
  for (const code of chord) send("key", scan(code, true))
  for (const code of chord.reverse()) send("key", scan(code, false))
}
defineExpose({ accept, reset, bindNative, activate, refresh, release, remoteCursor, backend, reasons, diagnostics, nativePresented, nativeCursor, nativeFallback, retireNative,
  detachNative: () => native.detach() })
</script>

<template>
  <div class="screen">
    <div ref="viewport" class="viewport" @scroll="layoutPointer">
      <div
        ref="canvas" class="picture" :style="style" @pointerdown="pointer" @pointermove="pointer"
        @pointerenter="trackPointer" @pointerleave="leavePicture"
        @pointerup.prevent="pointer" @pointercancel="blurPicture" @lostpointercapture="buttons && blurPicture()"
        @contextmenu.prevent.stop @wheel.prevent="pointer" />
      <textarea
        ref="input" class="keyboard" :aria-label="t('rdp.title')" spellcheck="false"
        autocomplete="off" autocorrect="off" autocapitalize="off" @keydown.stop="key" @keyup.stop="key"
        @compositionstart="ime.start()" @compositionend="finishComposition"
        @paste.prevent @input="commit" @blur="blurPicture" />
    </div>
    <div v-if="width" class="tools">
      <button :disabled="!ready" @click="combo">Ctrl+Alt+Del</button>
      <button @click="send('releaseAll'); release()">{{ t("rdp.release") }}</button>
      <label><input v-model="localIme" type="checkbox" @change="release">{{ t("rdp.ime") }}</label>
      <span :title="[statusText, ...reasons].join(' · ')">{{ statusText }}</span>
    </div>
  </div>
</template>

<style scoped>
.screen { flex: 1; display: flex; flex-direction: column; min-height: 0; min-width: 0; }
.viewport { position: relative; flex: 1; min-height: 0; overflow: auto; display: flex; background: #08090b; }
.picture :deep(canvas) { width: 100%; height: 100%; display: block; pointer-events: none; }
.picture { position: relative; overflow: hidden; display: block; margin: auto; flex: none; touch-action: none; max-width: none; }
.picture[data-remote-pointer], .picture[data-native-pointer] { cursor: none; }
.picture :deep(canvas.remote-cursor) { position: absolute; image-rendering: pixelated; }
.picture :deep(canvas.remote-cursor[hidden]) { display: none; }
.keyboard { position: absolute; top: 0; left: 0; opacity: 0; pointer-events: none; width: 1px; height: 1px; padding: 0; }
.tools { display: flex; flex-wrap: wrap; gap: .15em .5em; align-items: center; padding: .3em;
  max-height: 35%; overflow: auto; }
.tools label, .tools button { white-space: nowrap; }
/* Switching between waiting and connected must not reflow the native viewport. */
.tools span { flex: 1 1 290px; min-width: 0; text-align: right; font-size: 11px;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
</style>
