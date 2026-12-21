<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { rdp, type RdpControl, type ExchangeFile, type Transfer } from "@/api/rdp"
import { isWeb } from "@/utils/platform"
import { chooseNativeUpload, queuedUpload, type NativeSelection } from "@/utils/rdpNativeUpload"
import type { UploadChoice } from "@/utils/rdpDesktopFiles"
import { copyText } from "@/utils/clipboard"
import { component, defaults, downloadTotal, fileMessage, placement, transferMessage, uploadOutcome, uploadRoot, readableBytes, relative, validateBatch,
  queuedSave, unconfirmedSave, validTransferId, type Item, type Limits, type Source } from "@/utils/rdpFiles"
import { chooseNativeSave, type NativeSaveTicket } from "@/utils/rdpNativeSave"

const props = defineProps<{
  control: RdpControl; directoryDownload?: boolean; blocked: boolean; limits?: Limits; open: boolean; active: boolean
  pathAccess?: (owner: RdpControl) => boolean
  mappingSupported?: boolean
  selectionAccess?: (owner: RdpControl) => boolean
}>()
const { t } = useI18n()
const limits = computed(() => props.limits ?? defaults)
const paths = [uploadRoot, "\\\\tsclient\\AShell\\下载"]
const files = ref<ExchangeFile[]>([])
const tasks = ref<Transfer[]>([])
const loading = ref(false)
const error = ref("")
const listError = ref("")
const snapshot = ref<ExchangeFile>()
const pending = ref<string[]>([])
const scanning = ref(false)
const choosing = ref(false)
const inputKey = ref(0)
let selection = 0
let nativeSelection: NativeSelection | undefined
let activeInput: HTMLInputElement | undefined
const usedInputs = new WeakSet<HTMLInputElement>()
let accepted = new WeakSet<File>()
const pickFiles = ref<HTMLInputElement>()
const pickFolder = ref<HTMLInputElement>()
const snapshotPrompt = ref<HTMLElement>()
watch(snapshot, selected => {
  if (selected) snapshotPrompt.value?.scrollIntoView({ block: "center" })
}, { flush: "post" })
const canFolder = "webkitdirectory" in document.createElement("input")
const control = props.control
const { sid, controlToken } = control
let relinquished = false, disposed = false, sequence = 0, poll = 0
let scan: AbortController | undefined
const busy = ["queued", "startingTransfer", "snapshotting", "choosing", "uploading", "downloading", "saving", "committing", "canceling"]
interface Job {
  id: number; name: string; done: number; total: number; state: string; upload: boolean; archive: boolean
  task?: string; controller: AbortController; retry?: boolean
  nativeSave?: "started" | "unconfirmed"
  location?: ReturnType<typeof placement>
}
const jobs = ref<Job[]>([])
const sources = new Map<number, Item>()
const dismissed = ref(new Set<string>())
// Pin local uploads to their selected size. After handover only GET knows it.
const uploadSizes = new Map<string, number>()
function downloadHistory(task: Transfer) {
  const complete = task.direction === "download" && task.status === "completed" &&
    task.errorCode == null && task.placedPath == null && task.bytesDone === task.bytesTotal &&
    Number.isSafeInteger(task.bytesDone) && task.bytesDone >= 0
  if (isWeb) return complete && task.stage === "sentToBrowser" ? "sent" : "check"
  return complete && task.stage === "savedLocally" ? "saved" : "saveCheck"
}
function historyOutcome(task: Transfer) {
  return uploadOutcome(task, task.transferId, control.sid, uploadSizes.get(task.transferId) ?? -1)
}
const unmatched = computed(() => tasks.value.filter(task =>
  !dismissed.value.has(task.transferId) && !jobs.value.some(j => j.task === task.transferId))
  .map(task => {
    const location = placement(task, task.transferId, control.sid, uploadSizes.get(task.transferId) ?? -1)
    let state = task.status
    if (task.direction === "upload" && !["queued", "running"].includes(state)) state = historyOutcome(task) ?? "check"
    else if (state === "completed") state = downloadHistory(task)
    else if (!isWeb && unconfirmedSave(task, control.sid)) state = "saveCheck"
    else if (state === "running" && task.stage === "snapshot") state = "snapshotting"
    else if (state === "failed") state = transferMessage(task.errorCode, false) ?? "fileError"
    else if (!["queued","running","canceled"].includes(state)) state = "fileError"
    const errorCode = task.status === "failed" && state !== "check" && state !== "saveCheck" && transferMessage(task.errorCode, task.direction === "upload")
      ? task.errorCode : undefined
    return { ...task, errorCode, location, state, snapshot: task }
  }))
const outstanding = computed(() => choosing.value || scanning.value || !!pending.value.length || jobs.value.some(j => busy.includes(j.state)) ||
  unmatched.value.some(task => task.status === "queued" || task.status === "running"))
