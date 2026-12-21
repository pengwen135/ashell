import type { RdpControl, Transfer } from "../api/rdp"
import { dropNames, exact, manifest, selectionNames, ticketId, type UploadChoice } from "./rdpDesktopFiles.ts"
import { placement, transferMessage, uploadOutcome, type Limits } from "./rdpFiles.ts"

type Command = "rdp_upload_choose" | "rdp_upload_collect" | "rdp_upload_send" | "rdp_upload_release"
export interface NativeUploadBridge {
  invoke(command: Command, args: Record<string, unknown>): Promise<unknown>
  Channel: new () => { onmessage: (event: unknown) => void }
}

export interface NativeSource {
  name: string
  size: number
  relativePath: string
  release(): Promise<void>
  send(owner: RdpControl, task: Transfer, signal: AbortSignal, progress: (bytes: number) => void): Promise<Transfer>
}
export interface NativeSelection {
  names: string[]
  release(): Promise<void>
  collect(owner: RdpControl, limits: Limits): Promise<NativeSource[]>
}

function identifier(value: unknown): value is string {
  return typeof value === "string" && /^[a-zA-Z0-9_-]{1,128}$/.test(value)
}

export function queuedUpload(task: Transfer, sid: string, size: number) {
  return identifier(task?.transferId) && task.sid === sid && task.direction === "upload" &&
    task.stage === "upload" && task.status === "queued" && task.bytesDone === 0 &&
    task.bytesTotal === size && task.errorCode == null && task.placedPath == null
}

async function desktop(): Promise<NativeUploadBridge> {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) throw Error("uploadUnavailable")
  try { return await import("@tauri-apps/api/core") }
  catch { throw Error("uploadUnavailable") }
}

async function invoke(bridge: NativeUploadBridge, command: Command, args: Record<string, unknown>) {
  try { return await bridge.invoke(command, args) }
  catch (reason) {
    const message = reason instanceof Error ? reason.message : reason
    if (typeof message === "string" && /not found|unknown command|not registered|not implemented/i.test(message))
      throw Error("uploadUnavailable")
    if (command === "rdp_upload_choose" && args.kind === "drop" && reason === "RDP_UPLOAD_UNSAFE")
      throw Error("usePicker")
    throw Error(transferMessage(reason, true) ?? (command === "rdp_upload_choose" ? "usePicker" : "check"))
  }
}

// Release affects only unclaimed sources. The panel retains a shared release
// function until the last queued item or explicitly retryable row is removed.
function batch(bridge: NativeUploadBridge, owner: RdpControl, selectionId: string,
  names: string[], kind: UploadChoice["kind"]): NativeSelection {
  const { sid, controlToken } = owner
  const credentials = { sid, controlToken, selectionId }
  const transfers = new Set<string>()
  let released: Promise<void> | undefined
  let collected = false
  function release() {
    return released ??= invoke(bridge, "rdp_upload_release", { sid, selectionId }).then(result => {
      if (result !== true) throw Error("check")
    })
  }
  function check(current: RdpControl) {
    if (released || current !== owner || current.sid !== sid || current.controlToken !== controlToken) throw Error("blocked")
  }
  return {
    names: names.slice(),
    release,
    async collect(current, limits) {
      check(current)
      if (collected) throw Error("blocked")
      collected = true
      const result = await invoke(bridge, "rdp_upload_collect", { ...credentials })
      check(current)
      return manifest(result, selectionId, names, kind, limits).map<NativeSource>(({ sourceId, ...metadata }) => ({
        ...metadata,
        release,
        async send(controller, task, signal, progress) {
          check(controller)
          signal.throwIfAborted()
          if (!queuedUpload(task, sid, metadata.size) || transfers.has(task.transferId)) throw Error("check")
          const { transferId } = task
          transfers.add(transferId)
          let onProgress: InstanceType<NativeUploadBridge["Channel"]>
          try { onProgress = new bridge.Channel() } catch { throw Error("uploadUnavailable") }
          let last = -1, closed = false
          let timer: ReturnType<typeof setTimeout> | undefined
          let abort: () => void
          let reset: () => void
          const stopped = new Promise<never>((_, reject) => {
            abort = () => reject(Error("check"))
            signal.addEventListener("abort", abort, { once: true })
            reset = () => {
              clearTimeout(timer)
              timer = setTimeout(abort, 120_000)
            }
            reset()
          })
          try {
            onProgress.onmessage = event => {
              if (closed || released || signal.aborted || !exact(event, ["bytesDone"])) return
              const n = event.bytesDone
              if (typeof n !== "number" || !Number.isSafeInteger(n) || n <= last || n > metadata.size) return
              if (n > 0) reset()
              last = n
              try { progress(n) } catch { /* observer only */ }
            }
            const sending = invoke(bridge, "rdp_upload_send", { ...credentials, sourceId, transferId, onProgress })
            const receipt = await Promise.race([sending, stopped]) as Transfer
            const outcome = uploadOutcome(receipt, transferId, sid, metadata.size)
            if (!outcome || (outcome === "placed" && (receipt.errorCode != null ||
                !placement(receipt, transferId, sid, metadata.size)?.path))) throw Error("check")
            return receipt
          } finally {
            closed = true
            clearTimeout(timer)
            signal.removeEventListener("abort", abort!)
            try { onProgress.onmessage = () => {} } catch { /* closed also fences callbacks */ }
          }
        },
      }))
    },
  }
}

export async function chooseNativeUpload(owner: RdpControl, choice: UploadChoice, limits: Limits,
  current: () => boolean, injected?: NativeUploadBridge): Promise<NativeSelection | null> {
  const { sid, controlToken } = owner
  if (!identifier(sid) || !identifier(controlToken)) throw Error("blocked")
  const expected = dropNames(choice, limits)
  const bridge = injected ?? await desktop()
  const valid = () => current() && owner.sid === sid && owner.controlToken === controlToken
  if (!valid()) return null
  const { kind } = choice
  const value = await invoke(bridge, "rdp_upload_choose", {
    sid, controlToken, kind, ...(choice.kind === "drop" ? { paths: choice.paths } : {}),
  })
  if (value === null) return null
  if (typeof value !== "object" || !("selectionId" in value) || !ticketId(value.selectionId)) throw Error("unsafePath")
  const { selectionId } = value
  let retained = false
  try {
    if (!valid()) return null
    const names = selectionNames(value, kind, expected, limits)
    retained = true
    return batch(bridge, owner, selectionId, names, kind)
  } finally {
    if (!retained) void invoke(bridge, "rdp_upload_release", { sid, selectionId }).catch(() => {})
  }
}
