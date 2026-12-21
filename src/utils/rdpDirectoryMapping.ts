import type { RdpCapabilities, RdpControl } from "../api/rdp"

export type MappingMode = "readOnly" | "readWrite"
export type MappingStage = "idle" | "choosing" | "selected" | "binding" | "error"
type Bridge = (command: string, args: Record<string, unknown>) => Promise<unknown>

export function mappingSupport(desktop: boolean, caps?: RdpCapabilities) {
  const readOnly = desktop && caps?.directoryMappingVersion === 1 &&
    caps.directoryMappingReadOnly === true && caps.fileTransfer === true && caps.handover === true
  // A legacy write flag alone does not specify what the remote can change.
  const readWrite = readOnly && caps.directoryMappingWrite === true &&
    caps.directoryMappingWriteScope === "createFiles" &&
    Object.hasOwn(caps, "directoryMappingWrite") && Object.hasOwn(caps, "directoryMappingWriteScope")
  return { readOnly, readWrite }
}

export function mappingPermission(value: unknown) {
  return value === "allowed" || value === "denied" || value === "negotiating" ? value : "unknown"
}

async function native(command: string, args: Record<string, unknown>) {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) throw Error()
  return (await import("@tauri-apps/api/core")).invoke(command, args)
}

function record(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value)
}
function validId(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{32}$/.test(value)
}

// Keep tickets out of reactive state. Invalidation also wakes a login waiting
// on bind so the caller can close the unattached session immediately.
export function createDirectoryMapping(render: (stage: MappingStage) => void, invoke: Bridge = native) {
  let revision = 0
  let selection: { mappingId: string; hostId: number; mode: MappingMode } | undefined
  let interrupt: (() => void) | undefined

  async function discard(mappingId: string) {
    try { return await invoke("rdp_mapping_discard", { mappingId }) === true }
    catch { return false }
  }
  function clear() {
    revision++
    interrupt?.()
    interrupt = undefined
    const old = selection
    selection = undefined
    render("idle")
    if (old) void discard(old.mappingId)
  }
  async function choose(hostId: number, mode: MappingMode) {
    if (interrupt || !Number.isSafeInteger(hostId) || hostId <= 0 ||
        (mode !== "readOnly" && mode !== "readWrite")) return
    clear()
    const stamp = revision
    render("choosing")
    try {
      const reply = await invoke("rdp_mapping_choose", { hostId, mode })
      if (reply === null) {
        if (stamp === revision) render("idle")
        return
      }
      if (!record(reply) || !validId(reply.mappingId)) throw Error()
      if (stamp !== revision || Object.keys(reply).length !== 3 ||
          reply.remoteName !== "AShellDir" || reply.mode !== mode) {
        void discard(reply.mappingId)
        throw Error()
      }
      selection = { mappingId: reply.mappingId, hostId, mode }
      render("selected")
    } catch {
      if (stamp === revision) render("error")
    }
  }
  async function bind(owner: RdpControl, hostId: number, mode: MappingMode) {
    const ticket = selection
    if (!ticket || interrupt) return false
    const stamp = revision
    let timer: ReturnType<typeof setTimeout> | undefined
    try {
      if (ticket.hostId !== hostId || ticket.mode !== mode ||
          typeof owner.sid !== "string" || !owner.sid.trim() ||
          typeof owner.controlToken !== "string" || !owner.controlToken.trim()) return false
      render("binding")
      const stopped = new Promise<null>(resolve => {
        interrupt = () => resolve(null)
        timer = setTimeout(interrupt, 8000)
      })
      const reply = await Promise.race([stopped, invoke("rdp_mapping_bind", {
        sid: owner.sid, controlToken: owner.controlToken, mappingId: ticket.mappingId,
      })])
      if (revision !== stamp || !record(reply) || Object.keys(reply).length !== 3 ||
          reply.remoteName !== "AShellDir" || reply.mode !== mode || reply.status !== "bound") return false
      selection = undefined
      return true
    } catch {
      return false
    } finally {
      clearTimeout(timer)
      if (revision === stamp) clear()
    }
  }
  return { choose, clear, bind }
}