function showError(e: unknown) { error.value = t("rdp." + fileMessage(e, false)) }
function sameControl() { return !relinquished && props.control === control && control.sid === sid && control.controlToken === controlToken }
function ownsSession() { return !disposed && sameControl() }
function canRetrieve() { return ownsSession() && props.active && props.open }
function canSelect() {
  return canRetrieve() && !props.blocked && (!props.selectionAccess || props.selectionAccess(control))
}
// Invalidate even when Vue batches a close and reopen into one render.
// OS picker focus changes alone do not change the selection grant.
function releaseSelection() {
  const previous = nativeSelection
  nativeSelection = undefined
  if (previous) void previous.release().catch(() => {})
}
function invalidateSelection() {
  releaseSelection()
  selection++
  activeInput = undefined
  inputKey.value++
  choosing.value = false
  pending.value = []
  scan?.abort()
  scan = undefined
  scanning.value = false
}
function stopScan() {
  cancelSnapshot()
  invalidateSelection()
}
// Called before the parent awaits the render that opens this panel.
function reserveDrop() {
  if (!ownsSession() || pending.value.length || scanning.value) {
    if (canSelect()) error.value = t("rdp.busyFiles")
    return
  }
  invalidateSelection()
  const request = selection
  return () => request === selection && canSelect()
}
async function scanSelection(collect: (signal: AbortSignal) => Promise<Source[]>, chosen?: NativeSelection) {
  if (scanning.value || !canSelect()) return
  const controller = scan = new AbortController()
  scanning.value = true
  error.value = ""
  try {
    const items = await collect(controller.signal)
    if (controller.signal.aborted || !canSelect()) return
    const submitted = enqueue(items)
    // From here the queued sources own the batch, including while the panel is closed.
    if (submitted && chosen) nativeSelection = undefined
  } catch (e) { if (!controller.signal.aborted && canSelect()) showError(e) }
  finally {
    if (chosen && nativeSelection === chosen) releaseSelection()
    if (scan === controller) { scan = undefined; scanning.value = false }
  }
}
function offerLocal(paths: readonly string[]) {
  if (isWeb || !canSelect()) return
  if (pending.value.length || scanning.value) { error.value = t("rdp.busyFiles"); return }
  invalidateSelection()
  return chooseLocal({ kind: "drop", paths })
}
function confirmLocal(names: string[]) {
  return async () => {
    const chosen = nativeSelection
    if (isWeb || !chosen || names !== pending.value || !names.length || !canSelect()) return
    pending.value = []
    await scanSelection(() => chosen.collect(control, limits.value), chosen)
  }
}
function pickNative(folder: boolean) {
  if (isWeb || !canSelect() || choosing.value || scanning.value || pending.value.length) return
  return chooseLocal({ kind: folder ? "folder" : "files" })
}
async function chooseLocal(choice: UploadChoice) {
  const request = ++selection
  const current = () => request === selection && canSelect()
  choosing.value = true
  error.value = ""
  try {
    const chosen = await chooseNativeUpload(control, choice, limits.value, current)
    if (!chosen) return
    if (!current()) { void chosen.release().catch(() => {}); return }
    nativeSelection = chosen
    pending.value = chosen.names
  } catch (e) { if (current()) showError(e) }
  finally { if (request === selection) choosing.value = false }
}
function dropEntries(entries: FileSystemEntry[]) {
  if (!isWeb) return
  return scanSelection(async signal => {
    const items: Source[] = []
    let visited = 0
    // Reject the whole batch if any directory page or file cannot be read.
    async function read<T>(start: (ok: (value: T) => void, fail: () => void) => void) {
      try { return await new Promise<T>((ok, fail) => start(ok, () => fail())) }
      catch { throw Error("useFolder") }
    }
    async function collect(entry: FileSystemEntry, prefix: string) {
      signal.throwIfAborted()
      if (++visited > 2048) throw Error("quota")
      if (!entry || !entry.name || entry.isFile === entry.isDirectory) throw Error("useFolder")
      const rel = relative(prefix + entry.name, entry.name)
      if (entry.isFile) {
        const file = await read<File>((ok, fail) => (entry as FileSystemFileEntry).file(ok, fail))
        if (!file || file.name !== entry.name) throw Error("useFolder")
        if (items.length >= limits.value.fileCount) throw Error("quota")
        items.push({ file, name: file.name, size: file.size, relativePath: rel })
      } else if (entry.isDirectory) {
        let reader: FileSystemDirectoryReader
        try { reader = (entry as FileSystemDirectoryEntry).createReader() }
        catch { throw Error("useFolder") }
        const start = items.length
        for (;;) {
          signal.throwIfAborted()
          const batch = await read<FileSystemEntry[]>((ok, fail) => reader.readEntries(ok, fail))
          if (!Array.isArray(batch)) throw Error("useFolder")
          if (!batch.length) break
          for (const child of batch) await collect(child, rel + "/")
        }
        if (items.length === start) throw Error("useFolder")
      } else throw Error("useFolder")
    }
    for (const entry of entries) await collect(entry, "")
    return items
  })
}
function addFiles(selected: File[]) {
  if (!isWeb || !canSelect()) return
  if (scanning.value) { showError(Error("busyFiles")); return }
  if (selected.length > limits.value.fileCount) { showError(Error("quota")); return }
  enqueue(selected.map(file => ({ file, name: file.name, size: file.size, relativePath: file.webkitRelativePath || file.name })))
}
async function pickWeb(folder: boolean) {
  if (!isWeb || !canSelect() || scanning.value) return
  const field = folder ? pickFolder : pickFiles
  if (!field.value) return
  const request = ++selection
  activeInput = undefined
  // A previous dialog may still deliver change/cancel to its original node.
  if (usedInputs.has(field.value)) {
    inputKey.value++
    await nextTick()
  }
  const input = field.value
  if (request !== selection || !canSelect() || !input || usedInputs.has(input)) return
  usedInputs.add(input)
  accepted = new WeakSet<File>()
  activeInput = input
  input.click()
}
function cancelPick(event: Event) {
  if (activeInput && event.target === activeInput) invalidateSelection()
}
function pick(event: Event) {
  const input = event.target as HTMLInputElement
  if (!isWeb || !input || input !== activeInput || (input !== pickFiles.value && input !== pickFolder.value) || !canSelect()) return
  const selected = Array.from(input.files ?? [])
  input.value = ""
  if (input !== pickFolder.value) activeInput = undefined
  if (selected.length > limits.value.fileCount) { showError(Error("quota")); return }
  if (!selected.length || selected.some(file => !file || (input === pickFolder.value && !file.webkitRelativePath?.includes("/")))) {
    activeInput = undefined
    error.value = t("rdp.useFolder")
    return
  }
  // A directory can arrive in separate batches. Never replay the same File.
  if (selected.some(file => accepted.has(file))) {
    if (!selected.every(file => accepted.has(file))) error.value = t("rdp.useFolder")
    return
  }
  for (const file of selected) accepted.add(file)
  addFiles(selected)
}

