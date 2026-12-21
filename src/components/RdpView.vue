<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from "vue"
import { useI18n } from "vue-i18n"
import { useHostStore } from "@/stores/hosts"
import { getHost } from "@/api/hosts"
import { rdp, streamUrl, type RdpControl, type RdpCapabilities } from "@/api/rdp"
import { capabilityReason, type ControlLink } from "@/utils/rdpDiagnostics"
import { isWeb } from "@/utils/platform"
import { copyText, pasteText } from "@/utils/clipboard"
import { defaultProfile, validSize, rdpEnvelope, attachTicket, readEvent, sharingRequest, textGrant } from "@/utils/rdp"
import { openRdpWindow, pairRdpWindow, rdpRendezvous } from "@/utils/newWindow"
import type { Host, TerminalTab } from "@/types"
import RdpScreen from "./RdpScreen.vue"
import { takeOsDrop } from "@/composables/useFileDropBridge"
import RdpFiles from "./RdpFiles.vue"
import { createDirectoryMapping, mappingPermission, mappingSupport, type MappingMode, type MappingStage } from "@/utils/rdpDirectoryMapping"
import { initialChannels, mergeChannels, type ChannelState } from "@/utils/rdpChannels"
import { createFileClipboard, fileDirections, fileSupport, fileOutbound, filePermission, fileGrant, type FileDirection, type FileClipboardState, type FileGrants } from "@/utils/rdpFileClipboard"

const props = defineProps<{ hostId: number; active: boolean; visible: boolean; restored?: boolean; standalone?: boolean; obstructed?: boolean }>()
const emit = defineEmits<{ status: [status: NonNullable<TerminalTab["status"]>]; edit: [host: Host] }>()
const { t } = useI18n()
const root = ref<HTMLElement>()
const screen = ref<InstanceType<typeof RdpScreen>>()
const files = ref<InstanceType<typeof RdpFiles>>()
const host = ref<Host>()
const hostStore = useHostStore()
const caps = ref<RdpCapabilities>()
const control = shallowRef<RdpControl>()
// The file panel captures its owner at mount. Never put secrets into Vue keys.
const filesRevision = ref(0)
const directional = computed(() => caps.value?.clipboardDirections === true)
const fileSupportV1 = computed(() => fileSupport(!isWeb, caps.value))
const hasFileClip = computed(() => fileDirections.some(d => fileSupportV1.value[d]))
const fileClipHint = computed(() => {
  const missing = fileDirections.find(direction => !fileSupportV1.value[direction])
  if (!hasFileClip.value || !missing) return ""
  const unavailable = t("rdp.fileClipUnavailable_" + missing)
  return caps.value?.fileTransfer === true ? unavailable + " " + t("rdp.fileClipExchange") : unavailable
})
const fileGrants = ref<FileGrants>({ toRemote: false, fromRemote: false })
const filePeer = ref<Record<FileDirection, ChannelState> & { canAttempt: boolean }>({ toRemote: "unknown", fromRemote: "unknown", canAttempt: false })
const fileState = shallowRef<FileClipboardState>({ stage: "idle" })
const updating = ref(false)
const profile = ref(defaultProfile())
const password = ref("")
const phase = ref("loading")
const detail = ref("")
const notice = ref("")
const panel = ref("")
const panelBody = ref<HTMLElement>()
const synced = ref(false)
const drive = ref(false), toRemote = ref(false), fromRemote = ref(false)
const outbound = ref(""), inbound = ref("")
const remote = ref(initialChannels())
const driveBlocked = computed(() => remote.value.fileTransfer === "denied")
const driveConfirmed = ref(false)
const sessionDrive = ref(false)
const driveStatus = computed(() => remote.value.fileTransfer === "allowed" && !driveConfirmed.value
  ? "unknown" : remote.value.fileTransfer)
const textBlocked = computed(() => remote.value.textClipboard === "denied")
const sharingState = (state: ChannelState) => t("rdp." + (state === "denied" ? "remoteDenied" : state))
const original = ref(false)
const moved = ref(false), pairing = ref(false)
const size = ref({ width: 0, height: 0 })
interface Certificate {
  host: string; port: number; fingerprint: string; subject: string; issuer: string
  changed: boolean; pinEligible?: boolean; validFrom?: string | null; validTo?: string | null
}
const cert = ref<Certificate>()
// Only controls the manual save option. Rust owns trust and storage.
function canRemember(c: Certificate, now: number) {
  function utc(value?: string | null) {
    if (typeof value !== "string" || value.length !== 20 || !value.endsWith("Z")) return NaN
    const time = Date.parse(value)
    return Number.isFinite(time) && new Date(time).toISOString() === value.slice(0, -1) + ".000Z" ? time : NaN
  }
  return c.pinEligible === true && utc(c.validFrom) <= now && now < utc(c.validTo) &&
    [c.subject, c.issuer].every(name => typeof name === "string" && name.trim() && !/\p{Cc}/u.test(name))
}
const certificateTime = ref(Date.now())
watch(cert, (current, _, cleanup) => {
  if (!current) return
  certificateTime.value = Date.now()
  const timer = window.setInterval(() => { certificateTime.value = Date.now() }, 1000)
  cleanup(() => clearInterval(timer))
})
const direct = computed(() => caps.value?.handover === true)
// Both windows must agree on identity even when their GPU probes disagree.
const desktopDirect = computed(() => !isWeb && direct.value)
const nativeWindow = computed(() => desktopDirect.value && caps.value?.nativeWindow === true &&
  Array.isArray(caps.value.renderers) && caps.value.renderers.includes("native-wgpu"))
let pairedDesktopId: string | undefined
const preview = ref(false)
const resizeEnabled = computed(() => !!control.value && !pairing.value && !preview.value && !moved.value &&
  caps.value?.dynamicResolution !== false && profile.value.dynamic_resolution === true &&
  remote.value.dynamicResolution === "allowed")
const legacyRelay = computed(() => !direct.value && !props.standalone && (pairing.value || moved.value))
const showing = computed(() => props.visible && (!moved.value || preview.value))
const interactive = computed(() => props.active && (!direct.value ? !pairing.value : !!control.value) && showing.value && phase.value === "online" && !panel.value)
const live = computed(() => ["online","waiting"].includes(phase.value))
let url = "", viewId = "", requestId = 0, attempt = 0, timeout = 0, expiry = 0
let sid = "", generation = 1, previewAck = false
let rendezvous: BroadcastChannel | undefined
const link = ref<ControlLink>("socketClosed")
const display = computed(() => screen.value?.diagnostics)
let socket: WebSocket | undefined
let channel: BroadcastChannel | undefined
let cancelOpen: (() => void) | undefined
let heartbeat = 0, lastSeen = 0, handoverTimeout = 0, pairRevision = 0
let disposed = false
// A transport close alone proves neither revocation nor server cleanup.
interface FileRevocation { closed: boolean; explicit?: boolean; closeOnFailure?: boolean; mapping?: "bindFailed" | "revoke" }
let revocation: FileRevocation | undefined
let revokeInterrupted = false

const mappingCaps = computed(() => mappingSupport(!isWeb, caps.value))
const mappingMode = ref<MappingMode>("readOnly")
const mappingStage = ref<MappingStage>("idle")
const mapping = createDirectoryMapping(stage => { mappingStage.value = stage })
const boundMode = ref<MappingMode | "unverified">()
const mappingPeer = ref<ChannelState>("unknown")
let mappingRevision = 0
function resetMapping() {
  mappingRevision++
  mapping.clear()
  mappingMode.value = "readOnly"
}
function mappingActive() {
  return !disposed && props.active && props.visible && !props.obstructed && !document.hidden &&
    pathVisible.value && fileFocused.value && document.hasFocus()
}
function canChooseMapping() {
  return !props.standalone && mappingActive() && phase.value === "credentials" &&
    host.value?.id === props.hostId && host.value.protocol === "rdp" && mappingCaps.value[mappingMode.value] === true
}
function chooseMapping() {
  if (!canChooseMapping() || mappingStage.value === "choosing") return
  mappingRevision++
  return mapping.choose(props.hostId, mappingMode.value)
}
// A native picker temporarily takes focus. Only invalidate on changes to
// the actual tab, destination or authority, never on window blur alone.
watch([() => props.hostId, () => props.active, () => props.visible, () => props.obstructed,
  () => host.value?.id, () => host.value?.addr, () => host.value?.port, () => host.value?.username,
  () => mappingCaps.value.readOnly, () => mappingCaps.value.readWrite], resetMapping, { flush: "sync" })
watch(mappingMode, () => { mappingRevision++; mapping.clear() }, { flush: "sync" })
watch(mappingCaps, supported => {
  const mode = boundMode.value
  if (mode && mode !== "unverified" && !supported[mode]) {
    // Losing evidence does not change the scope already bound by the host.
    boundMode.value = "unverified"
    mappingPeer.value = "unknown"
  }
}, { flush: "sync" })

watch(phase, value => {
  const status = ["error","revokeUnknown"].includes(value) ? "error" : ["closed","detached"].includes(value) ? "closed"
    : value === "online" ? "connected" : "connecting"
  emit("status", status)
}, { immediate: true })

watch(() => hostStore.findHost(props.hostId), saved => {
  if (saved && phase.value === "credentials" && saved !== host.value) {
    password.value = ""
    if (saved.protocol !== "rdp") { fail(t("rdp.protocol")); return }
    host.value = saved
    profile.value = { ...defaultProfile(), ...saved.rdp_profile }
    original.value = profile.value.scale === "original"
  }
})
watch(() => hostStore.findHost(props.hostId), resetMapping, { flush: "sync" })

