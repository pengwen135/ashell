import type { RdpControl, Transfer } from "../api/rdp"
import { component, queuedSave } from "./rdpFiles.ts"

export interface SaveProgress {
  stage: "saving" | "committing"
  bytesDone: number
}

type Command = "rdp_save_choose" | "rdp_save_download" | "rdp_save_cancel"
export interface NativeSaveBridge {
  invoke(command: Command, args: Record<string, unknown>): Promise<unknown>
  Channel: new () => { onmessage: (event: unknown) => void }
}

export interface NativeSaveTicket {
  /** Supply the queued POST result and the size independently checked by downloadTotal. */
  save(control: RdpControl, task: Transfer, bytesTotal: number, progress: (event: SaveProgress) => void):
    Promise<{ status: "saved"; transferId: string; bytesDone: number }>
  /** Release after POST failure, or request cancellation before commit. */
  release(): Promise<boolean>
}

function failure(reason: unknown, committing = false) {
  switch (reason) {
    case "RDP_SAVE_CANCELED": return Error(committing ? "check" : "canceled")
    case "RDP_SAVE_CHANGED": return Error("changedFile")
    case "RDP_SAVE_UNSAFE": return Error("unsafePath")
    case "RDP_SAVE_IO": return Error(committing ? "check" : "saveIO")
    case "RDP_SAVE_CLEANUP": return Error("cleanupFailed")
    case "RDP_ACCESS_DENIED": return Error("blocked")
    default: return Error("check")
  }
}

function exact(value: unknown, keys: string[]): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value) &&
    Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key))
}

function identifier(value: unknown): value is string {
  return typeof value === "string" && /^[a-zA-Z0-9_-]{1,128}$/.test(value)
}

function credentials(control: RdpControl) {
  return identifier(control?.sid) && identifier(control.controlToken)
}

async function desktop(): Promise<NativeSaveBridge> {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) throw Error("blocked")
  try {
    return await import("@tauri-apps/api/core")
  } catch {
    throw Error("saveUnavailable")
  }
}

async function cancel(bridge: NativeSaveBridge, sid: string, saveId: string) {
  let result: unknown
  try { result = await bridge.invoke("rdp_save_cancel", { sid, saveId }) }
  catch (reason) { throw failure(reason) }
  if (typeof result !== "boolean") throw Error("check")
  return result
}

// A stalled response is indeterminate. Never retry a potentially committed
// write. The dialog itself has no deadline while the user is choosing.
const inactivityMs = 120_000