async function refresh() {
  if (loading.value || !ownsSession()) return
  loading.value = true
  try {
    // A poll issued before the native claim cannot describe its outcome.
    const claimed = new Set(jobs.value.filter(job => job.nativeSave === "started").map(job => job.id))
    const [incoming, history] = await Promise.all([rdp.files(control), rdp.tasks(control)])
    if (!ownsSession()) return
    files.value = incoming.filter(f => f.directory === true ? props.directoryDownload === true : f.directory === undefined || f.directory === false)
    const seen = new Set<string>()
    const duplicates = new Set<string>()
    const current = history.filter(task => {
      if (task?.sid !== control.sid || !validTransferId(task.transferId)) return false
      if (seen.has(task.transferId)) duplicates.add(task.transferId)
      seen.add(task.transferId)
      return (task.direction === "upload" || (task.direction === "download" &&
        task.stage !== "upload" && task.stage !== "placed")) && typeof task.status === "string" &&
        Number.isSafeInteger(task.bytesDone) && task.bytesDone >= 0 &&
        (task.bytesTotal == null || (Number.isSafeInteger(task.bytesTotal) && task.bytesTotal >= task.bytesDone))
    })
    const previous = new Map(tasks.value.map(task => [task.transferId, task] as const))
    tasks.value = current.filter(task => !duplicates.has(task.transferId)).map(task => {
      // A GET started before DELETE may still report a running task.
      const prior = previous.get(task.transferId)
      if (prior && historyOutcome(prior)) {
        const size = uploadSizes.get(task.transferId) ?? -1
        const upgrade = prior.status === "completed" && !placement(prior, task.transferId, control.sid, size)?.path &&
          placement(task, task.transferId, control.sid, size)?.path
        if (!upgrade) return prior
      }
      if (task.direction === "upload" && task.bytesTotal != null && !uploadSizes.has(task.transferId) &&
          ((task.stage === "upload" && ["queued", "running"].includes(task.status)) ||
            uploadOutcome(task, task.transferId, control.sid, task.bytesTotal)))
        uploadSizes.set(task.transferId, task.bytesTotal)
      return task
    })
    listError.value = ""
    for (const job of jobs.value) {
      if (!job.task || (job.state !== "check" && !claimed.has(job.id))) continue
      const result = tasks.value.find(task => task.transferId === job.task)
      if (!result) continue
      if (claimed.has(job.id)) {
        // Leave an outstanding invoke in charge of completion. An exact
        // saved receipt still wins over history, even if it arrives later.
        if (job.state !== "saved" && result.bytesTotal === job.total && unconfirmedSave(result, control.sid)) {
          job.nativeSave = "unconfirmed"
          finish(job, "saveCheck")
        }
        continue
      }
      if (["queued", "running"].includes(result.status)) {
        // A failed HTTP cancellation can leave an orphaned server task.
        // Keep its control visible until the server confirms the final state.
        continue
      }
      if (job.upload) resolveUpload(job, result)
      else if (result.direction === "download") {
        if (result.status === "completed") finish(job, isWeb ? downloadHistory(result) : "saveCheck", true)
        else if (result.status === "canceled") finish(job, "canceled", true)
        else if (result.status === "failed") finish(job, transferMessage(result.errorCode, false) ?? "fileError", true)
      }
    }
  } catch (e) {
    files.value = []
    listError.value = t("rdp." + fileMessage(e, false))
  } finally { loading.value = false }
}

