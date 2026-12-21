import { component, localPath, relative, checkSize, type Limits } from "./rdpFiles.ts"

export type UploadChoice = { kind: "files" | "folder" } | { kind: "drop"; paths: readonly string[] }

export function exact(value: unknown, keys: string[]): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value) &&
    Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key))
}

export function ticketId(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{32}$/.test(value)
}

function safeName(name: unknown): name is string {
  return typeof name === "string" && component(name) && !/[\ud800-\udfff]|\.(lnk|url|webloc)$/iu.test(name)
}

// Compare basenames for display consistency only. Rust must match all original
// paths against the window's one-shot OS event before granting any access.
export function dropNames(choice: UploadChoice, limits: Limits) {
  if (choice.kind !== "drop") {
    if ("paths" in choice || !["folder", "files"].includes(choice.kind)) throw Error("unsafePath")
    return
  }
  if (!Array.isArray(choice.paths) || !choice.paths.length) throw Error("usePicker")
  if (choice.paths.length > limits.fileCount) throw Error("quota")
  return Array.from(choice.paths, path => {
    if (typeof path !== "string") throw Error("usePicker")
    return localPath(path).name
  })
}

export function selectionNames(value: unknown, kind: UploadChoice["kind"], expected: string[] | undefined, limits: Limits) {
  if (!exact(value, ["selectionId", "names"]) || !ticketId(value.selectionId) ||
      !Array.isArray(value.names) || !value.names.length || (kind === "folder" && value.names.length !== 1) ||
      (expected && expected.length !== value.names.length)) throw Error("unsafePath")
  if (value.names.length > limits.fileCount) throw Error("quota")
  return Array.from(value.names, (name, index) => {
    if (!safeName(name) || (expected && expected[index] !== name)) throw Error("unsafePath")
    return name
  })
}

export function manifest(value: unknown, selectionId: string, names: readonly string[], kind: UploadChoice["kind"], limits: Limits) {
  if (!exact(value, ["selectionId", "items"]) || value.selectionId !== selectionId ||
      !Array.isArray(value.items)) throw Error("unsafePath")
  if (!value.items.length) throw Error("useFolder")
  if (value.items.length > limits.fileCount) throw Error("quota")
  const ids = new Set([selectionId])
  const roots = new Map<string, number>()
  for (const name of names) roots.set(name, (roots.get(name) ?? 0) + 1)
  let bytes = 0
  const items = Array.from(value.items, row => {
    if (!exact(row, ["sourceId", "name", "size", "relativePath"])) throw Error("unsafePath")
    const { sourceId, name, size, relativePath } = row
    if (!ticketId(sourceId) || ids.has(sourceId) || !safeName(name) ||
        typeof relativePath !== "string" || typeof size !== "number") throw Error("unsafePath")
    ids.add(sourceId)
    checkSize(size, limits)
    bytes += size
    if (!Number.isSafeInteger(bytes) || bytes > limits.sessionBytes) throw Error("quota")
    const parts = relative(relativePath, name).split("/")
    const root = parts[0]!
    if (!parts.every(safeName) || !roots.has(root) || (kind === "folder" && parts.length === 1) ||
        (kind === "files" && parts.length !== 1)) throw Error("unsafePath")
    roots.set(root, roots.get(root)! - 1)
    return { sourceId, name, size, relativePath }
  })
  if ([...roots.values()].some(count => count > 0) || (kind === "files" && names.length !== items.length))
    throw Error("useFolder")
  return items
}