function ticket(bridge: NativeSaveBridge, sid: string, saveId: string, signal: AbortSignal): NativeSaveTicket {
  let phase: "chosen" | "saving" | "committing" | "released" | "closed" = "chosen"
  const committing = () => phase === "committing"
  let unusedAbort = false
  let cancellation: Promise<boolean> | undefined
  function close(state: "closed" | "released" = "closed") {
    phase = state
    signal.removeEventListener("abort", abort)
  }
  function release() {
    if (phase === "closed" || phase === "committing") return Promise.resolve(false)
    if (cancellation) return cancellation
    if (phase === "chosen") close("released")
    cancellation = cancel(bridge, sid, saveId)
    return cancellation
  }
  function abort() {
    // Cancel acknowledgments cannot determine the result of an in-flight save.
    unusedAbort = phase === "chosen" && signal.aborted
    void release().catch(() => {})
  }
  signal.addEventListener("abort", abort, { once: true })

  return {
    release,
    async save(control, task, bytesTotal, progress) {
      if (phase !== "chosen") throw Error(unusedAbort ? "canceled" : "check")
      if (!credentials(control) || control.sid !== sid) {
        abort()
        throw Error("blocked")
      }
      if (!queuedSave(task, sid) || task.bytesTotal !== bytesTotal || typeof progress !== "function") {
        abort()
        throw Error("check")
      }
      const { transferId } = task
      const { controlToken } = control
      let last = -1
      let timer: ReturnType<typeof setTimeout> | undefined
      let expire: () => void
      const lost = new Promise<never>((_, reject) => {
        expire = () => reject(Error("check"))
      })
      const reset = () => {
        clearTimeout(timer)
        timer = setTimeout(expire, inactivityMs)
      }
      const report = (event: unknown) => {
        if (phase !== "saving" || !exact(event, ["stage", "bytesDone"])) return
        const { stage, bytesDone } = event
        if (stage !== "saving" && stage !== "committing") return
        if (typeof bytesDone !== "number" || !Number.isSafeInteger(bytesDone) ||
            bytesDone < 0 || bytesDone < last || bytesDone > bytesTotal) return
        if (stage === "committing" && bytesDone === bytesTotal) phase = "committing"
        else if (stage !== "saving" || bytesDone === last || cancellation) return
        // A first zero-byte sample is useful to display, but is not progress.
        // Entering commit is a single real transition, including for empty files.
        if (bytesDone > Math.max(last, 0) || stage === "committing") reset()
        last = bytesDone
        // UI errors must not break the native write or change its result.
        try { progress({ stage, bytesDone }) } catch { /* observer only */ }
      }
      let onProgress: InstanceType<NativeSaveBridge["Channel"]>
      phase = "saving"
      try {
        onProgress = new bridge.Channel()
        onProgress.onmessage = report
      } catch {
        abort()
        close()
        clearTimeout(timer)
        throw Error("check")
      }
      try {
        if (signal.aborted || cancellation) return Promise.reject(Error("canceled"))
        reset()
        const response = bridge.invoke("rdp_save_download", { sid, controlToken, saveId, transferId, bytesTotal, onProgress })
        const result = await Promise.race([response, lost])
        if (!exact(result, ["status", "transferId", "bytesDone"]) || result.status !== "saved" ||
            result.transferId !== transferId || result.bytesDone !== bytesTotal) throw Error("check")
        return { status: "saved", transferId, bytesDone: bytesTotal }
      } catch (reason) {
        // Publication may precede a failed verification, even if the channel
        // never delivered the committing event. Only download can publish.
        if (reason === "RDP_SAVE_UNCONFIRMED") throw Error("check")
        throw failure(reason, committing())
      } finally {
        close()
        clearTimeout(timer)
        try { onProgress.onmessage = () => {} } catch { /* closed phase also fences late events */ }
      }
    },
  }
}

/**
 * Pass t("rdp.saveAs") and the job signal. Only after a non-null choice
 * should the caller POST a download (including a confirmed ZIP snapshot).
 * Release the ticket if that step fails. A retry starts with a new choice.
 */
export async function chooseNativeSave(control: RdpControl, name: string, title: string, signal: AbortSignal,
  injected?: NativeSaveBridge): Promise<NativeSaveTicket | null> {
  if (!credentials(control)) throw Error("blocked")
  // The panel validates the original component before adding the archive suffix.
  if (typeof name !== "string" || !(component(name) || (name.endsWith(".zip") && component(name.slice(0, -4)))) ||
      /[\ud800-\udfff]/u.test(name) ||
      /\.(lnk|url|webloc)$/i.test(name)) throw Error("unsafePath")
  if (title !== "另存为…" && title !== "Save as…") throw Error("check")
  if (!signal || typeof signal.aborted !== "boolean" || typeof signal.addEventListener !== "function" ||
      typeof signal.removeEventListener !== "function") throw Error("check")
  if (signal.aborted) throw Error("canceled")
  const { sid, controlToken } = control
  const bridge = injected ?? await desktop()
  if (signal.aborted) throw Error("canceled")

  // A native dialog may outlive its panel. Let the queue drain immediately,
  // but keep observing the choice to release any subsequently issued ticket.
  let abort: () => void
  const stopped = new Promise<never>((_, reject) => {
    abort = () => reject(Error("canceled"))
    signal.addEventListener("abort", abort, { once: true })
  })
  const choose = async () => {
    let result: unknown
    try { result = await bridge.invoke("rdp_save_choose", { sid, controlToken, name, title }) }
    catch (reason) {
      const error = failure(reason)
      // No POST or write is possible yet, including on pre-command hosts.
      throw error.message === "check" ? Error("saveUnavailable") : error
    }
    if (result === null) return null
    if (!exact(result, ["saveId"]) || typeof result.saveId !== "string" || !/^[0-9a-f]{32}$/.test(result.saveId))
      throw Error("check")
    if (signal.aborted) {
      void cancel(bridge, sid, result.saveId).catch(() => {})
      throw Error("canceled")
    }
    return ticket(bridge, sid, result.saveId, signal)
  }
  try {
    const choice = await Promise.race([choose(), stopped])
    if (signal.aborted) throw Error("canceled")
    return choice
  } finally { signal.removeEventListener("abort", abort!) }
}