function deadline(ms: number) {
  clearTimeout(timeout)
  timeout = ms ? window.setTimeout(() => fail(t("rdp.timeout")), ms) : 0
}
function describe(error: unknown) {
  const code = String(error).match(/\bRDP_[A-Z0-9_]{1,64}\b/)?.[0] ?? ""
  if (code === "RDP_RUNTIME_UNAVAILABLE" || code === "RDP_HELPER_UNAVAILABLE" || code === "RDP_DISABLED")
    return t("rdp." + capabilityReason(code))
  if (/AUTH|PASSWORD|LOGON/.test(code)) return t("rdp.auth")
  if (/DENIED|DISABLED/.test(code)) return t("rdp.denied")
  return t("rdp.failed")
}
function clearBuffers() {
  mappingPeer.value = "unknown"
  resetFilePeer()
  driveConfirmed.value = false
  remote.value = initialChannels()
  updating.value = false
  password.value = inbound.value = outbound.value = ""
  cert.value = undefined
  panel.value = ""
  synced.value = false
  screen.value?.reset()
}
function clipboardAtRisk() {
  // A failed prepare can also be "check", but has no native reference.
  const { stage, offer } = fileState.value
  return (stage === "preparing" || !!offer) && fileController()
}
let confirmingEnd = false
function confirmSessionEnd(warning?: string) {
  if (confirmingEnd) return false
  const messages: string[] = []
  if (clipboardAtRisk()) messages.push(t("rdp.fileClipLoss"))
  if (warning) messages.push(t(warning))
  if (!messages.length) return true
  const owner = control.value, ws = socket, current = generation
  confirmingEnd = true
  try {
    return window.confirm(messages.join("\n\n")) && owner === control.value && ws === socket && current === generation
  } finally {
    confirmingEnd = false
    updateFileFocus()
  }
}
function canClose() {
  return confirmClose(false)
}
function confirmClose(changeSharing: boolean) {
  if (control.value && boundMode.value) return confirmSessionEnd("rdp.mappingWarning")
  if (control.value && (drive.value || moved.value))
    return confirmSessionEnd(files.value?.outstanding ? "rdp.transferLoss" : "rdp.loss")
  return confirmSessionEnd(changeSharing ? "rdp.restart" : undefined)
}
function protectExchange(event: BeforeUnloadEvent) {
  if (!control.value || (!drive.value && !boundMode.value && !clipboardAtRisk())) return
  event.preventDefault()
  event.returnValue = true
}
function teardown(remoteClosed = false) {
  attempt++
  resuming = false
  resetMapping()
  boundMode.value = undefined
  revocation = undefined
  revokeInterrupted = false
  if (control.value && remoteClosed) void files.value?.relinquish()
  else if (control.value) files.value?.cancelAll()
  deadline(0)
  clearTimeout(expiry)
  clearPair()
  preview.value = previewAck = false
  endChannel()
  clearBuffers()
  const old = control.value
  control.value = undefined
  socket?.close()
  socket = undefined
  link.value = "socketClosed"
  sid = ""
  generation = 1
  sessionDrive.value = drive.value = toRemote.value = fromRemote.value = false
  fileGrants.value = { toRemote: false, fromRemote: false }
  if (old && !remoteClosed) {
    const stamp = attempt
    void confirmedClose(old).catch(() => { if (attempt === stamp) notice.value = t("rdp.closeFailed") })
  }
}
function disconnect() {
  if (revocation) {
    if (phase.value === "revokeUnknown" && canClose()) return closeAfterRevoke(revocation)
    return
  }
  if (direct.value && moved.value && !control.value) { requestReturn(); return }
  if (!canClose()) return
  if (control.value) return closeControlledSession()
  teardown()
  phase.value = "closed"
}
function fail(message: string) {
  if (revocation) return
  if (preview.value && !control.value) { handoverFailed(); return }
  teardown(!!props.standalone && direct.value)
  phase.value = "error"
  detail.value = message
}

function canResume() { return phase.value === "detached" || resuming }
function reopen() {
  if (phase.value === "detached") return resume()
  if (phase.value === "closed") return reconnect()
}
function reconnect() {
  if (phase.value === "detached") return resume()
  if (resuming) return
  return restartSession(false)
}
async function restartSession(changeSharing: boolean) {
  if (revocation) return
  if (direct.value && moved.value && !control.value) { requestReturn(); return }
  if (props.standalone || !confirmClose(changeSharing)) return
  if (control.value) {
    const previous = attempt
    if (!await closeControlledSession() || disposed || attempt !== previous + 1) return
  }
  teardown()
  const stamp = attempt
  phase.value = "loading"
  notice.value = detail.value = ""
  try {
    if (isWeb && location.protocol !== "https:") return fail(t("rdp.secure"))
    url = await streamUrl()
    if (stamp !== attempt) return
    const saved = await getHost(props.hostId)
    if (stamp !== attempt) return
    host.value = saved
    if (saved.protocol !== "rdp") return fail(t("rdp.protocol"))
    profile.value = { ...defaultProfile(), ...saved.rdp_profile }
    original.value = profile.value.scale === "original"
    const features = await rdp.capabilities()
    if (stamp !== attempt) return
    caps.value = features
    if (!features.available) return fail(t("rdp." + capabilityReason(features.reason)))
    if (!features.renderers.some(value => /^canvas[ -]?2d$/i.test(value) || (!isWeb && value === "native-wgpu"))) return fail(t("rdp.noCanvas"))
    phase.value = "credentials"
  } catch (error) { if (stamp === attempt) fail(describe(error)) }
}

async function login() {
  if (phase.value !== "credentials") return
  if (mappingStage.value === "choosing" || mappingStage.value === "binding") return
  const mode = mappingStage.value === "selected" ? mappingMode.value : undefined
  if (mode && !canChooseMapping()) return
  const target = props.hostId, revision = mappingRevision
  const current = () => revision === mappingRevision && target === props.hostId &&
    mode !== undefined && mappingMode.value === mode && mappingCaps.value[mode] === true &&
    host.value?.id === target && phase.value === "connecting" && mappingActive()
  const stamp = attempt
  const { width, height } = profile.value
  if (!validSize(width, height)) { detail.value = t("rdp.invalidSize"); return }
  phase.value = "connecting"
  detail.value = ""
  try {
    const requested = sharingRequest(directional.value, drive.value, toRemote.value, fromRemote.value, {
      toRemote: fileSupportV1.value.toRemote && fileGrants.value.toRemote,
      fromRemote: fileSupportV1.value.fromRemote && fileGrants.value.fromRemote,
    })
    const pending = rdp.create({
      hostId: props.hostId, width, height, password: password.value || undefined,
      sharing: requested,
    })
    password.value = ""
    const created = await pending
    if (stamp !== attempt) { await rdp.close(created); return }
    if (mode) {
      const bound = current() && await mapping.bind(created, target, mode)
      if (!bound || stamp !== attempt || !current()) {
        if (stamp !== attempt) { await rdp.close(created); return }
        resetMapping()
        boundMode.value = "unverified"
        control.value = { sid: created.sid, controlToken: created.controlToken }
        revocation = { closed: false, mapping: "bindFailed" }
        await closeAfterRevoke(revocation)
        return
      }
      boundMode.value = mode
    }
    sid = created.sid
    sessionDrive.value = requested.drive === true
    fileGrants.value = fileGrant(requested, fileSupportV1.value)
    generation = 1
    filesRevision.value++
    control.value = { sid, controlToken: created.controlToken }
    viewId = crypto.randomUUID()
    attach(created.ticket)
  } catch (error) {
    if (stamp !== attempt) return
    if (mode) resetMapping()
    if (String(error).includes("RDP_PASSWORD_REQUIRED")) {
      phase.value = "credentials"
      detail.value = t("rdp.required")
    } else fail(describe(error))
  }
}
function nativeBinding() {
  if (isWeb || preview.value || (direct.value && pairing.value) || !caps.value?.renderers.includes("native-wgpu") || !control.value) return
  if (props.standalone && (!nativeWindow.value || pairedDesktopId !== viewId)) return
  return { ...control.value, viewId }
}

