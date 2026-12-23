<script setup lang="ts">
import { computed, nextTick, onMounted, onBeforeUnmount, ref, shallowReactive, watch } from "vue"
import { useI18n } from "vue-i18n"
import { imePosition, position, scan, validSize } from "@/utils/rdp"
import { createRdpIme } from "@/utils/rdpIme"
import { CursorOverlay } from "@/utils/rdpCursor"
import { NativeSurface, nativeBackend, nativeRect, nativePoint, validPresentation, type NativeBinding, type NativePresented } from "@/utils/rdpNative"
import { bounded, openGpu, webPaths } from "@/utils/rdpWeb"
import { presentationStats, nativeReason, presentationRate, type ControlLink } from "@/utils/rdpDiagnostics"
import { isTauri } from "@/utils/platform"
import { canvasRenderer, parseFrame, type FrameCursor, type RdpRenderer } from "@/utils/rdpFrame"

const props = defineProps<{ active: boolean; visible: boolean; dynamic: boolean; original: boolean; obstructed: boolean; panelOpen?: boolean; freezeSize?: boolean; transientOverlay?: boolean; confirmingCopy?: boolean; overlayPanel?: HTMLElement; floatingTools?: boolean; relay: boolean; link: ControlLink; nativePaused?: boolean; deferPaste?: (resume: () => void, valid: () => boolean) => boolean; pasteText?: boolean; remotePaste?: boolean | (() => boolean); congested?: () => boolean; boundaryEnabled?: boolean }>()
const emit = defineEmits<{
  send: [type: string, payload: object]
  synced: [ready: boolean]
  viewportSize: [width: number, height: number]
  copying: []
  remoteMenu: []
  paste: [data: DataTransfer | null]
  cancelClipboard: [target?: EventTarget | null]
  pictureDrag: [active: boolean]
  boundary: [action: "enter" | "leave" | "cancel"]
  failed: [reason?: "detach"]
}>()
const { t } = useI18n()
const canvas = ref<HTMLDivElement>()
const input = ref<HTMLTextAreaElement>()
const viewport = ref<HTMLElement>()
const width = ref(0), height = ref(0), vw = ref(0), vh = ref(0)
const localIme = ref(false)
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
let stats = presentationStats()
let moveTimer = 0
let sampledAt = 0
let enteredAt = 0
let sampledUser = false
let captured: number | undefined
let latestMove: { x: number; y: number; flags: number } | undefined
let moveClientX = 0, moveClientY = 0
let renderer: RdpRenderer | undefined
let revision = 0, failures = 0, drawing = false
// A ready event already promises a full frame. ResizeObserver can report
// the first visible viewport after that frame arrives on the socket.
let awaitingInitial = false
let initialFrame: { data: ArrayBuffer; start: number } | undefined
let switchingFrame: { data: ArrayBuffer; start: number; seq: number } | undefined
let cursor: FrameCursor = { epoch: 0, seq: 0, synced: false }
let pointerLayer: CursorOverlay | undefined
// A pointerdown can precede Vue activating this split pane. Keep only the
// local hit until activation, never forward a background input event.
let pendingHit: { x: number; y: number; epoch: number } | undefined
function remoteCursor(payload: unknown) {
  if (!cursor.synced || !ready.value || !target || native.reserved || preview.value ||
      props.relay || disposed || !shown.value) return
  if (!enabled()) pointerLayer?.leave()
  pointerLayer?.update(payload, cursor.epoch, width.value, height.value)
}
function leavePicture() {
  pendingHit = undefined
  pointerLayer?.leave()
  native.pointer?.leave()
}
function blurPicture(event?: Event) {
  if (props.boundaryEnabled) emit("boundary", "cancel")
  if (event?.target === input.value && event?.type === "blur") emit("cancelClipboard", (event as FocusEvent).relatedTarget)
  else emit("cancelClipboard")
  leavePicture()
  release()
}
let overlayExit = false
function crossPicture(e: PointerEvent, entering: boolean) {
  if (entering) trackPointer(e)
  else leavePicture()
  if (!props.boundaryEnabled || !e.isTrusted || !e.isPrimary || !["mouse", "pen"].includes(e.pointerType)) return
  if (!canvas.value || !viewport.value) return
  const { clientX: x, clientY: y } = e
  const inside = (box: DOMRect) => x >= box.left && x < box.left + box.width && y >= box.top && y < box.top + box.height
  const picture = inside(canvas.value.getBoundingClientRect()) && inside(viewport.value.getBoundingClientRect())
  // An overlay appearing over a stationary pointer is not a picture exit.
  const returning = entering && overlayExit
  overlayExit = !entering && picture
  if ((e.relatedTarget as Element | null)?.closest?.("[data-rdp-tools]"))
    return emit("boundary", "cancel")
  if (!enabled() || buttons || e.buttons || captured !== undefined || modalOpen())
    return emit("boundary", "cancel")
  if (entering) {
    if (!returning && picture && document.elementFromPoint(x, y) === canvas.value) emit("boundary", "enter")
  } else if (!picture) emit("boundary", "leave")
}
function trackPointer(e: PointerEvent | WheelEvent, box?: DOMRect) {
  if ("pointerType" in e && e.pointerType === "touch") return leavePicture()
  if (!props.active && ready.value) {
    leavePicture()
    if (cursor.synced && !props.nativePaused && !props.relay && !props.obstructed && !pane.modal &&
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
  pointerLayer?.move(e.clientX, e.clientY, box)
}
function layoutPointer() {
  layoutInput()
  if (enabled() && !native.reserved) pointerLayer?.layout()
  else if (!native.reserved) leavePicture()
}
let observer: ResizeObserver, resizeTimer: number, clock: number
function flushMove(force = true) {
  const delayed = !!moveTimer
  clearTimeout(moveTimer)
  if (!force && latestMove && enabled() && props.congested?.()) {
    moveTimer = window.setTimeout(() => flushMove(false), 8)
    return
  }
  moveTimer = 0
  const point = latestMove
  latestMove = undefined
  if (!point || !enabled()) return
  if (delayed && !pictureHit(moveClientX, moveClientY)) return
  emit("send", "mouse", point)
  const sentAt = performance.now()
  stats.input(sentAt - sampledAt, sampledUser)
  stats.move(enteredAt - sampledAt, sentAt - enteredAt)
}
function send(type: string, payload: object = {}, start = performance.now(), trusted = false) {
  if (latestMove && ["mouse","key","text","releaseAll"].includes(type)) flushMove()
  emit("send", type, payload)
  if (["mouse","key","text","releaseAll"].includes(type)) stats.input(performance.now() - start, trusted)
}
function cancelMove() {
  clearTimeout(moveTimer)
  moveTimer = 0
  latestMove = undefined
}
const ime = createRdpIme(canCommit, text => send("text", { text }))
let imeAnchor: { x: number; y: number } | undefined
let clickStart: { x: number; y: number; id: number } | undefined
function layoutInput() {
  const field = input.value, view = viewport.value, picture = canvas.value
  if (!imeAnchor || !field || !view || !picture || !shown.value) return
  const clip = view.getBoundingClientRect()
  const point = imePosition(imeAnchor, picture.getBoundingClientRect(), {
    left: clip.left, top: clip.top, width: Math.min(clip.width, view.clientWidth), height: Math.min(clip.height, view.clientHeight),
  })
  if (!point) return
  const left = point.x + "px", top = point.y + "px"
  if (field.style.left !== left) field.style.left = left
  if (field.style.top !== top) field.style.top = top
}
function finishClick(e: PointerEvent, box: DOMRect) {
  const click = clickStart
  clickStart = undefined
  if (!click || click.id !== e.pointerId || !e.isTrusted || e.button !== 0 || ime.composing ||
      document.elementFromPoint(e.clientX, e.clientY) !== canvas.value || modalOpen()) return
  imeAnchor = { x: (e.clientX - box.left) / box.width, y: (e.clientY - box.top) / box.height }
  focusInput()
}
function canCommit() {
  return !disposed && !props.nativePaused && localIme.value && enabled() && document.activeElement === input.value
}
function resetIme() {
  const resumeResize = ime.composing && resizeDeferred && !disposed
  ime.reset()
  if (input.value) input.value.value = ""
  if (resumeResize) scheduleResize()
}
let expectingPaste = false
let pasteRevision = 0
let deferredV = false
function endBrowserPaste() {
  expectingPaste = false
  if (input.value) input.value.readOnly = !localIme.value
}
function release() {
  clickStart = undefined
  pasteRevision++
  deferredV = false
  endBrowserPaste()
  captured = undefined
  cancelMove()
  if (keys.size || buttons) send("releaseAll")
  if (buttons) emit("pictureDrag", false)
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
const pane = shallowReactive({ binding: undefined as NativeBinding | undefined, disabled: false, covered: false, clipped: false, modal: false })
let suspending = false
let overlayFailed = false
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
// A native child cannot sit behind DOM overlays. Canvas can keep presenting
// under them, independently of whether the keyboard is available.
const obscured = computed(() => !!pane.binding && !pane.disabled && !ready.value && (props.obstructed || pane.modal || !!props.panelOpen))
const paused = computed(() => !shown.value || !pageVisible.value || props.relay || preview.value)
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
    overlayCanvas: !!pane.binding && pane.covered && ready.value && !native.active && !paused.value,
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
  stats.interrupt()
  if (!obscured.value || rate.stale()) lastRate.value = undefined
  rate.reset()
  fps.value = undefined
}
function sampleRate() {
  if (!ready.value || paused.value || disposed) return
  if (rate.stale()) stats.interrupt()
  fps.value = lastRate.value = rate.sample()
}
watch(() => !pageVisible.value || !props.visible ? "hidden" : props.obstructed || props.panelOpen || pane.modal ? "panel" :
  pane.covered ? "overlay" : pane.clipped ? "clipped" : "clear",
  state => stats.cover(state), { flush: "sync" })
function snapshot() { return stats.snapshot(diagnostics.value.fps) }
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
  target?.remove?.()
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
}, (mode, wasBound, rejectedOverlay) => {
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
    if (rejectedOverlay) {
      // Do not retry a rejected clip on every layout. Unclipped DX12 may still work.
      overlayFallback()
    } else {
      pane.disabled = true
      pane.covered = false
      reason(t("rdp.nativeFailed"))
    }
  }
  const firstCanvas = switchingFrame
  switchingFrame = undefined
  if (!width.value || !shown.value || props.relay) return
  if (mode === "native") {
    const first = pendingPresentation
    pendingPresentation = undefined
    if (first) {
      nativePresented(first.event, first.owner)
      if (first.delta) nativePresented(first.delta, first.owner)
    }
    if (!ready.value) awaitNativeFrame()
  } else if (firstCanvas) void accept(firstCanvas.data, firstCanvas.start)
  else if (!wasBound) refresh()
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
  if (!paused.value) stats.native(event.perf)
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
function overlayFallback() {
  overlayFailed = !!props.floatingTools
  pane.covered = overlayFailed
  reason(t("rdp.graphicsFallback_overlay"))
  if (!overlayFailed) queueLayout()
}
function nativeFallback(detail?: unknown) {
  if (!native.reserved || disposed) return
  if (detail === "overlay") {
    // The WS notification and the IPC rejection refer to the same layout.
    // A late notice must not retire a restored, unclipped surface.
    if (!props.floatingTools || !props.overlayPanel || pane.disabled || overlayFailed) return
    overlayFallback()
    void native.detach()
    return
  }
  pane.disabled = true
  pane.covered = false
  const key = nativeReason(detail)
  if (key) reason(t("rdp." + key))
  void native.detach()
}
function modalOpen() {
  const picture = canvas.value
  if (!picture?.ownerDocument) return false
  const doc = picture.ownerDocument
  for (const node of doc.querySelectorAll('dialog:modal,[aria-modal="true"],.n-modal-mask,.n-drawer-mask,.qc-backdrop')) {
    if (node.contains(picture) || (doc.fullscreenElement?.contains(picture) &&
        !doc.fullscreenElement.contains(node) && !node.matches(":modal"))) continue
    if (node.getClientRects().length && getComputedStyle(node).visibility !== "hidden") return true
  }
  return false
}
function place(force = false, settled = false): Promise<void> {
  if (disposed || preview.value || !width.value || !shown.value ||
      props.obstructed || props.panelOpen || props.relay || !canvas.value || !viewport.value) {
    return native.detach()
  }
  const modal = modalOpen()
  if (modal && !pane.modal) blurPicture()
  pane.modal = modal
  if (modal) return native.detach()
  const tools = props.floatingTools && !overlayFailed ? props.overlayPanel : undefined
  const rect = props.floatingTools && !tools ? null : nativeRect(canvas.value, viewport.value, tools)
  // Window resize can run before ResizeObserver and Vue's fit styles.
  // Never postpone a real overlay (null) or an original-size scroll.
  if (!settled && rect === undefined && !props.original && native.reserved) {
    const clip = viewport.value.getBoundingClientRect()
    if (clip.width > 0 && clip.height > 0) {
      const binding = pane.binding, stamp = revision
      vw.value = clip.width
      vh.value = clip.height
      return nextTick().then(() => {
        if (!disposed && stamp === revision && binding === pane.binding) return place(force, true)
      })
    }
  }
  if (rect === null && !pane.covered && !props.confirmingCopy) emit("cancelClipboard")
  if (pane.covered || rect === null) layoutPointer()
  if (resizeDeferred) scheduleResize()
  pane.clipped = rect === undefined
  pane.covered = rect === null
  if (!rect || !pane.binding || pane.disabled) return native.detach()
  return native.place(pane.binding, rect, window.devicePixelRatio, force)
}
function queueLayout() {
  if (!layoutFrame && !disposed && width.value && !preview.value) {
    layoutFrame = requestAnimationFrame(() => {
      layoutFrame = 0
      layoutInput()
      if (enabled() && !native.reserved) pointerLayer?.layout()
      void place()
    })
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
  switchingFrame = undefined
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
  // Rust drops the surface on every resize, even for identical dimensions.
  // Fence the old IPC lifetime without detaching an already retired binding.
  const dropped = !!w && !fresh && !readOnly && native.reserved
  if (dropped) {
    clearTimeout(nativeTimer)
    native.retire()
    pane.binding = binding
  }
  if (!w || fresh || readOnly) leavePicture()
  awaitingInitial = initial && !binding && !readOnly && !props.relay
  initialFrame = undefined
  switchingFrame = undefined
  preview.value = readOnly
  invalidate()
  discardRenderer()
  canvas.value?.replaceChildren()
  pendingPresentation = undefined
  pane.clipped = pane.covered = pane.modal = false
  lastPath.value = ""
  lastRate.value = undefined
  if (fresh || !w) {
    imeAnchor = undefined
    if (input.value?.style) input.value.style.left = input.value.style.top = "0px"
    lastRequestedSize = ""
    stats = presentationStats()
    receivedFrame.value = false
    cursor = { epoch: 0, seq: 0, synced: false }
    webIndex = rebuilds = 0
    reasons.value = isTauri && w && !binding && !readOnly ? [t("rdp.canvasOnly")] : []
    pane.disabled = false
    overlayFailed = false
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
    const stamp = revision
    void nextTick(() => {
      if (disposed || stamp !== revision) return
      const layout = place()
      // A rejected layout owns its fallback in changed(). A clipped or
      // covered view can skip layout entirely and still needs a full frame.
      if (dropped) void layout.then(() => {
        if (stamp === revision && shown.value && !disposed && !props.relay &&
            !native.reserved && !drawing && !ready.value) refresh()
      })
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
    if (lastPath.value !== backend.value || rate.stale()) resetRate()
    stats.presented(native.active ? "native" : "canvas")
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

async function accept(data: ArrayBuffer, start = performance.now()) {
  if (native.switching && !disposed && shown.value && width.value && !props.relay) {
    // The socket can deliver the backend refresh before detach IPC resolves.
    try {
      const candidate = parseFrame(data, width.value, height.value, cursor)
      if (candidate?.full && (!switchingFrame || candidate.seq > switchingFrame.seq))
        switchingFrame = { data, start, seq: candidate.seq }
    } catch { /* Ignore invalid or stale deltas during the transition. */ }
    return
  }
  if (awaitingInitial && !disposed && !props.relay) {
    if (!shown.value) {
      initialFrame = { data, start }
      return
    }
    initialFrame = undefined
    awaitingInitial = false
  }
  if (disposed || !shown.value || !width.value || native.reserved || props.relay) return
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
    const drawStart = performance.now()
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
        await accept(data, start)
      } else if (preview.value) emit("failed")
      else rebuild()
      return
    }
    if (!current()) return
    if (canvas.value!.firstChild !== target) canvas.value!.replaceChildren(target)
    backend.value = renderer.name
    drawing = false
    if (!paused.value) {
      const end = performance.now()
      stats.canvasDraw(end - drawStart)
      stats.canvas(end - start)
    }
    send("ack", { seq: frame.seq })
    presented(frame.epoch, frame.seq)
  } catch {
    if (!current()) return
    if (++failures > 2) emit("failed")
    else refresh()
  }
}
let resizeDeferred = false
let lastRequestedSize = ""
function viewportTarget() { return Math.round(vw.value) + "x" + Math.round(vh.value) }
function calibrate(w: number, h: number) {
  void nextTick(() => {
    if (!enabled() || !props.dynamic || props.freezeSize || props.floatingTools ||
        viewportTarget() !== w + "x" + h) return
    lastRequestedSize = ""
    void place()
    scheduleResize()
  })
}
function scheduleResize() {
  clearTimeout(resizeTimer)
  resizeDeferred = false
  if (props.floatingTools || props.freezeSize) {
    lastRequestedSize = viewportTarget()
    return
  }
  if (!props.dynamic) lastRequestedSize = ""
  if (preview.value || !props.dynamic || !shown.value || !ready.value) return
  resizeTimer = window.setTimeout(() => {
    if (!ready.value || props.relay || props.floatingTools || props.freezeSize) return
    // A remote resize resets the keyboard. Leave the preedit intact.
    if (ime.composing || props.obstructed || props.panelOpen || pane.modal) { resizeDeferred = true; return }
    const w = Math.round(vw.value), h = Math.round(vh.value)
    if (!shown.value || !props.dynamic || !validSize(w, h)) return
    const target = w + "x" + h
    if (target === lastRequestedSize) return
    lastRequestedSize = target
    if (width.value !== w || height.value !== h) send("resize", { width: w, height: h })
  }, 300)
}
function visibility() {
  queueLayout()
  if (document.hidden) {
    blurPicture()
  }
  pageVisible.value = !document.hidden
}
watch(() => shown.value && !props.relay, value => {
  if (preview.value) return
  if (awaitingInitial && value) {
    if (initialFrame) void accept(initialFrame.data, initialFrame.start)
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
watch(() => [props.relay, props.obstructed, props.panelOpen], () => {
  if (props.relay || props.obstructed || props.panelOpen) {
    blurPicture()
    void native.detach()
  } else queueLayout()
}, { flush: "sync" })
watch(() => props.freezeSize, () => {
  clearTimeout(resizeTimer)
  resizeDeferred = false
  lastRequestedSize = viewportTarget()
}, { flush: "sync" })
watch(() => props.transientOverlay, () => {
  // Recheck the actual floating controls after Vue commits the sibling DOM.
  // A button in the letterbox needs no native surface change.
  void nextTick(() => place())
}, { flush: "post" })
watch(() => props.floatingTools, open => {
  // Switching renderers produces a fresh full frame, not a viewport resize.
  clearTimeout(resizeTimer)
  resizeDeferred = false
  lastRequestedSize = viewportTarget()
  if (open) {
    blurPicture()
    // v-show patches the sibling after the screen props. Measure only after that patch.
    if (props.overlayPanel) void nextTick(() => place())
    else void place()
  } else {
    overlayFailed = false
    queueLayout()
  }
}, { flush: "sync" })
watch(() => props.overlayPanel, (panel, _, cleanup) => {
  if (panel) {
    const geometry = new ResizeObserver(queueLayout)
    geometry.observe(panel)
    cleanup(() => geometry.disconnect())
  }
  queueLayout()
}, { flush: "post", immediate: true })
watch(style, () => { queueLayout(); layoutPointer() }, { flush: "post" })
// Negotiation may finish while the viewport is already visible.
watch(() => props.dynamic, scheduleResize)
watch(() => props.nativePaused || !props.visible, paused => {
  if (paused) {
    if (pendingPresentation) pendingPresentation.owner = undefined
    cursorOffer = undefined
    blurPicture()
    native.pointer?.reset()
  }
}, { flush: "sync" })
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
    emit("viewportSize", Math.round(vw.value), Math.round(vh.value))
    queueLayout()
    scheduleResize()
  })
  observer.observe(viewport.value!)
  overlays = new MutationObserver(records => {
    // Cursor-only changes must not schedule a native layout or promotion.
    const pointerOnly = (node: Node) => node instanceof HTMLCanvasElement && node.className === "remote-cursor"
    if (records.some(r => r.type === "attributes" ? !pointerOnly(r.target) :
      ![...r.addedNodes, ...r.removedNodes].every(pointerOnly))) {
      // Stop capture before another input task can run ahead of the next RAF.
      if (shown.value && !pane.modal && modalOpen()) {
        pane.modal = true
        blurPicture()
        void native.detach()
      }
      queueLayout()
    }
  })
  overlays.observe(document.body, { childList: true, subtree: true, attributes: true,
    attributeFilter: ["class", "style", "open", "hidden", "inert", "aria-hidden", "aria-modal", "role"] })
  document.addEventListener("scroll", queueLayout, true)
  for (const event of ["transitionend", "transitioncancel", "animationend", "animationcancel", "toggle"])
    document.addEventListener(event, queueLayout, true)
  window.addEventListener("focus", queueLayout)
  document.addEventListener("fullscreenchange", queueLayout)
  window.addEventListener("resize", queueLayout)
  if (isTauri) {
    void import("@tauri-apps/api/window").then(({ getCurrentWindow }) => {
      const win = getCurrentWindow()
      const relayout = () => queueLayout()
      for (const listener of [win.onMoved(relayout), win.onScaleChanged(relayout), win.onResized(relayout)]) {
        void listener.then(stop => { if (disposed) stop(); else unlisten.push(stop) })
          .catch(() => nativeFallback("events"))
      }
    }).catch(() => nativeFallback("events"))
  }
  window.addEventListener("blur", blurPicture)
  document.addEventListener("visibilitychange", visibility)
  clock = window.setInterval(() => {
    sampleRate()
    // Some native window transitions produce neither a DOM mutation nor
    // transitionend. Recheck covered panes only, never request a frame here.
    if ((pane.covered || pane.modal) && shown.value && !props.obstructed && !props.panelOpen &&
        (!props.floatingTools || (props.overlayPanel && !overlayFailed))) queueLayout()
  }, 1000)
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
  for (const event of ["transitionend", "transitioncancel", "animationend", "animationcancel", "toggle"])
    document.removeEventListener(event, queueLayout, true)
  window.removeEventListener("focus", queueLayout)
  document.removeEventListener("fullscreenchange", queueLayout)
  window.removeEventListener("resize", queueLayout)
  for (const stop of unlisten) stop()
  observer.disconnect()
  clearInterval(clock)
  clearTimeout(resizeTimer)
  window.removeEventListener("blur", blurPicture)
  document.removeEventListener("visibilitychange", visibility)
})

function enabled() {
  return !disposed && !preview.value && ready.value && !pane.modal && !props.obstructed && !props.panelOpen &&
    !props.nativePaused && !props.relay && props.active && shown.value && !document.hidden && document.hasFocus()
}
function pictureHit(x: number, y: number) {
  const hit = document.elementFromPoint(x, y)
  if (hit === canvas.value) return true
  if (!buttons || !canvas.value) return false
  // Preserve clamped dragging in our own letterbox and outside the window,
  // but recheck the destination pixel at the edge for intervening controls.
  if (hit !== viewport.value && (hit || (x >= 0 && y >= 0 && x < window.innerWidth && y < window.innerHeight))) return false
  const box = canvas.value.getBoundingClientRect()
  return document.elementFromPoint(Math.max(box.left, Math.min(x, box.right - 1)),
    Math.max(box.top, Math.min(y, box.bottom - 1))) === canvas.value
}
function pointer(e: PointerEvent | WheelEvent) {
  const entered = performance.now()
  const start = e.timeStamp || entered
  if (!enabled()) return trackPointer(e)
  // Pointer capture retargets events even when the pointer has crossed a menu.
  if (!pictureHit(e.clientX, e.clientY)) {
    if (buttons) blurPicture()
    else leavePicture()
    return
  }
  const box = canvas.value!.getBoundingClientRect()
  trackPointer(e, box)
  const point = position(box, width.value, height.value, e.clientX, e.clientY, !!buttons)
  if (!point) return
  let flags = 0x800
  if ("deltaY" in e) {
    const horizontal = Math.abs(e.deltaX) > Math.abs(e.deltaY)
    const delta = horizontal ? e.deltaX : -e.deltaY
    if (!delta) return
    flags = (horizontal ? 0x400 : 0x200) | ((delta < 0 ? -120 : 120) & 511)
  } else {
    if (captured !== undefined && e.pointerId !== captured) return
    if (e.type === "pointerdown") {
      if (![0,1,2].includes(e.button)) return
      e.preventDefault()
      try { canvas.value!.setPointerCapture(e.pointerId) } catch { return }
      captured = e.pointerId
      // Wait for release so a drag never moves the IME anchor.
      if (e.isTrusted && e.button === 0 && !buttons && !ime.composing)
        clickStart = { x: e.clientX, y: e.clientY, id: e.pointerId }
      else if (!ime.composing) focusInput()
    }
    if (clickStart && (e.clientX !== clickStart.x || e.clientY !== clickStart.y ||
        (e.buttons & ~1))) clickStart = undefined
    if (e.type === "pointerup") finishClick(e, box)
    // Pointer Events report chord changes as pointermove until the last up.
    const next = captured === undefined || e.type === "pointerup" ? 0 :
      (e.buttons || (e.type === "pointerdown" ? ([1,4,2][e.button] ?? 0) :
        e.isTrusted && e.buttons === 0 ? 0 : buttons)) & 7
    // Capture can defer pointerleave until after the final button is released.
    if (props.boundaryEnabled && buttons && !next && document.elementFromPoint(e.clientX, e.clientY) !== canvas.value)
      emit("boundary", "cancel")
    if (buttons !== next) {
      pasteRevision++
      emit("cancelClipboard")
      const changed = buttons ^ next
      if (e.isTrusted && (changed & next & 2)) emit("remoteMenu")
      for (const down of [false, true]) {
        for (const [mask, flag] of [[1,0x1000],[2,0x2000],[4,0x4000]] as const) {
          if ((changed & mask) && !!(next & mask) === down)
            send("mouse", { ...point, flags: flag | (down ? 0x8000 : 0) }, start, e.isTrusted)
        }
      }
      if (!!buttons !== !!next) emit("pictureDrag", !!next)
      buttons = next
      if (!next) captured = undefined
      return
    }
    if (e.type !== "pointermove") return
  }
  if (flags === 0x800) {
    latestMove = { ...point, flags }
    moveClientX = e.clientX
    moveClientY = e.clientY
    sampledAt = start
    enteredAt = entered
    sampledUser = e.isTrusted
    // Dispatch each browser pointermove immediately. Never wait for another
    // timer/frame on a writable socket, especially during a drag.
    flushMove(false)
  } else send("mouse", { ...point, flags }, start, e.isTrusted)
}
function lostCapture(e: PointerEvent) {
  if (captured === e.pointerId) blurPicture()
}
function remotePasteActive() {
  return typeof props.remotePaste === "function" ? props.remotePaste() : props.remotePaste
}
function key(e: KeyboardEvent) {
  if (!enabled() || document.activeElement !== input.value) return
  const down = e.type === "keydown"
  if (e.code === "KeyV" && deferredV) {
    if (!down) deferredV = false
    e.preventDefault()
    return
  }
  if (!down && e.code === "KeyV" && expectingPaste) {
    endBrowserPaste()
    emit("paste", null)
    e.preventDefault()
    return
  }
  if (down && (!localIme.value || (!e.isComposing && e.keyCode !== 229))) {
    ime.nextEdit()
    const ctrl = e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey
    const revision = ++pasteRevision
    if (ctrl && e.code === "KeyV" && e.isTrusted && !e.repeat && props.deferPaste?.(() => {
      if (revision !== pasteRevision || !pasteFocused() || buttons ||
          [...keys].some(code => code !== "ControlLeft" && code !== "ControlRight")) return
      pasteRevision++
      const held = keys.size > 0
      if (!held) send("key", scan("ControlLeft", true))
      send("key", scan("KeyV", true))
      send("key", scan("KeyV", false))
      if (!held) send("key", scan("ControlLeft", false))
    }, () => revision === pasteRevision && !buttons &&
        [...keys].every(code => code === "ControlLeft" || code === "ControlRight"))) {
      endBrowserPaste()
      emit("cancelClipboard")
      deferredV = true
      e.preventDefault()
      return
    }
    if (ctrl && e.code === "KeyV" && props.pasteText && !remotePasteActive() && !props.nativePaused && e.isTrusted) {
      // The browser provides a fresh snapshot synchronously in a trusted paste
      // event. Never race a CLIPRDR format announcement with a raw remote V.
      expectingPaste = true
      // Allow only this trusted browser paste through the remote-mode read-only field.
      if (input.value) input.value.readOnly = false
      return
    }
    if (ctrl && ["KeyC", "KeyX", "Insert"].includes(e.code) && e.isTrusted && !e.repeat) emit("copying")
    else if (e.isTrusted && !e.repeat && (e.code === "ContextMenu" || (e.shiftKey && e.code === "F10")))
      emit("remoteMenu")
    else if (!e.repeat && !e.code.startsWith("Control") && !(props.confirmingCopy && e.code.startsWith("Alt")))
      emit("cancelClipboard")
  }
  if (localIme.value && down && (e.isComposing || e.keyCode === 229 ||
    (!e.ctrlKey && !e.metaKey && !e.altKey && (e.key.length === 1 || e.key === "Dead" || e.key === "Shift")))) return
  e.preventDefault()
  const payload = scan(e.code, down)
  if (!payload || (!down && !keys.has(e.code))) return
  if (down) keys.add(e.code)
  else keys.delete(e.code)
  send("key", payload, e.timeStamp || performance.now(), e.isTrusted)
}
function paste(event: ClipboardEvent) {
  const requested = expectingPaste
  endBrowserPaste()
  if (deferredV || (!localIme.value && !requested)) return
  if (event.isTrusted && props.pasteText && !remotePasteActive() && !props.nativePaused && enabled() && document.activeElement === input.value) {
    if (latestMove) flushMove()
    emit("paste", event.clipboardData)
  }
}
function releaseKeys() {
  if (!keys.size && !buttons) send("releaseAll")
  release()
}
function focusInput() {
  if (!enabled() || modalOpen()) return
  layoutInput()
  if (document.activeElement !== input.value) input.value?.focus({ preventScroll: true })
}
function pasteFocused() {
  return !disposed && !props.nativePaused && enabled() && !!input.value && document.activeElement === input.value &&
    !!canvas.value && !!viewport.value && !modalOpen()
}
function toggleIme() {
  release()
  emit("cancelClipboard")
  localIme.value = !localIme.value
  if (input.value) input.value.readOnly = !localIme.value
}
function finishComposition(e: CompositionEvent) {
  ime.end(e.data)
  if (input.value) input.value.value = ""
  if (resizeDeferred) scheduleResize()
}
function commit(e: Event) {
  const { isComposing, inputType } = e as InputEvent
  const field = input.value
  if (!field) return
  if (!inputType?.startsWith("insertFromPaste")) ime.input(field.value, isComposing, inputType)
  if (!isComposing || !canCommit()) field.value = ""
}
function combo(action: "secure" | "lock" = "secure") {
  if (!enabled() || modalOpen()) return
  release()
  const chord = action === "lock" ? ["MetaLeft", "KeyL"] : ["ControlLeft", "AltLeft", "Delete"]
  for (const code of chord) send("key", scan(code, true))
  for (const code of chord.reverse()) send("key", scan(code, false))
}
defineExpose({ snapshot, statusText, combo, releaseKeys, localIme, toggleIme, focusInput, accept, reset, bindNative, activate, refresh, release, remoteCursor, backend, reasons, diagnostics, nativePresented, nativeCursor, nativeFallback, retireNative,
  pasteFocused, calibrate, detachNative: () => native.detach() })
</script>

<template>
  <div class="screen">
    <div ref="viewport" class="viewport" :class="{ fit: !original }" @scroll="layoutPointer">
      <div
        ref="canvas" class="picture" :style="style" @pointerdown="pointer" @pointermove="pointer"
        @pointerenter="crossPicture($event, true)" @pointerleave="crossPicture($event, false)"
        @pointerup.prevent="pointer" @pointercancel="blurPicture" @lostpointercapture="lostCapture"
        @contextmenu.prevent.stop @wheel.prevent="pointer" />
    </div>
    <textarea
        ref="input" class="keyboard" :aria-label="t('rdp.title')" spellcheck="false"
        :readonly="!localIme" :inputmode="localIme ? 'text' : 'none'"
        autocomplete="off" autocorrect="off" autocapitalize="off" @keydown.stop="key" @keyup.stop="key"
        @compositionstart="ime.start()" @compositionend="finishComposition"
        @paste.prevent.stop="paste" @input="commit" @blur="blurPicture" />
  </div>
</template>

<style scoped>
.screen { position: relative; flex: 1; display: flex; flex-direction: column; min-height: 0; min-width: 0; overflow: hidden; }
.viewport { position: relative; flex: 1; min-height: 0; overflow: auto; display: flex; background: #f1f3f5; }
.viewport.fit { overflow: hidden; }
.picture :deep(canvas) { width: 100%; height: 100%; display: block; pointer-events: none; }
.picture { position: relative; overflow: hidden; display: block; margin: auto; flex: none; touch-action: none; max-width: none; }
.picture[data-remote-pointer], .picture[data-native-pointer] { cursor: none; }
.picture :deep(canvas.remote-cursor) { position: absolute; left: 0; top: 0; image-rendering: pixelated; }
.picture :deep(canvas.remote-cursor[hidden]) { display: none; }
.keyboard { position: absolute; top: 0; left: 0; opacity: 0; pointer-events: none; width: 1px; height: 1px;
  line-height: 1px; padding: 0; border: 0; margin: 0; resize: none; overflow: hidden; }
</style>
