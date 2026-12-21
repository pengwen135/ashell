import type { NativeSource } from "./rdpNativeUpload"
import type { ExchangeFile, Transfer } from "../api/rdp"

export interface Limits { fileCount: number; fileBytes: number; sessionBytes: number }
export function readableBytes(bytes: number) {
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"]
  let index = 0, value = bytes
  while (value >= 1024 && index < units.length - 1) { value /= 1024; index++ }
  return Number(value.toFixed(2)) + " " + units[index]
}
export const defaults: Limits = { fileCount: 512, fileBytes: 256 * 1024 ** 2, sessionBytes: 1024 ** 3 }
export type Source = { name: string; size: number; relativePath: string } &
  ({ file: File } | NativeSource)
export type Item = Source | ExchangeFile
const encoder = new TextEncoder()
export function component(name: string) {
  return !!name && encoder.encode(name).length <= 200 &&
    !/[<>:"/\\|?*\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069\ufffd]|[ .]$/u.test(name) &&
    !/^(con|nul|prn|aux|clock\$|conin\$|conout\$|com[0-9¹²³]|lpt[0-9¹²³])$/i.test(name.split(".")[0]!.trimEnd())
}
function safeRelative(path: string) {
  if (path.length > 1024 || encoder.encode(path).length > 1024 || /[\ud800-\udfff]/u.test(path)) return false
  const segments = path.split("/")
  return segments.length <= 16 && segments.every(component)
}
export function relative(path: string, name: string) {
  if (!safeRelative(path) || path.slice(path.lastIndexOf("/") + 1) !== name) throw Error("unsafePath")
  return path
}
export function checkSize(size: number, limits: Limits) {
  if (!Number.isSafeInteger(size) || size < 0 || size > limits.fileBytes) throw Error("quota")
}
export function validateBatch(items: Item[], limits: Limits, count = 0, bytes = 0) {
  if (!items.length) throw Error("useFolder")
  for (const item of items) {
    // Directory listings report uncompressed content, not the attachment length.
    if ("fileId" in item && item.directory === true) {
      if (!Number.isSafeInteger(item.size) || item.size < 0 || item.size > limits.sessionBytes) throw Error("quota")
    } else checkSize(item.size, limits)
    if ("fileId" in item) {
      if (!item.ready || !item.fileId || !component(item.name)) throw Error("notReady")
    } else {
      relative(item.relativePath, item.name)
      bytes += item.size
    }
    if (++count > limits.fileCount || bytes > limits.sessionBytes) throw Error("quota")
  }
}

export function queuedSave(task: Transfer, sid: string) {
  return typeof task?.transferId === "string" && /^[a-zA-Z0-9_-]{1,128}$/.test(task.transferId) &&
    task.sid === sid && task.direction === "download" && task.status === "queued" &&
    task.stage === "download" && task.bytesDone === 0 && task.errorCode == null && task.placedPath == null &&
    typeof task.bytesTotal === "number" && Number.isSafeInteger(task.bytesTotal) && task.bytesTotal >= 0
}

// Desktop history only. Older hosts folded post-publication verification
// errors into file I/O failures, including for a zero-length download.
export function unconfirmedSave(task: Transfer, sid: string) {
  if (task.sid !== sid || !validTransferId(task.transferId) || task.direction !== "download" ||
      task.status !== "failed" || (task.stage !== undefined && task.stage !== "download") ||
      task.placedPath != null || !Number.isSafeInteger(task.bytesDone) || task.bytesDone < 0 ||
      (task.bytesTotal != null && (!Number.isSafeInteger(task.bytesTotal) || task.bytesTotal < task.bytesDone))) return false
  return task.errorCode === "RDP_SAVE_UNCONFIRMED" ||
    (task.errorCode === "RDP_FILE_IO" && task.bytesDone === task.bytesTotal)
}

export function downloadTotal(file: ExchangeFile, task: Transfer, limits: Limits) {
  const size = task.bytesTotal
  if (task.direction !== "download" || size == null || !Number.isSafeInteger(size) ||
      (file.directory === true ? size < 22 : size !== file.size)) throw Error("changedFile")
  if (size > (file.directory === true ? limits.sessionBytes : limits.fileBytes)) throw Error("quota")
  return size
}

export function localPath(path: string) {
  const windows = /^[A-Za-z]:[\\/]/.test(path)
  if (!windows && !path.startsWith("/")) throw Error("unsafePath")
  const sep = windows ? "\\" : "/"
  const root = windows ? path.slice(0, 2) + sep : "/"
  const parts = path.slice(root.length).split(windows ? /[\\/]/ : "/")
  if (path.length > 4096 || parts.length > 64 || !parts.every(component)) throw Error("unsafePath")
  const name = parts.at(-1)!
  const dir = root + parts.slice(0, -1).join(sep)
  return { root, parts, dir, name, sep, path: root + parts.join(sep) }
}
export const uploadRoot = "\\\\tsclient\\AShell\\上传"
export function placed(result: Transfer, id: string, sid: string, size: number) {
  return typeof id === "string" && !!id && !!sid && Number.isSafeInteger(size) && size >= 0 &&
    result?.transferId === id && result.sid === sid && result.direction === "upload" &&
    result.stage === "placed" && result.status === "completed" &&
    result.bytesTotal === size && result.bytesDone === size
}

// A verified completion can still lack a usable name on older servers.
export function placement(result: Transfer, id: string, sid: string, size: number): { path?: string; unc?: string } | undefined {
  if (!placed(result, id, sid, size)) return
  const path = result.placedPath
  if (typeof path !== "string" || !safeRelative(path)) return {}
  return { path, unc: uploadRoot + "\\" + path.replaceAll("/", "\\") }
}

// Task codes are machine values, never free-form HTTP error messages.
export function transferMessage(code: unknown, upload: boolean) {
  switch (code) {
    case "RDP_UPLOAD_READ": return upload ? "uploadReadFailed" : undefined
    case "RDP_UPLOAD_UNSAFE": return upload ? "unsafePath" : undefined
    case "RDP_UPLOAD_USE_FOLDER": return upload ? "useFolder" : undefined
    case "RDP_FILE_IO": return upload ? "uploadWriteFailed" : "fileError"
    case "RDP_TRANSFER_TIMEOUT": return upload ? "uploadTimeout" : "interrupted"
    case "RDP_UPLOAD_INTERRUPTED": return upload ? "interrupted" : undefined
    case "RDP_TRANSFER_INTERRUPTED": return "interrupted"
    case "RDP_FILE_NAME_CONFLICT": return upload ? "fileNameConflict" : undefined
    case "RDP_FILE_QUOTA": return "quota"
    case "RDP_FILE_NOT_READY": return "notReady"
    case "RDP_FILE_CHANGED":
    case "RDP_DIRECTORY_CHANGED":
    case "RDP_SNAPSHOT_CHANGED": return "changedFile"
    case "RDP_TRANSFER_LIMIT": return "busyFiles"
    case "RDP_ACCESS_DENIED": return "blocked"
    case "RDP_LENGTH_MISMATCH": return "fileError"
    default: return undefined
  }
}

export function validTransferId(id: unknown): id is string {
  return typeof id === "string" && !!id && id.trim() === id && id !== "." && id !== ".." && !/[\\/]/.test(id)
}

// A failed flush or publication can have written the entire file. Only a
// placed completion proves success. Partial/foreign responses prove neither.
export function uploadOutcome(task: Transfer, id: string, sid: string, size: number) {
  if (!validTransferId(id) || typeof sid !== "string" || !sid) return
  if (placed(task, id, sid, size)) return "placed"
  if (!task || task.transferId !== id || task.sid !== sid || task.direction !== "upload" ||
      task.stage !== "upload" || task.placedPath != null || !Number.isSafeInteger(size) || size < 0 ||
      task.bytesTotal !== size || !Number.isSafeInteger(task.bytesDone) || task.bytesDone < 0 || task.bytesDone > size) return
  if (task.status === "canceled") return "canceled"
  if (task.status === "failed") return transferMessage(task.errorCode, true) ?? "fileError"
  return undefined
}

export function fileMessage(error: unknown, upload = true) {
  const code = error instanceof Error && typeof error.message === "string" ? error.message : ""
  if (["uploadUnavailable","uploadReadFailed","uploadWriteFailed","blocked","busyFiles","quota","unsafePath","notReady","changedFile","cleanupFailed","useFolder","usePicker","check"].includes(code)) return code
  const token = code.match(/\bRDP_\w+\b/)?.[0]
  if (token) return transferMessage(token, upload) ?? (/DENIED|FORBIDDEN/.test(token) ? "blocked" : "fileError")
  if (/\b413\b/.test(code)) return "quota"
  if (/DENIED|FORBIDDEN/.test(code)) return "blocked"
  if (/\b(?:TIMEOUT|INTERRUPTED|Network Error|timeout)\b/.test(code)) return "interrupted"
  return "fileError"
}