function attach(ticket: string) {
  mappingPeer.value = "unknown"
  resetFilePeer()
  driveConfirmed.value = false
  remote.value = initialChannels()
  let firstFrame = attachTicket(ticket, viewId)
  const ws = new WebSocket(url)
  socket = ws
  link.value = "socketConnecting"
  ws.binaryType = "arraybuffer"
  deadline(10000)
  ws.onopen = () => {
    if (ws !== socket || revocation) return
    link.value = "socketOpen"
    ws.send(firstFrame)
    firstFrame = ""
    phase.value = "login"
    deadline(preview.value ? 15000 : 60000)
  }
  ws.onmessage = e => {
    if (ws !== socket) return
    if (e.data instanceof ArrayBuffer) {
      if (!live.value || (!control.value && !preview.value)) return
      if (channel) channel.postMessage(e.data)
      else void screen.value?.accept(e.data)
      return
    }
    let msg
    try { msg = readEvent(e.data, sid, viewId, generation) }
    catch { return } // A stale event cannot tear down the new owner.
    if (phase.value === "closing" && msg.type !== "closed") return
    try {
      const p = msg.payload
      if (revocation?.closed) return
      if (msg.type === "ownership") { ownership(p, msg.generation); return }
      if (revocation) {
        if (msg.type === "closed") {
          revocation.closed = true
          if (phase.value === "revokeUnknown") finishRevoke(false)
        }
        return
      }
      if (direct.value && msg.type === "handoverFailed") {
        if (pairing.value) handoverFailed()
        return
      }
      if (direct.value && msg.type === "ready" && p.preview === true) {
        if (control.value || (!moved.value && !preview.value) || !validSize(p.width, p.height)) return
        preview.value = pairing.value = true
        previewAck = false
        deadline(0)
        pairTimeout()
        size.value = { width: p.width, height: p.height }
        phase.value = "waiting"
        screen.value?.reset(p.width, p.height, true, undefined, true)
        return
      }
      if (!control.value && msg.type !== "closed" && !(preview.value && msg.type === "capabilities")) {
        if (preview.value && msg.type === "error") handoverFailed()
        return
      }
      switch (msg.type) {
        case "cursor":
          if (synced.value && showing.value && phase.value === "online" && !panel.value && !props.obstructed &&
              !pairing.value && !preview.value && !moved.value && !legacyRelay.value && !channel)
            screen.value?.remoteCursor(p)
          break
        case "certificate":
          if (!p.fingerprint || !p.host || !p.port) throw Error()
          reclaim(false)
          cert.value = p
          phase.value = "certificate"
          deadline(0)
          break
        case "ready":
        case "resize":
          if (!validSize(p.width, p.height)) throw Error()
          if (msg.type === "ready") {
            mappingPeer.value = "unknown"
            resetFilePeer()
          }
          deadline(0)
          size.value = { width: p.width, height: p.height }
          phase.value = "waiting"
          if (channel) channel.postMessage({ type: "size", ...size.value })
          else screen.value?.reset(p.width, p.height, msg.type === "ready", nativeBinding(), false, msg.type === "ready")
          break
        case "nativePresented":
          if (live.value && !channel) screen.value?.nativePresented(p, desktopDirect.value ? nativeBinding() : undefined)
          break
        case "nativeCursor": {
          if (!desktopDirect.value || pairing.value || moved.value || preview.value || channel ||
              !synced.value || !interactive.value || props.obstructed || ws.readyState !== WebSocket.OPEN) break
          const binding = nativeBinding()
          if (binding) screen.value?.nativeCursor(p, binding)
          break
        }
        case "nativeFallback":
          if (live.value && !channel) {
            if (p.reason === "handover" && direct.value && props.standalone) {
              // Rust dropped the surface before starting the home's preview.
              pairing.value = true
              pairTimeout()
              screen.value?.retireNative()
            } else screen.value?.nativeFallback(p.reason)
          }
          break
        case "capabilities":
          if (mappingController() && boundMode.value !== "unverified" && "directoryMapping" in p)
            mappingPeer.value = mappingPermission(p.directoryMapping)
          if (fileController()) updateFilePeer(p)
          remote.value = mergeChannels(remote.value, p)
          if (p.fileTransferState !== undefined || p.fileTransfer !== undefined) {
            driveConfirmed.value = p.fileTransferState === "allowed" && !!control.value && !preview.value && !moved.value && !pairing.value &&
              sessionDrive.value && drive.value === true && remote.value.fileTransfer === "allowed"
          }
          if (textBlocked.value) inbound.value = outbound.value = ""
          break
        case "fileWarning":
          if (Object.keys(p).length === 1 && live.value) {
            switch (p.code) {
              case "RDP_DRIVE_LIMIT": notice.value = t("rdp.quota"); break
              case "RDP_FILE_IO": notice.value = t("rdp.fileError"); break
              case "RDP_FILE_UNSAFE": notice.value = t("rdp.exchangeUnsafe"); break
              case "RDP_FILE_NOT_READY": notice.value = t("rdp.notReady"); break
            }
          }
          break
        case "fileClipboardEnded":
          if (fileController()) fileClip.ended(p)
          break
        case "clipboard":
          if (!textBlocked.value && fromRemote.value && typeof p.text === "string") inbound.value = p.text
          break
        case "error":
          if (live.value && /CLIPBOARD|DRIVE|RESIZE|REDIRECTION|UNICODE/.test(p.code)) notice.value = describe(p.code)
          else fail(describe(p.code))
          break
        case "closed":
          teardown(true)
          phase.value = "closed"
      }
    } catch { fail(t("rdp.failed")) }
  }
  ws.onclose = () => {
    if (ws !== socket) return
    socket = undefined
    link.value = "socketClosed"
    deadline(0)
    if (revocation) return
    clearPair()
    if (phase.value === "closing") { teardown(); phase.value = "closed"; return }
    if (!control.value) {
      teardown(true)
      phase.value = "closed"
      detail.value = t("rdp.handoverFailed")
      return
    }
    endChannel()
    // The guest may already be returning control through the server. Stop
    // using the old HTTP authority until resume proves it is still current.
    void files.value?.relinquish()
    clearBuffers()
    phase.value = "detached"
    expiry = window.setTimeout(() => {
      // A detached view may have lost ownership while its socket was down.
      teardown(true)
      phase.value = "error"
      detail.value = t("rdp.expired")
    }, 30000)
  }
}
let resuming = false
async function resume() {
  const c = control.value
  if (!c || phase.value !== "detached" || resuming) return
  resuming = true
  phase.value = "connecting"
  try {
    const current = generation
    const data = await rdp.ticket(c, viewId, current)
    if (c !== control.value || current !== generation || revocation) return
    if (data.generation !== undefined && data.generation !== current) throw Error()
    filesRevision.value++
    detail.value = ""
    attach(data.ticket)
    clearTimeout(expiry)
  } catch {
    if (c !== control.value || revocation) return
    // A previous socket may still be detaching, or a return preview pending.
    // Leave the grace timer running and never DELETE on a failed ticket.
    phase.value = "detached"
    detail.value = t("rdp.resumeRetry")
  } finally { if (c === control.value) resuming = false }
}
function localSend(type: string, payload: object) {
  if (props.standalone || !channel) send(type, payload)
}
function send(type: string, payload: object = {}) {
  if (revocation) return
  if (type === "resize" && !resizeEnabled.value) return
  if (props.standalone && !direct.value) { channel?.postMessage({ type, payload }); return }
  if (socket?.readyState !== WebSocket.OPEN) return
  if (!control.value) {
    if (!direct.value) return
    if (preview.value) {
      if (type !== "ack" || previewAck || phase.value !== "waiting") return
      previewAck = true
    } else if (!moved.value || type !== "reclaim") return
  } else {
    if (type === "clipboard" && (!toRemote.value || textBlocked.value)) return
    if (type === "reclaim" || (type === "return" && (!direct.value || !props.standalone))) return
    if (!["ack","refresh","releaseAll","certificateDecision","return"].includes(type) && phase.value !== "online") return
  }
  if (type === "mouse" && socket.bufferedAmount > 65536 && (payload as { flags: number }).flags === 0x800) return
  if (type === "refresh") {
    mappingPeer.value = "unknown"
    driveConfirmed.value = false
  }
  socket.send(rdpEnvelope(sid, viewId, ++requestId, type, payload, generation))
}
function decision(accept: boolean, remember = false) {
  if (phase.value !== "certificate" || !cert.value) return
  if (remember && (!accept || !canRemember(cert.value, Date.now()))) {
    certificateTime.value = Date.now()
    return
  }
  send("certificateDecision", { accept, remember })
  cert.value = undefined
  if (!accept) {
    // A rejection ends the helper. Let the server confirm closure before
    // falling back to DELETE, which races the normal session removal.
    phase.value = "closing"
    deadline(0)
    timeout = window.setTimeout(() => { teardown(); phase.value = "closed" }, 2000)
    return
  }
  phase.value = "login"
  deadline(60000)
}
function onSynced(ok: boolean) {
  synced.value = ok
  if (live.value && !preview.value && !moved.value && (!channel || props.standalone)) phase.value = ok ? "online" : "waiting"
}
function applyTextGrant(payload: Record<string, unknown>) {
  const grant = textGrant(payload, directional.value, !!props.standalone, toRemote.value, fromRemote.value)
  toRemote.value = grant.to
  fromRemote.value = grant.from
  if (!grant.to) outbound.value = ""
  if (!grant.from) inbound.value = ""
}
async function confirmedClose(owner: RdpControl) {
  const receipt = await rdp.close(owner)
  if (receipt?.closed !== true || Object.keys(receipt).length !== 1) throw Error()
}
type SharingReceipt = Awaited<ReturnType<typeof rdp.share>>
function validSharing(result: SharingReceipt, directions: boolean) {
  const { textClipboard, textToRemote, textFromRemote, fileClipboardToRemote, fileClipboardFromRemote } = result
  const filesOff = (fileClipboardToRemote === false && fileClipboardFromRemote === false) ||
    (fileClipboardToRemote === undefined && fileClipboardFromRemote === undefined)
  const textValid = (!directions && textToRemote === undefined && textFromRemote === undefined) ||
    (typeof textToRemote === "boolean" && typeof textFromRemote === "boolean" &&
      textClipboard === (textToRemote || textFromRemote))
  return filesOff && result.fileClipboard === false && textValid && typeof textClipboard === "boolean" &&
    typeof result.drive === "boolean" && typeof result.requiresReconnect === "boolean" &&
    typeof result.disconnected === "boolean" &&
    (result.reason == null || (result.requiresReconnect && result.reason === "RDP_RECONNECT_REQUIRED")) &&
    (!result.disconnected || (result.requiresReconnect && !result.drive && !textClipboard))
}
async function revokeText(direction: "to" | "from" | "both") {
  const owner = control.value
  const ws = socket
  const currentGeneration = generation
  const eligible = () => owner === control.value && ws === socket && currentGeneration === generation &&
    ws?.readyState === WebSocket.OPEN && live.value && !pairing.value && !updating.value &&
    (!fileDirections.some(d => fileGrants.value[d]) || (filePanelActive() && document.hasFocus()))
  if (props.standalone || !owner || !eligible() || (!directional.value && direction !== "both") ||
      !confirmSessionEnd("rdp.revokeWarning") || !eligible()) return
  const requested = sharingRequest(directional.value, drive.value,
    direction === "from" && toRemote.value, direction === "to" && fromRemote.value, fileGrants.value)
  if (requested.fileClipboard) return revokeAccess(owner, generation, requested)
  // Stop local clipboard access immediately, even if the response is lost.
  applyTextGrant(requested)
  updating.value = true
  const directions = directional.value
  const current = () => control.value === owner && socket === ws && generation === currentGeneration && !revocation
  try {
    const result = await rdp.share(owner, requested)
    if (!current()) return
    if (result.drive === false) {
      sessionDrive.value = false
      driveConfirmed.value = false
    }
    if (!validSharing(result, directions)) throw Error()
    if (result.disconnected === true) {
      teardown(true)
      phase.value = "closed"
      return
    }
    if (result.textClipboard !== requested.textClipboard ||
        (directions && (result.textToRemote !== requested.textToRemote || result.textFromRemote !== requested.textFromRemote)) ||
        (!directions && (result.textToRemote === true || result.textFromRemote === true))) throw Error()
    applyTextGrant({ ...result })
    notice.value = result.requiresReconnect || result.drive !== requested.drive ? t("rdp.reconnectShare") : ""
  } catch {
    if (current()) notice.value = t("rdp.sharingUnknown")
  } finally { if (current()) updating.value = false }
}
function reconnectSharing() {
  return restartSession(true)
}
// A preview can receive a capability snapshot. Only the current controller's
// replay may grant paths. Retire callbacks even across a same-tick reopen.
const pathRevision = ref(0)
const pathVisible = ref(false)
function updatePathVisibility() { pathVisible.value = !document.hidden }
const fileFocused = ref(false)
function updateFileFocus() {
  // A synchronous disconnect prompt can temporarily take focus. Recheck
  // actual focus on return without retiring the review on the prompt's blur.
  if (confirmingEnd) return
  fileFocused.value = document.hasFocus()
  if (!fileFocused.value && phase.value === "connecting" &&
      (mappingStage.value === "binding" || mappingStage.value === "selected")) resetMapping()
}
function mappingController() {
  const owner = control.value
  const mode = boundMode.value
  // An unverified mapping still needs a way to revoke the session.
  return !isWeb && !!mode && (mode === "unverified" || mappingCaps.value[mode]) && !disposed && live.value &&
    !!owner && owner.sid === sid && !!owner.controlToken?.trim() && socket?.readyState === WebSocket.OPEN &&
    !channel && !pairing.value && !moved.value && !preview.value && !revocation &&
    (!props.standalone || pairedDesktopId === viewId)
}
function mappingBound() {
  return mappingController() && (boundMode.value === "readOnly" || boundMode.value === "readWrite")
}
function mappingHint() {
  if (phase.value === "credentials" && !props.standalone && mappingCaps.value.readOnly)
    return t("rdp.mappingNames")
  if (panel.value !== "files" || !mappingBound()) return ""
  return mappingPeer.value === "allowed" ? t("rdp.mappingLocation") : t("rdp.mappingNames")
}
const mappingRevoker = computed(() => {
  const owner = control.value, ws = socket, current = generation
  const valid = () => mappingController() && mappingActive() && panel.value === "files" &&
    !updating.value && owner === control.value && ws === socket && current === generation
  if (!valid()) return
  return async () => {
    if (!valid() || !confirmSessionEnd("rdp.mappingWarning") || !valid()) return
    await closeControlledSession()
  }
})
function closeControlledSession() {
  const action: FileRevocation = boundMode.value ? { closed: false, mapping: "revoke" } : { closed: false, explicit: true }
  revocation = action
  deadline(0)
  clearTimeout(expiry)
  clearPair()
  files.value?.revoke()
  clearBuffers()
  notice.value = ""
  return closeAfterRevoke(action)
}
function fileController() {
  const owner = control.value
  return !disposed && hasFileClip.value && live.value && !!owner && owner.sid === sid && !!owner.controlToken?.trim() &&
    socket?.readyState === WebSocket.OPEN && !channel && !legacyRelay.value && !pairing.value && !moved.value &&
    !preview.value && !revocation && (!props.standalone || (desktopDirect.value && pairedDesktopId === viewId))
}
function filePanelVisible() {
  return fileController() && props.active && showing.value && !props.obstructed &&
    pathVisible.value && !document.hidden && panel.value === "clipboard" && phase.value === "online" &&
    synced.value && !updating.value
}
function filePanelActive() {
  return filePanelVisible() && fileFocused.value
}
function fileAllowed(direction: FileDirection) {
  return fileSupportV1.value[direction] && fileGrants.value[direction] && filePeer.value[direction] === "allowed"
}
function nativeCopyConfirmation(direction?: FileDirection) {
  return direction === "fromRemote" && desktopDirect.value && fileController() &&
    caps.value?.fileClipboardNativeCopyConfirmation === true && fileAllowed(direction)
}
function fileStageLabel(state: FileClipboardState) {
  if (nativeCopyConfirmation(state.direction)) {
    if (state.stage === "committing") return t("rdp.fileNativeReceiving")
    if (state.stage === "clipboardReady") return t("rdp.fileNativeReady")
  }
  return t("rdp.fileStage_" + state.stage)
}
function attemptEligible() {
  return desktopDirect.value && fileSupportV1.value.toRemote && fileGrants.value.toRemote === true && fileController()
}
function fileAttempt(direction: FileDirection) {
  return direction === "toRemote" && filePeer.value.toRemote === "unknown" && filePeer.value.canAttempt && attemptEligible()
}
function fileCanOperate(direction: FileDirection) {
  return fileAllowed(direction) || fileAttempt(direction)
}
const fileClip = createFileClipboard(direction => {
  const owner = control.value
  if (!owner || !filePanelActive() || !document.hasFocus() || !fileCanOperate(direction)) return
  return { sid: owner.sid, controlToken: owner.controlToken, viewId, generation }
}, state => { fileState.value = state })
const fileActionsRevision = ref(0)
function resetFilePeer() {
  filePeer.value = { toRemote: "unknown", fromRemote: "unknown", canAttempt: false }
  fileClip.reset()
}
function updateFilePeer(payload: Record<string, unknown>) {
  const outbound = fileOutbound(payload)
  const inbound = Object.hasOwn(payload, "fileClipboardFromRemote")
  if (!outbound && !inbound) return
  const previous = filePeer.value
  // Publish both fields together. A format ACK may promote an attempt to
  // allowed before the matching native commit receipt arrives.
  filePeer.value = {
    toRemote: outbound?.toRemote ?? previous.toRemote,
    canAttempt: outbound ? outbound.canAttempt && attemptEligible() : previous.canAttempt,
    fromRemote: inbound ? filePermission(payload.fileClipboardFromRemote) : previous.fromRemote,
  }
  // A button rendered for an allowed peer did not show the attempt warning.
  if (previous.toRemote === "allowed" && filePeer.value.canAttempt) fileActionsRevision.value++
  const direction = fileState.value.direction
  if (direction === "toRemote" && outbound) {
    // A new attempt cannot inherit an old permission or an earlier offer.
    if (!fileCanOperate(direction) || (fileAttempt(direction) && !previous.canAttempt)) fileClip.reset()
  } else if (direction === "fromRemote" && inbound && !fileAllowed(direction)) fileClip.reset()
}
watch(attemptEligible, eligible => {
  if (!eligible && filePeer.value.canAttempt) {
    filePeer.value.canAttempt = false
    if (fileState.value.direction === "toRemote") fileClip.reset()
  }
}, { flush: "sync" })
watch(filePanelVisible, active => {
  fileActionsRevision.value++
  if (!active) fileClip.leave()
}, { flush: "sync" })
watch(fileFocused, focused => {
  fileActionsRevision.value++
  fileClip.focusChanged(focused)
}, { flush: "sync" })
watch(() => nativeCopyConfirmation("fromRemote"), enabled => {
  fileActionsRevision.value++
  if (fileState.value.direction !== "fromRemote") return
  if (!enabled && fileState.value.stage === "clipboardReady") fileClip.reset()
  else fileClip.leave()
}, { flush: "sync" })
watch([control, pairing], () => {
  driveConfirmed.value = false
  resetFilePeer()
}, { flush: "sync" })
for (const direction of fileDirections) {
  watch(() => fileCanOperate(direction), operable => {
    fileActionsRevision.value++
    if (!operable && fileState.value.direction === direction) {
      if (!fileGrants.value[direction] || !fileSupportV1.value[direction] || filePeer.value[direction] === "denied")
        fileClip.reset()
      else fileClip.leave()
    }
  }, { flush: "sync" })
}
// Bind each button to this render, so a delayed click cannot confirm a new list.
function fileAction(action: "prepare" | "commit" | "cancel" | "revoke", direction?: FileDirection) {
  const snapshot = fileState.value, revision = fileActionsRevision.value
  const owner = control.value, ws = socket, current = generation
  const valid = () => revision === fileActionsRevision.value && snapshot === fileState.value &&
    owner === control.value && ws === socket && current === generation && filePanelActive() && document.hasFocus()
  return async () => {
    if (!valid() || !owner) return
    if (action === "cancel") return fileClip.cancel(snapshot)
    if (action === "commit") {
      if (snapshot.stage !== "review" || !snapshot.direction || !fileCanOperate(snapshot.direction)) return
      const nativeCopy = nativeCopyConfirmation(snapshot.direction)
      const prompt = nativeCopy ? "rdp.fileNativeConfirm" : fileAttempt(snapshot.direction) ? "rdp.fileAttemptConfirm" :
        snapshot.direction === "toRemote" ? "rdp.fileOfferConfirm" : "rdp.fileReceiveConfirm"
      if (window.confirm(t(prompt)) && valid()) return fileClip.commit(snapshot, nativeCopy)
      return
    }
    if (!direction || !fileGrants.value[direction]) return
    if (action === "prepare") return fileClip.prepare(direction)
    if (props.standalone || !confirmSessionEnd("rdp.fileClipRevokeWarning") || !valid()) return
    const remaining = { ...fileGrants.value, [direction]: false }
    return revokeAccess(owner, current, sharingRequest(directional.value, drive.value, toRemote.value, fromRemote.value, remaining))
  }
}
function managesFiles() {
  return !disposed && !props.standalone && props.active && props.visible && !props.obstructed &&
    fileFocused.value && pathVisible.value && !document.hidden && panel.value === "files" && phase.value === "online" &&
    drive.value && sessionDrive.value && !preview.value && !pairing.value && !moved.value &&
    !updating.value && !channel && !revocation
}
// Bind the button to the controller that rendered it, including across resume.
const fileRevoker = computed(() => {
  const owner = control.value, ws = socket, current = generation
  if (!managesFiles() || !owner?.sid || owner.sid !== sid || !owner.controlToken?.trim() ||
      !ws || ws.readyState !== WebSocket.OPEN) return
  const valid = () => managesFiles() && document.hasFocus() && owner === control.value &&
    owner.sid === sid && generation === current && ws === socket && ws.readyState === WebSocket.OPEN
  return async () => {
    if (!valid() || !confirmSessionEnd("rdp.revokeFilesWarning") || !valid()) return
    const request = sharingRequest(directional.value, false, toRemote.value, fromRemote.value, fileGrants.value)
    return revokeAccess(owner, current, request)
  }
})
async function revokeAccess(owner: RdpControl, current: number, request: ReturnType<typeof sharingRequest>) {
  const directions = directional.value
  const action: FileRevocation = { closed: false }
  revocation = action
  phase.value = "revokingFiles"
  fileGrants.value = { toRemote: false, fromRemote: false }
  sessionDrive.value = false
  notice.value = detail.value = ""
  files.value?.revoke()
  clearBuffers()
  let confirmed = false, failure: unknown
  try {
    const result = await rdp.share(owner, request)
    confirmed = validSharing(result, directions) && result.disconnected
  } catch (error) { failure = error }
  if (action.closeOnFailure) {
    // The tab was closed during PUT. Only finish its normal disconnect
    // when the server hasn't already acknowledged session termination.
    if (!confirmed && !action.closed && !cleanupPending(failure)) void rdp.close(owner).catch(() => {})
    return
  }
  if (revocation !== action || control.value !== owner || current !== generation) return
  if (confirmed) finishRevoke(true)
  else uncertainRevoke(action, failure)
}
function finishRevoke(cleaned: boolean) {
  const reason = revocation?.mapping
  teardown(true)
  phase.value = "closed"
  detail.value = !cleaned ? t("rdp.revokeCleanup") : reason === "bindFailed" ? t("rdp.mappingFailed")
    : reason === "revoke" ? t("rdp.mappingRevoked") : ""
}
function cleanupPending(error: unknown) {
  const message = error instanceof Error ? error.message : error
  return message === "conflict: RDP_CLEANUP_PENDING" || message === "RDP_CLEANUP_PENDING"
}
function uncertainRevoke(action: FileRevocation, error?: unknown) {
  if (action.closed || cleanupPending(error)) return finishRevoke(false)
  phase.value = "revokeUnknown"
  detail.value = t(action.mapping || boundMode.value ? "rdp.mappingUnknown" : action.explicit ? "rdp.closeFailed" : "rdp.revokeDisconnect")
}
async function closeAfterRevoke(action: FileRevocation) {
  const owner = control.value
  if (!owner || revocation !== action) return false
  phase.value = "disconnectingFiles"
  detail.value = ""
  try {
    await confirmedClose(owner)
    if (revocation !== action || owner !== control.value) return false
    finishRevoke(true)
    return true
  } catch (error) {
    if (revocation === action && owner === control.value) uncertainRevoke(action, error)
    return false
  }
}
const pathsAllowed = computed(() => sessionDrive.value && drive.value === true && driveConfirmed.value &&
  remote.value.fileTransfer === "allowed" && !!control.value && panel.value === "files" &&
  live.value && pathVisible.value && props.active && props.visible && !props.obstructed &&
  !preview.value && !pairing.value && !moved.value)
