import { rdpStreamUrl } from "@/utils/rdp"
import { getApiInfo, request, requestRaw } from "./client"
import { isWeb } from "@/utils/platform"

export interface RdpControl { sid: string; controlToken: string }
export interface RdpCapabilities {
  framePacingV1?: boolean; nativeOverlayV1?: boolean
  audioPlaybackV1?: boolean; audioInitV1?: boolean; clipboardBoundaryV1?: boolean; textClipboardSyncV1?: boolean
  hostIdentityCheck?: boolean; textPasteV1?: boolean; textPasteConfirmV1?: boolean
  directoryMappingVersion?: number; directoryMappingReadOnly?: boolean; directoryMappingWrite?: boolean
  directoryMappingWriteScope?: "createFiles"
  fileClipboardVersion?: number; fileClipboardToRemote?: boolean; fileClipboardFromRemote?: boolean
  fileClipboardNativeCopyConfirmation?: boolean
  directoryDownload?: boolean; clipboardDirections?: boolean; nativeWindow?: boolean
  handover?: boolean; available: boolean; reason?: string; renderers: string[]; fileTransfer: boolean
  limits?: { fileCount: number; fileBytes: number; sessionBytes: number }
  dynamicResolution?: boolean; textClipboard?: boolean
}
export interface Sharing {
  textToRemote?: boolean; textFromRemote?: boolean; drive: boolean; textClipboard: boolean; fileClipboard: boolean
  fileClipboardToRemote?: boolean; fileClipboardFromRemote?: boolean
}
export interface RdpFileClipboardItem { name: string; size: number; kind?: "file" | "directory" | "imageDib" }
export interface ExchangeFile { directory?: boolean; fileId: string; name: string; size: number; ready: boolean }
export interface Transfer {
  transferId: string; sid: string; direction: string; stage: string; status: string
  bytesDone: number; bytesTotal?: number | null; errorCode?: string; placedPath?: string
}

const root = "/api/rdp"
const noStore = { "Cache-Control": "no-store" }
const id = (value: string) => {
  if (!value || value === "." || value === ".." || /[\\/]/.test(value)) throw Error("Invalid ID")
  return encodeURIComponent(value)
}
function path(c: RdpControl) { return root + "/sessions/" + id(c.sid) }
function headers(c: RdpControl) { return { ...noStore, "X-RDP-Control": c.controlToken } }
function transfers(c: RdpControl) { return path(c) + "/transfers" }

export async function streamUrl() {
  const info = await getApiInfo()
  return rdpStreamUrl(info.ws_url, isWeb ? location.origin : undefined)
}

export const rdp = {
  capabilities: () => request<RdpCapabilities>(root + "/capabilities", { headers: noStore }),
  create: (json: { hostId: number; width: number; height: number; password?: string; audioVolume?: number; frameMode?: "auto" | "30" | "60"; expectedHost?: { addr: string; port: string; username: string; domain: string }; sharing: Sharing }) =>
    request<RdpControl & { ticket: string }>(root + "/sessions", { method: "POST", json, headers: noStore }),
  ticket: (c: RdpControl, viewId: string, generation = 1, purpose: "resume" | "handover" = "resume") =>
    request<{ ticket: string; generation?: number; expiresIn?: number }>(path(c) + "/tickets", {
      method: "POST", json: { purpose, viewId, generation }, headers: headers(c),
    }),
  close: (c: RdpControl) => request<{ closed: boolean }>(path(c), { method: "DELETE", headers: headers(c) }),
  share: (c: RdpControl, json: Sharing) =>
    request<Sharing & { reason?: string; requiresReconnect: boolean; disconnected: boolean }>(path(c) + "/sharing", {
      method: "PUT", json, headers: headers(c),
    }),
  files: (c: RdpControl) => request<ExchangeFile[]>(path(c) + "/files", { headers: headers(c) }),
  tasks: (c: RdpControl) => request<Transfer[]>(transfers(c), { headers: headers(c) }),
  start: (c: RdpControl, json: { direction: "upload"; name: string; size: number; relativePath: string }
    | { direction: "download"; fileId: string; confirmSnapshot?: true }) =>
    request<Transfer>(transfers(c), { method: "POST", headers: headers(c), json,
      ...(json.direction === "download" && json.confirmSnapshot ? { timeout: 120000 } : {}),
    }),
  cancel: (c: RdpControl, task: string) =>
    request<Transfer>(transfers(c) + "/" + id(task), { method: "DELETE", headers: headers(c) }),
  upload: (c: RdpControl, task: string, body: File, signal: AbortSignal, progress: (bytes: number) => void) =>
    request<Transfer>(transfers(c) + "/" + id(task) + "/content", {
      method: "PUT", headers: { ...headers(c), "Content-Type": "application/octet-stream" },
      body, signal, timeout: 0, onUploadProgress: e => progress(e.loaded),
    }),
  download: (c: RdpControl, task: string, signal: AbortSignal, progress: (bytes: number) => void) =>
    requestRaw<Blob>(transfers(c) + "/" + id(task) + "/content", {
      headers: headers(c), signal, responseType: "blob", timeout: 0, onDownloadProgress: e => progress(e.loaded),
    }),
}