function resolveUpload(job: Job, result: Transfer, http?: string) {
  if (!job.upload || !job.task) return false
  let state: string | undefined = uploadOutcome(result, job.task, control.sid, job.total)
  if (!state) return false
  if (state === "uploadWriteFailed" && http === "uploadReadFailed") state = http
  if (state === "fileError" && !transferMessage(result.errorCode, true) && http &&
      !["check", "cleanupFailed"].includes(http)) state = http
  if (state === "placed") job.location = placement(result, job.task, control.sid, job.total)
  job.done = result.bytesDone
  finish(job, state, state !== "placed")
  return true
}
function forget(id: number) {
  const item = sources.get(id)
  sources.delete(id)
  if (!item || !("release" in item)) return
  for (const other of sources.values()) {
    if ("release" in other && other.release === item.release) return
  }
  void item.release().catch(() => {})
}
function forgetAll() {
  for (const id of sources.keys()) forget(id)
}
function finish(job: Job, state: string, retry = false) {
  // Retrying the saved selection would submit the same conflicting path.
  if (state === "fileNameConflict") retry = false
  const source = sources.get(job.id)
  if (source && "send" in source && ["unsafePath", "blocked", "changedFile", "uploadUnavailable", "useFolder"].includes(state))
    retry = false
  job.state = state
  job.retry = retry
  if (!retry && (state !== "check" || !job.task)) forget(job.id)
}
function cancel(job: Job) {
  if (!busy.includes(job.state) || job.state === "committing") return
  job.controller.abort()
  if (job.state === "queued") finish(job, "canceled", true)
  else job.state = "canceling"
}
async function stopServer(task: string) {
  if (!sameControl()) return
  try { return await rdp.cancel(control, task) }
  catch { return undefined }
}
async function stopUnmatched(id: string) {
  const job = jobs.value.find(j => j.task === id && j.state === "check")
  const previous = tasks.value.find(task => task.transferId === id)
  if (!job && (!previous || !["queued", "running"].includes(previous.status))) return
  const result = await stopServer(id)
  if (relinquished || disposed || (job && job.state !== "check")) return
  const current = tasks.value.find(task => task.transferId === id)
  if (!job && (!current || historyOutcome(current))) return
  if (!result) error.value = t("rdp.check")
  else if (job?.upload) resolveUpload(job, result)
  else if (!job && current?.direction === "upload" && uploadOutcome(result, id, control.sid, uploadSizes.get(id) ?? -1)) {
    tasks.value = tasks.value.map(task => task === current ? result : task)
  }
  await refresh()
}

function handToBrowser(blob: Blob, name: string) {
  const a = document.createElement("a")
  const url = URL.createObjectURL(blob)
  try {
    a.href = url
    a.download = name
    document.body.appendChild(a)
    a.click()
  } finally {
    a.remove()
    window.setTimeout(() => URL.revokeObjectURL(url), 1500)
  }
}

// A task snapshot describes the server. Only the invoking window can verify
// publication, even if another controller sees the final byte count first.
async function saveDesktop(job: Job, file: ExchangeFile) {
  const { signal } = job.controller
  const eligible = () => canRetrieve() && !signal.aborted && (!job.archive || props.directoryDownload === true)
  let ticket: NativeSaveTicket | null = null
  try {
    if (!eligible()) return finish(job, "canceled", true)
    job.state = "choosing"
    ticket = await chooseNativeSave(control, job.name, t("rdp.saveAs"), signal)
    if (!ticket || !eligible()) return finish(job, "canceled", true)
    job.state = job.archive ? "snapshotting" : "startingTransfer"
    const task = await rdp.start(control, {
      direction: "download", fileId: file.fileId, ...(job.archive ? { confirmSnapshot: true as const } : {}),
    })
    if (!ownsSession()) return
    if (!queuedSave(task, control.sid)) {
      if (validTransferId(task?.transferId) && task.sid === control.sid && task.direction === "download" &&
          (task.status === "failed" || task.status === "canceled")) {
        job.task = task.transferId
        return finish(job, task.status === "canceled" ? "canceled" : transferMessage(task.errorCode, false) ?? "fileError", true)
      }
      return finish(job, "saveCheck")
    }
    job.task = task.transferId
    if (!eligible()) {
      void stopServer(job.task)
      return finish(job, "canceled", true)
    }
    job.total = downloadTotal(file, task, limits.value)
    job.state = "saving"
    job.nativeSave = "started"
    const receipt = await ticket.save(control, task, job.total, event => {
      if (!ownsSession() || job.nativeSave === "unconfirmed") return
      job.state = event.stage
      job.done = event.bytesDone
    })
    if (!ownsSession()) return
    if (receipt.status !== "saved" || receipt.transferId !== job.task || receipt.bytesDone !== job.total)
      return finish(job, "saveCheck")
    job.done = job.total
    finish(job, "saved")
  } catch (e) {
    if (!ownsSession()) return
    // Never DELETE a claimed task or infer cancellation from the signal.
    // The channel may already be closed while the native commit succeeds.
    if (job.nativeSave === "unconfirmed") return finish(job, "saveCheck")
    if (!job.nativeSave && job.task) void stopServer(job.task)
    if (!job.nativeSave && signal.aborted) return finish(job, "canceled", true)
    const code = e instanceof Error ? e.message : ""
    if (ticket && !job.nativeSave) {
      const state = fileMessage(e, false)
      return finish(job, state === "check" ? "saveCheck" : state, state !== "check")
    }
    switch (code) {
      case "changedFile": return finish(job, "saveChanged", true)
      case "unsafePath": return finish(job, "saveUnsafe", true)
      case "blocked": return finish(job, "saveDenied")
      case "saveUnavailable":
      case "cleanupFailed": return finish(job, code)
      case "canceled":
      case "saveIO": return finish(job, code, true)
      default: return finish(job, "saveCheck")
    }
  } finally {
    if (ticket && !job.nativeSave) void ticket.release().catch(() => {})
  }
}