watch(pathsAllowed, () => { pathRevision.value++ }, { flush: "sync" })
const pathAccess = computed(() => {
  const revision = pathRevision.value
  const owner = control.value, ws = socket, current = generation
  if (!pathsAllowed.value || !owner?.sid || !owner.controlToken?.trim() || !ws) return
  return (candidate: RdpControl) => !disposed && !document.hidden && pathsAllowed.value && pathRevision.value === revision &&
    owner === candidate && owner === control.value && owner.sid === sid && current === generation &&
    ws === socket && ws.readyState === WebSocket.OPEN
})
function toggle(name: string) {
  screen.value?.release()
  panel.value = panel.value === name ? "" : name
  if (panel.value && panelBody.value) panelBody.value.scrollTop = 0
}
// Invalidate synchronously: close/reopen and edit/undo can finish in one tick.
let clipRevision = 0
function invalidateClip() { clipRevision++ }
watch([control, panel, phase, synced, pairing, preview, moved, updating, textBlocked,
  toRemote, fromRemote, outbound, () => props.active, () => props.visible, () => props.obstructed],
  invalidateClip, { flush: "sync" })
function clipAllowed(read: boolean) {
  return !disposed && props.active && showing.value && !props.obstructed && !document.hidden && document.hasFocus() &&
    panel.value === "clipboard" && phase.value === "online" && synced.value && !!control.value &&
    socket?.readyState === WebSocket.OPEN && !pairing.value && !preview.value && !moved.value &&
    !updating.value && !textBlocked.value && (read ? toRemote.value : fromRemote.value)
}
async function clip(read: boolean) {
  if (!clipAllowed(read) || (!read && !inbound.value)) return
  const revision = ++clipRevision
  const owner = control.value
  const ws = socket
  const current = () => revision === clipRevision && owner === control.value && ws === socket && clipAllowed(read)
  try {
    if (read) {
      const text = await pasteText()
      if (current()) outbound.value = text
    } else await copyText(inbound.value)
  } catch {
    if (current()) notice.value = t("rdp.manual")
  }
}
function sendText() {
  invalidateClip()
  if (!clipAllowed(true) || !outbound.value) return
  if (new TextEncoder().encode(outbound.value).length > 131072) { notice.value = t("rdp.tooLarge"); return }
  send("clipboard", { text: outbound.value })
  outbound.value = ""
}
async function fullscreen() {
  try {
    if (document.fullscreenElement) await document.exitFullscreen()
    else await root.value?.requestFullscreen()
  } catch { notice.value = t("rdp.unsupported") }
}
// Child props update on render. Retire a picker synchronously even when
// denial and restoration (or close and reopen) happen in the same tick.
const uploadOwner = computed(() => panel.value === "files" && live.value && drive.value && sessionDrive.value &&
  !driveBlocked.value && !pairing.value && !moved.value && !preview.value &&
  props.active && props.visible && !props.obstructed ? control.value : undefined)
watch(uploadOwner, (_, previous) => {
  if (previous) files.value?.invalidateSelection?.()
}, { flush: "sync" })
function selectionAccess(owner: RdpControl) {
  return !disposed && owner === uploadOwner.value && !!owner.sid && owner.sid === sid &&
    !!owner.controlToken?.trim() && socket?.readyState === WebSocket.OPEN
}
function allowDrop() {
  if (disposed || !props.active || !props.visible || props.obstructed || pairing.value || moved.value || preview.value ||
      phase.value !== "online" || (panel.value && panel.value !== "files")) return false
  if (props.standalone && !direct.value) { notice.value = t("rdp.moved"); return false }
  if (!control.value) return false
  if (driveBlocked.value) {
    if (!panel.value) toggle("files")
    return false
  }
  if (!drive.value || !sessionDrive.value || !files.value) { notice.value = t("rdp.reconnectShare"); return false }
  if (!panel.value) toggle("files")
  return true
}
function reserveDrop() {
  if (!allowDrop()) return
  const owner = control.value, destination = files.value, ws = socket, current = generation
  if (!owner || !destination || !selectionAccess(owner)) return
  const valid = destination.reserveDrop()
  if (!valid) return
  return () => selectionAccess(owner) && socket === ws && current === generation && phase.value === "online" &&
    destination === files.value && valid() ? destination : undefined
}
async function nativeDrop(event: Event) {
  const paths = takeOsDrop(event)
  if (isWeb || !paths) { notice.value = t("rdp.usePicker"); return }
  const current = reserveDrop()
  if (!current) return
  await nextTick()
  current()?.offerLocal(paths)
}
async function drop(e: DragEvent) {
  if (!isWeb || !e.dataTransfer) return
  const current = reserveDrop()
  if (!current) return
  // DataTransfer is protected once the drop handler yields.
  let selected: File[] = [], entries: (FileSystemEntry | null | undefined)[] = []
  try {
    selected = Array.from(e.dataTransfer.files)
    entries = Array.from(e.dataTransfer.items ?? []).filter(item => item.kind !== "string")
      .map(item => item.webkitGetAsEntry?.())
  } catch { selected = [] }
  await nextTick()
  const destination = current()
  if (!destination) return
  // Without entry metadata a directory can look like an untyped empty file.
  if (!selected.length || selected.some(file => !file) || (entries.length && entries.length !== selected.length))
    notice.value = t("rdp.useFolder")
  else if (entries.length && entries.every((item): item is FileSystemEntry => !!item)) {
    await destination.dropEntries(entries)
  } else if (entries.some(Boolean) || selected.some(file => !file.size && !file.type))
    notice.value = t("rdp.useFolder")
  else destination.addFiles(selected)
}
function clearPair() {
  pairRevision++
  clearTimeout(handoverTimeout)
  rendezvous?.close()
  rendezvous = undefined
  pairing.value = false
  cancelOpen?.()
  cancelOpen = undefined
}

function handoverFailed() {
  clearPair()
  if (preview.value && !control.value) {
    preview.value = previewAck = false
    clearBuffers()
    if (props.standalone) {
      teardown(true)
      phase.value = "error"
      detail.value = t("rdp.handoverFailed")
      return
    }
    moved.value = true
    phase.value = "online"
  }
  notice.value = t("rdp.handoverFailed")
  if (control.value && live.value) {
    const binding = nativeBinding()
    if (binding) void screen.value?.bindNative(binding)
    send("refresh")
  }
}

function pairTimeout(ms = 16000) {
  pairRevision++
  clearTimeout(handoverTimeout)
  handoverTimeout = window.setTimeout(handoverFailed, ms)
}