// A failed invoke can race publication. Look up the exact task before
// cleaning up an unclaimed POST. Never replay a send or cancel a running
// stream solely because its reply was lost.
async function reconcileNative(job: Job, reason: unknown) {
  const id = job.task!
  const canceled = () => job.controller.signal.aborted
  const state = fileMessage(reason, true)
  if (!sameControl()) return
  if (!canceled()) {
    let history: Transfer[] = []
    try { history = await rdp.tasks(control) } catch { /* leave uncertain results visible */ }
    if (!sameControl()) return
    const matches = Array.isArray(history) ? history.filter(task => task?.transferId === id) : []
    const result = matches.length === 1 ? matches[0] : undefined
    if (result && resolveUpload(job, result, state)) return
    if (!canceled() && (!result || !queuedUpload(result, sid, job.total) || state === "check")) {
      if (state !== "check") error.value = t("rdp." + state)
      return finish(job, "check")
    }
  }
  const result = await stopServer(id)
  if (!sameControl()) return
  if (result && uploadOutcome(result, id, sid, job.total) === "canceled" && !canceled())
    return finish(job, state, true)
  if (!result || !resolveUpload(job, result, state)) finish(job, "check")
}

async function transfer(job: Job) {
  const item = sources.get(job.id)
  const signal = job.controller.signal
  if (!ownsSession() || !item || signal.aborted) return
  const stage = (state: string) => {
    signal.throwIfAborted()
    job.state = state
    job.done = 0
    return (n: number) => { if (job.state === state) job.done = Math.min(job.total, n) }
  }
  if (!isWeb && "fileId" in item) return saveDesktop(job, item)
  let received = false
  try {
    if ((job.upload && props.blocked) || (job.archive && props.directoryDownload !== true)) throw Error("DENIED")
    const body = "file" in item ? item.file : undefined
    const archive = job.archive
    stage(archive ? "snapshotting" : "startingTransfer")
    const task = await rdp.start(control, "fileId" in item
      ? { direction: "download", fileId: item.fileId, ...(archive ? { confirmSnapshot: true as const } : {}) }
      : { direction: "upload", name: item.name, size: item.size, relativePath: item.relativePath })
    if (!sameControl()) return
    if ("send" in item) {
      if (dismissed.value.has(task?.transferId) || jobs.value.some(other => other.task === task?.transferId))
        return finish(job, "check")
      if (!queuedUpload(task, sid, job.total)) {
        // A terminal rejection at creation is safe to show. No bytes have been offered.
        if (task?.status === "failed" && uploadOutcome(task, task.transferId, sid, job.total)) {
          job.task = task.transferId
          resolveUpload(job, task)
          return
        }
        return finish(job, "check")
      }
    }
    if (!validTransferId(task?.transferId) || task.sid !== control.sid ||
        task.direction !== (job.upload ? "upload" : "download")) throw Error("check")
    job.task = task.transferId
    if (job.upload) {
      uploadSizes.set(job.task, job.total)
      if (resolveUpload(job, task)) return
      if (task.bytesTotal !== job.total || (task.status != null && task.status !== "queued") ||
          (task.stage != null && task.stage !== "upload") || (task.bytesDone != null && task.bytesDone !== 0) ||
          task.errorCode != null || task.placedPath != null) return finish(job, "check")
    }
    signal.throwIfAborted()
    if (!job.upload && (task.status === "failed" || task.status === "canceled")) {
      finish(job, task.status === "canceled" ? "canceled" : transferMessage(task.errorCode, false) ?? "fileError", true)
      return
    }
    if ("fileId" in item) job.total = downloadTotal(item, task, limits.value)
    const progress = stage(job.upload ? "uploading" : "downloading")
    if ("send" in item) {
      if (isWeb || props.blocked || !ownsSession()) throw Error("blocked")
      const result = await item.send(control, task, signal, progress)
      if (!ownsSession()) return
      if (!resolveUpload(job, result)) throw Error("check")
    } else if (isWeb && body) {
      const result = await rdp.upload(control, job.task, body, signal, progress)
      if (!resolveUpload(job, result)) throw Error("check")
    } else if (isWeb) {
      const response = await rdp.download(control, job.task, signal, progress)
      signal.throwIfAborted()
      const blob = response.data
      if (blob.size !== job.total || blob.type !== "application/octet-stream" ||
        !/^attachment\b/i.test(String(response.headers["content-disposition"]))) throw Error("changedFile")
      received = true
      job.done = job.total
      handToBrowser(blob, job.name)
      finish(job, "browser")
    } else throw Error("usePicker")
  } catch (e) {
    if ("send" in item && job.task) return reconcileNative(job, e)
    const state = fileMessage(e, job.upload)
    const result = job.task && !received ? await stopServer(job.task) : undefined
    if (!job.upload && state === "cleanupFailed") return finish(job, "cleanupFailed", true)
    if (job.upload && job.task) {
      // The PUT may have committed even if the response was lost. A poll
      // can also have observed the terminal state while DELETE was pending.
      const observed = tasks.value.find(task => task.transferId === job.task)
      if (result?.status === "completed" && resolveUpload(job, result)) return
      if (observed && resolveUpload(job, observed, state)) return
      if (result && resolveUpload(job, result, state)) return
      // Legacy cancellation only acknowledged cleanup, without a snapshot.
      if (!result || result.status !== "canceled" || Object.keys(result).length !== 1) return finish(job, "check")
    }
    if (job.task && !received && !result) finish(job, "check")
    else if (signal.aborted) finish(job, "canceled", true)
    else finish(job, state, state !== "check")
  }
}
let queue = Promise.resolve()
function requestDownload(file: ExchangeFile, previous?: Job) {
  if (!canRetrieve()) return
  const current = files.value.find(f => f.fileId === file.fileId && f.name === file.name &&
    f.directory === file.directory && f.ready === true)
  if (!current || (current.directory && props.directoryDownload !== true)) {
    showError(Error("notReady"))
    return
  }
  if (current.directory) {
    if (!component(current.name)) { showError(Error("unsafePath")); return }
    snapshot.value = current
    retrySnapshot = previous
  } else if (enqueue([current]) && previous) clear(previous)
}
let retrySnapshot: Job | undefined
function cancelSnapshot() {
  snapshot.value = undefined
  retrySnapshot = undefined
}
function confirmSnapshot() {
  const selected = snapshot.value
  const previous = retrySnapshot
  cancelSnapshot()
  if (!selected || !canRetrieve() || props.directoryDownload !== true) return
  const current = files.value.find(f => f.directory === true && f.fileId === selected.fileId &&
    f.name === selected.name && f.size === selected.size && f.ready === true)
  if (!current) { showError(Error("notReady")); return }
  if (enqueue([current], true) && previous) clear(previous)
}
function enqueue(items: Item[], confirmed = false) {
  if (!canRetrieve() || (props.blocked && items.some(item => !("fileId" in item)))) return
  try {
    if (items.some(item => "fileId" in item && item.directory && (!confirmed || !props.directoryDownload))) return
    const local = jobs.value.filter(j => (!j.task || !tasks.value.some(task => task.transferId === j.task)) &&
      (busy.includes(j.state) || j.state === "placed" || j.state === "check"))
    const used = items.every(item => "fileId" in item) ? 0 : files.value.reduce((sum, f) => sum + f.size, 0) +
      tasks.value.reduce((sum, task) => sum + (task.direction === "upload" &&
        !["canceled", "failed"].includes(task.status) ? task.bytesTotal ?? 0 : 0), 0) +
      local.reduce((sum, j) => sum + (j.upload ? j.total : 0), 0)
    validateBatch(items, limits.value, local.length + tasks.value.length, used)
    if (jobs.value.length + items.length > defaults.fileCount) throw Error("quota")
    error.value = ""
  } catch (e) { showError(e); return }
  for (const item of items) {
    const id = ++sequence
    sources.set(id, item)
    const upload = !("fileId" in item)
    const archive = !upload && item.directory === true
    jobs.value.push({ id, upload, archive, name: upload ? item.relativePath : item.name + (archive ? ".zip" : ""),
      total: archive ? 0 : item.size,
      done: 0, state: "queued", controller: new AbortController() })
    const job = jobs.value.at(-1)!
    queue = queue.then(() => transfer(job))
  }
  void queue.then(() => refresh())
  return true
}
function retry(job: Job) {
  const item = sources.get(job.id)
  if (!job.retry || !item) return
  if ("fileId" in item) return requestDownload(item, job)
  if (!canSelect()) return
  const request = selection
  if ("send" in item && (!window.confirm(t("rdp.retryRead", { path: item.relativePath })) ||
      request !== selection || !canSelect() || sources.get(job.id) !== item)) return
  if (enqueue([item])) clear(job)
}
function clear(job?: Job) {
  jobs.value = jobs.value.filter(j => {
    if ((job && job !== j) || busy.includes(j.state) || (j.state === "check" && j.task)) return true
    forget(j.id)
    if (j.task) dismissed.value.add(j.task)
    return false
  })
}
// Do not abort a request already carrying file bytes. The next controller
// subscribes to the same task IDs. Never issue another request with the old token.
function relinquish() {
  relinquished = true
  stopScan()
  clearInterval(poll)
  for (const job of jobs.value) {
    if (!job.task) job.controller.abort()
  }
  forgetAll()
  return queue
}
// Explicit revocation retires even in-flight work. The sharing request
// closes the session, so don't race it with individual transfer DELETEs.
function revoke() {
  void relinquish()
  for (const job of jobs.value) job.controller.abort()
}
function cancelAll() {
  if (relinquished) return
  stopScan()
  for (const job of jobs.value) {
    if (job.state === "check" && job.task) void stopUnmatched(job.task)
    else cancel(job)
  }
  for (const task of unmatched.value) {
    if (["queued", "running"].includes(task.status)) void stopUnmatched(task.transferId)
  }
}
function canCopy() {
  return canSelect() && props.pathAccess?.(control) === true
}
let copyRevision = 0, copyRequest = 0
watch(canCopy, () => { copyRevision++ }, { flush: "sync" })