async function approve(port: BroadcastChannel, target: string) {
  if (!direct.value) return pair(port)
  const owner = control.value
  const current = generation
  if (!owner || disposed || !pairing.value || !live.value || target === viewId) {
    port.close()
    if (!disposed && pairing.value) handoverFailed()
    return
  }
  rendezvous = port
  const valid = () => !disposed && port === rendezvous && owner === control.value &&
    current === generation && socket?.readyState === WebSocket.OPEN
  pairTimeout(26000)
  try {
    await screen.value?.bindNative()
    if (!valid()) return
    const grant = await rdp.ticket(owner, target, current, "handover")
    if (!valid()) return
    if (!grant.ticket || grant.generation !== current || grant.expiresIn !== 15) throw Error()
    port.postMessage({ sid: owner.sid, viewId: target, ticket: grant.ticket, generation: current,
      original: original.value, dynamic: profile.value.dynamic_resolution })
    port.close()
    rendezvous = undefined
    pairTimeout()
  } catch { if (valid()) handoverFailed() }
}

async function joinWindow() {
  const stamp = attempt
  try {
    if (isWeb && location.protocol !== "https:") throw Error()
    const features = await rdp.capabilities()
    if (disposed || stamp !== attempt) return
    caps.value = features
    if (direct.value) url = await streamUrl()
    if (disposed || stamp !== attempt) return
    const desktop = desktopDirect.value
    viewId = desktop ? rdpRendezvous(location.search) : crypto.randomUUID()
    const port = await pairRdpWindow(viewId, desktop)
    if (disposed || stamp !== attempt) { port.close(); return }
    if (desktop) pairedDesktopId = viewId
    if (!direct.value) { await pair(port); return }
    rendezvous = port
    preview.value = true
    pairing.value = true
    pairTimeout(26000)
    port.onmessage = ({ data }) => {
      if (port !== rendezvous || disposed || stamp !== attempt) return
      port.close()
      rendezvous = undefined
      try {
        if (data?.viewId !== viewId || typeof data.sid !== "string" || !data.sid ||
            !Number.isSafeInteger(data.generation) || data.generation < 1 ||
            typeof data.ticket !== "string" || !data.ticket) throw Error()
        sid = data.sid
        generation = data.generation
        original.value = data.original === true
        profile.value.dynamic_resolution = data.dynamic === true
        pairTimeout()
        attach(data.ticket)
      } catch { handoverFailed() }
    }
  } catch {
    if (!disposed && stamp === attempt) fail(t("rdp.popup"))
  }
}

function closeGuest() {
  if (isWeb) window.close()
  else void import("@tauri-apps/api/window").then(({ getCurrentWindow }) => getCurrentWindow().close()).catch(() => {})
}

function ownership(p: Record<string, unknown>, next: number) {
  if (!direct.value || next !== generation + 1) return
  if (p.active === true) {
    if (!preview.value || !previewAck || control.value || typeof p.controlToken !== "string" ||
        !p.controlToken.trim() || typeof p.drive !== "boolean" || typeof p.textClipboard !== "boolean") return
    generation = next
    driveConfirmed.value = false
    control.value = { sid, controlToken: p.controlToken }
    mappingPeer.value = "unknown"
    const mode = p.directoryMappingMode
    if (desktopDirect.value) {
      if ((mode === "readOnly" || mode === "readWrite") && mappingCaps.value[mode] &&
          (props.standalone || mode === boundMode.value)) boundMode.value = mode
      else if (boundMode.value || mode === "readWrite" || mode === "readOnly") boundMode.value = "unverified"
    }
    resetFilePeer()
    fileGrants.value = fileGrant(p, fileSupportV1.value, props.standalone ? undefined : fileGrants.value)
    sessionDrive.value = p.drive && (props.standalone === true || sessionDrive.value)
    drive.value = p.drive
    filesRevision.value++
    applyTextGrant(p)
    if (!p.textClipboard) remote.value.textClipboard = "unknown"
    if (!p.drive) remote.value.fileTransfer = "unknown"
    preview.value = moved.value = false
    clearPair()
    if (revokeInterrupted) {
      // A new controller generation must never inherit an old PUT result.
      revokeInterrupted = false
      revocation = { closed: false }
      clearBuffers()
      uncertainRevoke(revocation)
      return
    }
    phase.value = synced.value ? "online" : "waiting"
    notice.value = ""
    screen.value?.activate(nativeBinding())
    return
  }
  if (p.active !== false || !control.value) return
  if (revocation) {
    revokeInterrupted = true
    revocation = undefined
    detail.value = ""
  }
  generation = next
  const wasTransferring = files.value?.outstanding
  const drained = files.value?.relinquish()
  control.value = undefined
  clearPair()
  clearBuffers()
  notice.value = ""
  if (props.standalone) {
    socket?.close()
    socket = undefined
    link.value = "socketClosed"
    phase.value = "closed"
    if (wasTransferring) detail.value = t("rdp.finishingFiles")
    if (drained) void drained.finally(closeGuest)
    else closeGuest()
  } else {
    moved.value = true
    phase.value = "online"
    if (wasTransferring) notice.value = t("rdp.finishingFiles")
  }
}

async function requestReturn() {
  if (!direct.value) { reclaim(); return }
  if (pairing.value || preview.value || socket?.readyState !== WebSocket.OPEN) return
  pairing.value = true
  pairTimeout()
  if (props.standalone && nativeWindow.value) {
    const owner = control.value, ws = socket, revision = pairRevision
    if (!owner) { clearPair(); return }
    await screen.value?.bindNative()
    // A simultaneous reclaim can start the home preview during detach.
    if (disposed || revision !== pairRevision || !pairing.value || owner !== control.value || socket !== ws) return
  }
  send(props.standalone ? "return" : "reclaim")
}

// Compatibility window: one attached WS, one input source. No control token,
// clipboard or file content is sent over the private display channel.
function endChannel() {
  clearInterval(heartbeat)
  clearTimeout(handoverTimeout)
  channel?.postMessage({ type: "return" })
  channel?.close()
  if (channel && props.standalone) link.value = "relayClosed"
  channel = undefined
  moved.value = pairing.value = false
}
function reclaim(refresh = true) {
  if (!channel) return
  send("releaseAll")
  endChannel()
  if (props.standalone) {
    phase.value = "closed"
    screen.value?.reset()
    closeGuest()
    return
  }
  if (refresh && socket) {
    phase.value = "waiting"
    screen.value?.reset(size.value.width, size.value.height, true, nativeBinding())
    // The relay/visibility watchers request a full frame after the DOM is visible.
  }
}
async function pair(port: BroadcastChannel) {
  if (disposed || (!props.standalone && !live.value)) { pairing.value = false; port.close(); return }
  const guest = props.standalone
  if (!guest) {
    screen.value?.release()
    const stamp = attempt
    await screen.value?.detachNative()
    if (disposed || stamp !== attempt || !socket || !live.value) {
      port.postMessage({ type: "return" })
      port.close()
      pairing.value = false
      return
    }
    send("releaseAll")
    panel.value = ""
    pairing.value = true
    phase.value = "waiting"
    handoverTimeout = window.setTimeout(() => {
      reclaim()
      notice.value = t("rdp.popup")
    }, 12000)
    deadline(0)
  }
  channel = port
  if (guest) link.value = "relayWaiting"
  lastSeen = Date.now()
  heartbeat = window.setInterval(() => {
    if (Date.now() - lastSeen > 15000) { reclaim(); return }
    port.postMessage({ type: "ping" })
  }, 3000)
  port.onmessage = event => {
    if (port !== channel) return
    lastSeen = Date.now()
    if (guest) link.value = "relayReceived"
    const msg = event.data
    if (msg.type === "return") { reclaim(); return }
    if (msg.type === "ping") return
    if (guest) {
      if (msg instanceof ArrayBuffer) void screen.value?.accept(msg)
      else if (msg.type === "size" && validSize(msg.width, msg.height)) {
        phase.value = "waiting"
        size.value = { width: msg.width, height: msg.height }
        screen.value?.reset(msg.width, msg.height)
      }
    } else {
      if (msg.type === "ack") {
        clearTimeout(handoverTimeout)
        moved.value = true
        pairing.value = false
        send("ack", msg.payload)
        phase.value = "online"
      } else if (msg.type === "refresh") {
        phase.value = "waiting"
        send("refresh")
      } else if (["mouse","key","text","releaseAll"].includes(msg.type)) send(msg.type, msg.payload)
    }
  }
  if (!guest) {
    port.postMessage({ type: "size", ...size.value })
    send("refresh")
  }
}
function move() {
  if (revocation) return
  if (moved.value) { requestReturn(); return }
  if (props.standalone || pairing.value || updating.value) return
  if (phase.value !== "online" || !control.value) { notice.value = t("rdp.waiting"); return }
  // A relay keeps the same native owner. It cannot invalidate a published
  // offer by rotating the control generation like a direct handover does.
  if (!direct.value && fileState.value.offer && fileState.value.stage !== "review") {
    notice.value = t("rdp.fileClipRelay")
    return
  }
  pairing.value = true
  try {
    cancelOpen = openRdpWindow(host.value?.name ?? "RDP", approve, () => {
      pairing.value = false
      send("refresh")
      notice.value = t("rdp.popup")
    }, desktopDirect.value)
  } catch { pairing.value = false; send("refresh"); notice.value = t("rdp.popup") }
}
function pagehide() {
  resetMapping()
  resetFilePeer()
  pathVisible.value = false
  files.value?.invalidateSelection?.()
  invalidateClip()
  if (props.standalone && direct.value) {
    if (control.value && !pairing.value) send("return")
    teardown(true)
  } else if (props.standalone) endChannel()
  else { screen.value?.release(); void screen.value?.detachNative() }
}
onMounted(async () => {
  updatePathVisibility()
  updateFileFocus()
  window.addEventListener("focus", updateFileFocus)
  window.addEventListener("blur", updateFileFocus)
  window.addEventListener("pageshow", updatePathVisibility)
  document.addEventListener("visibilitychange", updatePathVisibility)
  window.addEventListener("blur", invalidateClip)
  document.addEventListener("visibilitychange", invalidateClip)
  window.addEventListener("beforeunload", protectExchange)
  window.addEventListener("pagehide", pagehide)
  if (props.standalone) {
    await joinWindow()
  } else if (props.restored) phase.value = "closed"
  else await reconnect()
})
onBeforeUnmount(() => {
  disposed = true
  window.removeEventListener("focus", updateFileFocus)
  window.removeEventListener("blur", updateFileFocus)
  window.removeEventListener("pageshow", updatePathVisibility)
  document.removeEventListener("visibilitychange", updatePathVisibility)
  window.removeEventListener("blur", invalidateClip)
  document.removeEventListener("visibilitychange", invalidateClip)
  window.removeEventListener("beforeunload", protectExchange)
  window.removeEventListener("pagehide", pagehide)
  if (props.standalone && direct.value) {
    if (control.value && !pairing.value) send("return")
    teardown(true)
  } else if (revocation && phase.value === "revokingFiles") {
    revocation.closeOnFailure = true
    teardown(true)
  } else teardown(revocation?.closed === true || phase.value === "disconnectingFiles")
})
defineExpose({ canResume, reopen, reconnect, disconnect, canClose, move })
</script>

<template>
  <section
    ref="root" class="rdp-view" :class="{ standalone }" @dragover.prevent.stop @drop.prevent.stop="drop"
    @ashell-drop.stop="nativeDrop">
    <div v-if="live" class="bar">
      <template v-if="!moved && !preview">
        <button @click="original = !original">{{ t(original ? "rdp.fit" : "rdp.original") }}</button>
        <button @click="fullscreen">{{ t("rdp.fullscreen") }}</button>
        <button v-if="control" @click="toggle('display')">{{ t("rdp.display") }}</button>
        <button v-if="control" @click="toggle('clipboard')">{{ t("rdp.clipboard") }}</button>
        <button v-if="control" @click="toggle('files')">{{ t("rdp.files") }}</button>
      </template>
      <button v-if="!standalone" :disabled="pairing" @click="move">{{ t(moved ? "rdp.reclaim" : "rdp.move") }}</button>
      <button v-if="standalone && !preview" :disabled="pairing" @click="requestReturn">{{ t("rdp.reclaim") }}</button>
      <span v-if="standalone && !direct">{{ t("rdp.revokeAtHome") }}</span>
      <button v-if="control" @click="disconnect">{{ t("rdp.disconnect") }}</button>
      <span v-if="direct && pairing" role="status">{{ t(preview || moved ? "rdp.preview" : "rdp.handover") }}</span>
    </div>
    <div v-if="notice" class="note" role="alert">{{ notice }} <button @click="notice = ''">×</button></div>
    <RdpScreen
      v-show="live && (!moved || preview)" ref="screen" :active="interactive" :visible="showing"
      :obstructed="!!obstructed || !!panel" :relay="legacyRelay" :link="link" :native-paused="pairing || moved"
      :original="original" :dynamic="resizeEnabled"
      @send="localSend" @synced="onSynced" @failed="fail(t($event === 'detach' ? 'rdp.detachFailed' : 'rdp.noCanvas'))" />
    <div v-if="(moved && !preview) || !live" class="center">
      <div class="card">
        <strong>{{ t(moved ? 'rdp.moved' : 'rdp.' + phase) }}</strong>
        <p v-if="host">{{ host.name }} · {{ host.addr }}:{{ host.port }}</p>
        <p v-if="isWeb && !standalone">{{ t("rdp.server") }}</p>
        <p v-if="detail" role="alert">{{ detail }}</p>
        <form v-if="phase === 'credentials'" @submit.prevent="login">
          <label>{{ t("rdp.password") }}<input v-model="password" type="password" autocomplete="off"></label>
          <div class="line">
            <label>{{ t("rdp.width") }}<input v-model.number="profile.width" type="number" min="200" max="8192" required></label>
            <label>{{ t("rdp.height") }}<input v-model.number="profile.height" type="number" min="200" max="8192" required></label>
          </div>
          <label><input v-model="drive" type="checkbox" :disabled="!caps?.fileTransfer">{{ t("rdp.drive") }}</label>
          <small v-if="!caps?.fileTransfer">{{ t("rdp.noFiles") }}</small>
          <label><input v-model="toRemote" type="checkbox" :disabled="caps?.textClipboard === false">{{ t("rdp.toRemote") }}</label>
          <label><input v-model="fromRemote" type="checkbox" :disabled="caps?.textClipboard === false">{{ t("rdp.fromRemote") }}</label>
          <small v-if="(toRemote || fromRemote) && !directional">{{ t("rdp.aggregate") }}</small>
          <template v-if="hasFileClip">
            <p>{{ t("rdp.fileClipOnly") }}</p>
            <template v-for="direction in fileDirections" :key="direction">
              <label v-if="fileSupportV1[direction]">
                <input v-model="fileGrants[direction]" type="checkbox">{{ t("rdp.fileClip_" + direction) }}
              </label>
              <p v-else class="boundary">{{ fileClipHint }}</p>
            </template>
          </template>
          <fieldset v-if="mappingCaps.readOnly && !standalone">
            <legend>{{ t("rdp.mapping") }}</legend>
            <label v-if="mappingCaps.readWrite">
              <input v-model="mappingMode" type="checkbox" true-value="readWrite" false-value="readOnly"
                :disabled="mappingStage === 'choosing'">{{ t("rdp.mappingWrite") }}
            </label>
            <p>{{ t("rdp.mapping_" + mappingMode) }}</p>
            <p v-if="mappingMode === 'readWrite'" class="boundary">{{ t("rdp.mappingCreateRisk") }}</p>
            <p class="boundary">{{ mappingHint() }}</p>
            <button type="button" :disabled="mappingStage === 'choosing'" @click="chooseMapping">
              {{ t(mappingStage === 'selected' ? "rdp.mappingReplace" : "rdp.mappingChoose") }}
            </button>
            <button v-if="mappingStage === 'selected' || mappingStage === 'choosing'" type="button"
              @click="resetMapping">{{ t("rdp.cancel") }}</button>
            <p v-if="mappingStage !== 'idle'" role="status">{{ t("rdp.mapping_" + mappingStage) }}</p>
          </fieldset>
          <button type="submit" class="primary" :disabled="mappingStage === 'choosing'">{{ t("rdp.connect") }}</button>
        </form>
        <template v-if="phase === 'certificate' && cert">
          <p v-if="cert.changed" role="alert">{{ t("rdp.changed") }}</p>
          <p>{{ cert.host }}:{{ cert.port }} · {{ cert.subject }}</p>
          <p>{{ t("rdp.issuer") }} {{ cert.issuer }}</p>
          <p>{{ t("rdp.validity") }} {{ cert.validFrom?.trim() || "—" }} / {{ cert.validTo?.trim() || "—" }}</p>
          <p>SHA-256 <code>{{ cert.fingerprint }}</code></p>
          <button @click="decision(false)">{{ t("rdp.reject") }}</button>
          <button @click="decision(true)">{{ t("rdp.once") }}</button>
          <button v-if="canRemember(cert, certificateTime)" @click="decision(true, true)">{{ t("rdp.remember") }}</button>
          <p v-else role="status">{{ t("rdp.onceOnly") }}</p>
        </template>
        <template v-else-if="phase === 'revokingFiles' || phase === 'disconnectingFiles' || phase === 'revokeUnknown'">
          <button v-if="phase === 'revokeUnknown'" @click="disconnect">{{ t("rdp.disconnect") }}</button>
        </template>
        <template v-else-if="standalone && phase !== 'closing'">
          <button v-if="phase === 'detached' && control" @click="resume">{{ t("rdp.resume") }}</button>
          <button @click="closeGuest">{{ t("rdp.close") }}</button>
        </template>
        <template v-else-if="!moved && phase !== 'closing'">
          <button v-if="phase === 'detached'" @click="resume">{{ t("rdp.resume") }}</button>
          <button v-if="['closed','error'].includes(phase)" @click="reconnect">{{ t("rdp.retry") }}</button>
          <button v-else @click="disconnect">{{ t("rdp.cancel") }}</button>
          <button v-if="host && ['closed','error','credentials'].includes(phase)" @click="emit('edit', host)">{{ t("rdp.edit") }}</button>
        </template>
      </div>
    </div>
    <aside v-show="panel && live && !moved" ref="panelBody">
      <div class="panel-head">
        <strong>{{ t("rdp." + (panel || "display")) }}</strong>
        <button class="dismiss" @click="toggle('')">{{ t("rdp.close") }}</button>
      </div>
      <div v-if="panel === 'display'">
        <strong>{{ size.width }} × {{ size.height }}</strong>
        <dl class="diagnostics">
          <dt>{{ t(display?.historical ? "rdp.lastRenderer" : "rdp.renderer") }}</dt>
          <dd>{{ display?.path || "—" }}</dd>
          <dt>{{ t(display?.historical ? "rdp.lastRate" : "rdp.frameRate") }}</dt>
          <dd>{{ display?.fps ?? "—" }} FPS</dd>
          <dt>{{ t("rdp.pictureLabel") }}</dt>
          <dd>{{ t("rdp." + (display?.picture ?? "firstFrame")) }}</dd>
          <dt>{{ t("rdp.controlLabel") }}</dt>
          <dd>{{ t("rdp." + link) }}</dd>
        </dl>
        <p class="boundary">{{ t("rdp.linkScope") }}</p>
        <p v-if="display?.clipped">{{ t("rdp.covered") }}</p>
        <p v-for="reason in screen?.reasons" :key="reason">{{ reason }}</p>
        <p>{{ t(directional ? "rdp.directional" : "rdp.aggregate") }}</p>
        <p>{{ t(caps?.directoryDownload === true ? "rdp.zipSupported" : "rdp.zipUnavailable") }}</p>
        <label><input v-model="profile.dynamic_resolution" type="checkbox" :disabled="caps?.dynamicResolution === false">{{ t("rdp.dynamic") }}</label>
        <p v-if="caps?.dynamicResolution === false">{{ t("rdp.noResize") }}</p>
        <p role="status" :data-display="remote.dynamicResolution">{{ sharingState(remote.dynamicResolution) }}</p>
      </div>
      <div v-if="panel === 'clipboard'">
        <p>{{ t(hasFileClip ? "rdp.manualText" : "rdp.unsupportedClip") }}</p>
        <p>{{ t(directional ? "rdp.directional" : "rdp.aggregate") }}</p>
        <p v-if="!toRemote && !fromRemote">{{ t(standalone ? "rdp.clipHome" : "rdp.reconnectShare") }}</p>
        <p v-else role="status" :data-text="remote.textClipboard">{{ sharingState(remote.textClipboard) }}</p>
        <template v-if="toRemote && !textBlocked">
          <label>{{ t("rdp.toRemote") }}<textarea v-model="outbound" maxlength="131072"
            @compositionstart="invalidateClip" @input="invalidateClip" /></label>
          <button @click="clip(true)">{{ t("rdp.read") }}</button>
          <button :disabled="!synced || !outbound" @click="sendText">{{ t("rdp.send") }}</button>
        </template>
        <template v-if="fromRemote && !textBlocked">
          <label>{{ t("rdp.fromRemote") }}<textarea readonly :value="inbound" /></label>
          <button :disabled="!inbound" @click="clip(false)">{{ t("rdp.copy") }}</button>
        </template>
        <div v-if="!standalone && (toRemote || fromRemote)">
          <button v-if="directional && toRemote" :disabled="updating || pairing" @click="revokeText('to')">{{ t("rdp.revokeTo") }}</button>
          <button v-if="directional && fromRemote" :disabled="updating || pairing" @click="revokeText('from')">{{ t("rdp.revokeFrom") }}</button>
          <button v-if="!directional" :disabled="updating || pairing" @click="revokeText('both')">{{ t("rdp.revokeBoth") }}</button>
        </div>
        <section v-if="hasFileClip" class="file-clip">
          <strong>{{ t("rdp.fileClipTitle") }}</strong>
          <p>{{ t("rdp.fileClipOnly") }}</p>
          <p v-if="standalone">{{ t("rdp.fileClipHome") }}</p>
          <template v-for="direction in fileDirections" :key="direction">
            <div v-if="fileSupportV1[direction]">
              <b>{{ t("rdp.fileClip_" + direction) }}</b>
              <template v-if="fileGrants[direction]">
                <p role="status">{{ sharingState(filePeer[direction]) }}</p>
                <p v-if="nativeCopyConfirmation(direction)">{{ t("rdp.fileNativeSteps") }}</p>
                <p v-else-if="fileAllowed(direction)">{{ t("rdp.fileSteps_" + direction) }}</p>
                <p v-else-if="fileAttempt(direction) && fileState.stage !== 'offered'">{{ t("rdp.fileAttemptWarning") }}</p>
                <button v-if="fileCanOperate(direction)" :disabled="!filePanelActive() || (!!fileState.offer && fileState.stage !== 'review') || fileState.stage === 'preparing'"
                  :onClick="fileAction('prepare', direction)">{{ t(fileAttempt(direction) ? "rdp.fileAttempt" : "rdp.filePrepare_" + direction) }}</button>
                <button v-if="!standalone" :disabled="!filePanelActive()"
                  :onClick="fileAction('revoke', direction)">{{ t("rdp.fileRevoke_" + direction) }}</button>
              </template>
              <p v-else>{{ t("rdp.fileClipNotGranted") }}</p>
            </div>
            <p v-else class="boundary">{{ fileClipHint }}</p>
          </template>
          <p v-if="fileState.stage !== 'idle' && (!fileState.direction || fileCanOperate(fileState.direction))"
            role="status">{{ fileStageLabel(fileState) }}</p>
          <template v-if="fileState.offer && fileState.direction && fileCanOperate(fileState.direction)">
            <template v-if="fileState.stage === 'review'">
              <p>{{ t("rdp.fileReview", { count: fileState.offer.count, bytes: fileState.offer.bytesTotal }) }}</p>
              <ul><li v-for="(name, index) in fileState.offer.names" :key="index"><bdi>{{ name }}</bdi></li></ul>
              <button :disabled="!filePanelActive()" :onClick="fileAction('commit')">
                {{ t(nativeCopyConfirmation(fileState.direction) ? "rdp.fileNativeReceive" : "rdp.fileConfirm_" + fileState.direction) }}
              </button>
            </template>
            <button :disabled="!filePanelActive() || fileState.stage === 'canceling'"
              :onClick="fileAction('cancel')">{{ t("rdp.fileClipCancel") }}</button>
          </template>
        </section>
      </div>
      <section v-if="panel === 'files' && mappingController()" class="file-clip">
        <strong>{{ t(mappingBound() ? "rdp.mappingBound" : "rdp.mapping") }}</strong>
        <p>{{ t("rdp.mapping_" + boundMode) }}</p>
        <p v-if="boundMode === 'readWrite'" class="boundary">{{ t("rdp.mappingCreateRisk") }}</p>
        <p v-if="mappingBound()" role="status">{{ sharingState(mappingPeer) }} {{ mappingHint() }}</p>
        <p v-if="mappingBound()" class="boundary">{{ t("rdp.mappingReconnect") }}</p>
        <button v-if="mappingRevoker" :onClick="mappingRevoker">{{ t("rdp.mappingRevoke") }}</button>
      </section>
      <p v-if="panel === 'files' && !drive">
        {{ t(mappingBound() ? "rdp.mappingExchangeOff" : caps?.fileTransfer ? "rdp.reconnectShare" : "rdp.noFiles") }}
      </p>
      <button v-if="!standalone && (panel === 'clipboard' || panel === 'files')" @click="reconnectSharing">{{ t("rdp.change") }}</button>
      <button v-if="fileRevoker" :onClick="fileRevoker">{{ t("rdp.revokeFiles") }}</button>
      <p v-if="standalone && panel === 'files' && drive && control && !preview">{{ t("rdp.revokeAtHome") }}</p>
      <p v-if="panel === 'files' && drive" role="status" :data-drive="driveStatus">
        {{ driveBlocked ? t("rdp.retrieveOnly") : sharingState(driveStatus) }}
      </p>
      <RdpFiles
        v-if="drive && control && live" v-show="panel === 'files'"
        :key="filesRevision" ref="files"
        :mapping-supported="mappingCaps.readOnly"
        :directory-download="caps?.directoryDownload === true" :open="panel === 'files' && live && !moved"
        :active="active && visible && !obstructed && !pairing && !!control"
        :blocked="driveBlocked" :selection-access="selectionAccess" :path-access="pathAccess" :limits="caps?.limits" :control="control" />
    </aside>
  </section>