// Bind the particular grant and row at render time. A detached button must
// not gain access when a panel reopens or a different controller takes over.
function copy(path: string, row?: Job | Transfer) {
  const access = props.pathAccess, revision = copyRevision
  const current = () => {
    if (revision !== copyRevision || access !== props.pathAccess || !canCopy()) return false
    if (!row) return paths.includes(path)
    if ("controller" in row) return jobs.value.includes(row) && row.upload && !!row.task &&
      row.state === "placed" && row.location?.unc === path && !dismissed.value.has(row.task)
    return unmatched.value.some(task => task.snapshot === row && task.state === "placed" && task.location?.unc === path)
  }
  return async () => {
    if (!current()) return
    const request = ++copyRequest
    const previous = error.value
    try { await copyText(path) }
    catch {
      if (request === copyRequest && previous === error.value && current()) error.value = t("rdp.manual")
    }
  }
}
watch(() => props.open && props.active && ownsSession(), show => {
  if (show) return void refresh()
  stopScan()
  // Invalidate pending dialogs and unclaimed tickets, even on a quick reopen.
  if (isWeb) return
  for (const job of jobs.value) {
    if (!job.upload && !job.task) cancel(job)
  }
}, { flush: "sync" })
watch(canSelect, allowed => {
  if (!allowed && !isWeb && (nativeSelection || choosing.value)) invalidateSelection()
}, { flush: "sync" })
watch(() => props.blocked, blocked => {
  if (blocked) {
    // Keep retrieval and already claimed uploads running.
    invalidateSelection()
    for (const job of jobs.value) {
      if (job.upload && ["queued", "startingTransfer"].includes(job.state)) cancel(job)
    }
  }
  void refresh()
}, { flush: "sync" })
onMounted(() => {
  void refresh()
  poll = window.setInterval(() => { if (props.open && props.active) void refresh() }, 4000)
})
onBeforeUnmount(() => {
  disposed = true
  clearInterval(poll)
  cancelAll()
  forgetAll()
})
defineExpose({ addFiles, dropEntries, offerLocal, reserveDrop, invalidateSelection, outstanding, cancelAll, relinquish, revoke })
</script>