</template>
<style scoped>
.file-clip { border-top: 1px solid currentColor; margin-top: .8rem; padding-top: .8rem; }
.file-clip ul { max-height: 10rem; overflow: auto; padding-inline-start: 1.5rem; }
.rdp-view { position: relative; display: flex; flex-direction: column; height: 100%; width: 100%; background: var(--ashell-bg-solid,#15161a); color: var(--ashell-text-strong,#eee); font-size: 13px; overflow: hidden; }
.standalone { position: fixed; inset: 0; }
.bar, .line { display: flex; align-items: center; gap: .45rem; }
.bar { padding: .3rem; flex-wrap: wrap; gap: .15rem .35rem; overflow: auto; max-height: 32%; flex-shrink: 0; }
.bar button { white-space: nowrap; }
.bar span { flex: 1 1 12em; }
.center { flex: 1; overflow: auto; display: flex; padding: 1rem; }
.card, aside { background: var(--ashell-panel-bg,#202127); padding: 1rem; overflow-wrap: anywhere; user-select: text; }
.card { margin: auto; border: 1px solid var(--ashell-border,#8885); border-radius: 10px; width: min(100%, 430px); }
strong { font-size: 15px; }
p, label { display: block; margin: .65rem 0; }
.rdp-view :deep(button), input:not([type=checkbox]), textarea {
  border-radius: 5px; background: transparent; color: inherit; border: 1px solid var(--ashell-border,#8887);
  padding: .32rem .55rem; font: inherit; margin: .13rem; }
.rdp-view :deep(button) { cursor: pointer; }
.rdp-view :deep(button:disabled) { opacity: .48; cursor: default; }
.rdp-view :deep(button:hover:not(:disabled)), .rdp-view .primary { border-color: var(--ashell-primary,#478fee); background: #548dff26; }
input:not([type=checkbox]), textarea { display: block; width: 100%; box-sizing: border-box; }
textarea { min-height: 7em; }
.diagnostics { display: grid; grid-template-columns: minmax(0, 35%) minmax(0, 1fr); gap: .45em .8em; }
.diagnostics dd { margin: 0; font-variant-numeric: tabular-nums; }
.boundary { font-size: .92em; line-height: 1.45; }
aside { scroll-padding-top: 4rem; position: absolute; inset: 0 0 0 auto; overflow: auto; width: min(420px, 100%); box-sizing: border-box; box-shadow: -4px 0 22px #0005; }
.panel-head { position: sticky; top: -1rem; z-index: 2; display: flex; align-items: center;
  justify-content: space-between; gap: .5em; margin: -1rem -1rem .75rem; padding: .5rem 1rem;
  background: var(--ashell-panel-bg,#202127); border-bottom: 1px solid var(--ashell-border,#8885); }
.dismiss { flex: none; }
.note { padding: .35rem; }
[role=alert] { color: var(--ashell-error,#e47764); }
</style>