<template>
  <div class="exchange">
    <p v-if="canCopy()">{{ t("rdp.exchange") }}</p>
    <details class="limits">
      <summary>{{ t("rdp.limits", { size: readableBytes(limits.fileBytes), count: limits.fileCount, session: readableBytes(limits.sessionBytes) }) }}</summary>
      {{ t("rdp.limits", { size: limits.fileBytes + " B", count: limits.fileCount, session: limits.sessionBytes + " B" }) }}
    </details>
    <p>{{ t(directoryDownload ? "rdp.snapshotHint" : "rdp.archiveHint") }}</p>
    <p v-if="!isWeb && !mappingSupported">{{ t("rdp.noMapping") }}</p>
    <template v-if="!blocked">
      <template v-if="canCopy()">
        <div v-for="path in paths" :key="path"><code>{{ path }}</code> <button :onClick="copy(path)">{{ t("rdp.copy") }}</button></div>
      </template>
      <template v-if="isWeb">
        <input :key="'files-' + inputKey" ref="pickFiles" hidden :disabled="scanning" multiple type="file" @change="pick" @cancel="cancelPick">
        <input v-if="canFolder" :key="'folder-' + inputKey" ref="pickFolder" hidden :disabled="scanning" multiple type="file" webkitdirectory @change="pick" @cancel="cancelPick">
        <button :disabled="scanning" @click="pickWeb(false)">{{ t("rdp.upload") }}</button>
        <button v-if="canFolder" :disabled="scanning" @click="pickWeb(true)">{{ t("rdp.folder") }}</button>
        <p v-else>{{ t("rdp.useFolder") }}</p>
      </template>
      <template v-else>
        <button :disabled="choosing || scanning || !!pending.length" @click="pickNative(false)">{{ t("rdp.upload") }}</button>
        <button :disabled="choosing || scanning || !!pending.length" @click="pickNative(true)">{{ t("rdp.folder") }}</button>
        <section v-if="pending.length" :key="inputKey">
          <p>{{ t("rdp.reviewPaths") }}</p>
          <ul><li v-for="(name, i) in pending" :key="i"><bdi>{{ name }}</bdi></li></ul>
          <button :onClick="confirmLocal(pending)">{{ t("rdp.confirmUpload") }}</button>
          <button @click="stopScan">{{ t("rdp.cancel") }}</button>
        </section>
      </template>
      <p v-if="scanning">{{ t("rdp.scanning") }} <button @click="stopScan">{{ t("rdp.cancel") }}</button></p>
    </template>
    <div class="retrieval">
      <div><button :disabled="loading" @click="refresh">{{ t(loading ? "rdp.loading" : "rdp.refresh") }}</button></div>
      <p v-if="listError" role="alert">{{ listError }}</p>
      <p v-else-if="!loading && !files.length">{{ t("rdp.empty") }}</p>
      <section v-if="snapshot" ref="snapshotPrompt" class="snapshot" role="group" aria-live="polite">
        <p><bdi>{{ snapshot.name }}</bdi> · {{ t("rdp.snapshotConfirm") }}</p>
        <button @click="confirmSnapshot">{{ t("rdp.snapshotAction") }}</button>
        <button @click="cancelSnapshot">{{ t("rdp.cancel") }}</button>
      </section>
      <div v-for="file in files" :key="file.fileId">
        <bdi>{{ file.name }}</bdi> · {{ file.size }} B
        <button :disabled="!file.ready || !!snapshot" @click="requestDownload(file)">{{ t(!file.ready ? "rdp.writing" : file.directory ? "rdp.folderZip" : isWeb ? "rdp.download" : "rdp.saveAs") }}</button>
      </div>
    </div>
    <p v-if="error" role="alert">{{ error }}</p>
    <template v-if="jobs.length || unmatched.length">
      <strong>{{ t("rdp.jobs") }}</strong>
      <button v-if="outstanding" @click="cancelAll">{{ t("rdp.cancelAll") }}</button>
      <button v-if="jobs.length" @click="clear()">{{ t("rdp.clearJobs") }}</button>
    </template>
    <section v-for="job in jobs" :key="job.id">
      <bdi>{{ job.name }}</bdi> · {{ t(job.upload ? "rdp.up" : "rdp.down") }}
      <div role="status">{{ t('rdp.' + job.state) }} <span v-if="job.total || !job.archive">· {{ job.done }} / {{ job.total }} B</span></div>
      <template v-if="job.location">
        <div v-if="job.location.path && job.location.path !== job.name" class="actual">
          {{ t("rdp.placedAt") }} <bdi>{{ job.location.path }}</bdi>
        </div>
        <button v-if="job.location.unc && canCopy()" :onClick="copy(job.location.unc, job)">{{ t("rdp.copyRemotePath") }}</button>
        <p v-else-if="!job.location.path">{{ t("rdp.placedUnknown") }}</p>
      </template>
      <progress v-if="job.total && busy.includes(job.state)" :value="job.done" :max="job.total" />
      <button v-if="busy.includes(job.state)" :disabled="['committing','canceling'].includes(job.state)" @click="cancel(job)">{{ t("rdp.cancel") }}</button>
      <button v-if="job.state === 'check' && job.task" @click="stopUnmatched(job.task)">{{ t("rdp.cancel") }}</button>
      <button v-if="job.retry && (!job.upload || !blocked)" :disabled="!!snapshot" @click="retry(job)">{{ t("rdp.retryTransfer") }}</button>
    </section>
    <section v-for="task in unmatched" :key="task.transferId">
      {{ t(task.direction === "upload" ? "rdp.up" : "rdp.down") }} · {{ task.bytesDone }} / {{ task.bytesTotal ?? "?" }} B
      <span role="status">{{ t('rdp.' + task.state) }}</span>
      <template v-if="task.location">
        <div v-if="task.location.path" class="actual">{{ t("rdp.placedAt") }} <bdi>{{ task.location.path }}</bdi></div>
        <button v-if="task.location.unc && canCopy()" :onClick="copy(task.location.unc, task.snapshot)">{{ t("rdp.copyRemotePath") }}</button>
        <p v-else-if="!task.location.path">{{ t("rdp.placedUnknown") }}</p>
      </template>
      <progress v-if="task.bytesTotal && task.status === 'running'" :value="task.bytesDone" :max="task.bytesTotal" />
      <button v-if="['queued','running'].includes(task.status)" @click="stopUnmatched(task.transferId)">{{ t("rdp.cancel") }}</button>
      <code v-if="task.errorCode">{{ task.errorCode }}</code>
    </section>
  </div>
</template>
<style scoped>
.exchange { overflow-wrap: anywhere; user-select: text; }
.exchange .actual bdi { display: block; white-space: pre-wrap; overflow-wrap: anywhere; }
.limits { white-space: normal; min-width: 0; }
.limits summary { cursor: pointer; }
.exchange label, .exchange div, .exchange p { display: block; margin: .65em 0; }
.exchange section { border-top: 1px solid var(--ashell-border,#8885); padding: .7em 0; }
.exchange .snapshot { padding: .65em; border: 1px solid var(--ashell-border,#8885);
  background: #548dff12; border-radius: 6px; }
.exchange ul { max-height: 12em; overflow: auto; padding-left: 1.4em; }
.exchange [role=alert] { color: var(--ashell-error,#e47764); }
button, input, progress { max-width: 100%; }
button { overflow-wrap: anywhere; }
progress { display: block; width: 100%; accent-color: var(--ashell-primary,#478fee); }
</style>
