import { test } from "node:test"
import assert from "node:assert/strict"
import { chooseNativeSave } from "../rdpNativeSave.ts"
import zh from "../../locales/zh-CN/rdp.ts"
import en from "../../locales/en-US/rdp.ts"

const control = { sid: "session", controlToken: "synthetic" }
const saveId = "0123456789abcdef".repeat(2)
const task = { sid: control.sid, transferId: "download-1", direction: "download",
  stage: "download", status: "queued", bytesTotal: 7, bytesDone: 0, errorCode: null }
const saved = { status: "saved", transferId: task.transferId, bytesDone: task.bytesTotal }
const noop = () => {}
const tick = () => new Promise(resolve => setImmediate(resolve))
const rejected = (operation, message) => assert.rejects(operation, error =>
  error instanceof Error && error.message === message && error.cause === undefined)

function fixture() {
  const calls = []
  const controller = new AbortController()
  class Channel { onmessage = noop }
  const handlers = {
    rdp_save_choose: () => ({ saveId }),
    rdp_save_download: () => saved,
    rdp_save_cancel: () => true,
  }
  const bridge = {
    Channel,
    async invoke(command, args) {
      calls.push({ command, args })
      return handlers[command](args)
    },
  }
  return {
    calls, handlers, bridge, controller,
    commands: () => calls.map(c => c.command),
    choose: (name = "文档.txt", title = zh.saveAs) =>
      chooseNativeSave(control, name, title, controller.signal, bridge),
  }
}

test("Node without a desktop bridge cannot invoke a picker", async () => {
  await rejected(chooseNativeSave(control, "file", en.saveAs, new AbortController().signal), "blocked")
})

test("choose precedes POST, and the native side alone receives the download task for files, ZIP and zero bytes", async () => {
  for (const [name, title, size] of [["文档.txt", zh.saveAs, 7], ["资料📁.zip", en.saveAs, 57], ["empty", en.saveAs, 0]]) {
    const f = fixture()
    const picked = await f.choose(name, title)
    assert.deepEqual(f.calls, [{ command: "rdp_save_choose", args: { ...control, name, title } }])
    assert.deepEqual(Object.keys(picked).sort(), ["release", "save"])
    const post = { ...task, bytesTotal: size, ignored: "not forwarded" }
    const progress = []
    f.handlers.rdp_save_download = ({ onProgress }) => {
      onProgress.onmessage({ stage: "saving", bytesDone: size })
      onProgress.onmessage({ stage: "committing", bytesDone: size })
      return { ...saved, bytesDone: size }
    }
    const result = await picked.save({ ...control, extra: true }, post, size, p => progress.push(p))
    assert.deepEqual(result, { ...saved, bytesDone: size })
    assert.deepEqual(progress, [{ stage: "saving", bytesDone: size }, { stage: "committing", bytesDone: size }])
    assert.deepEqual(f.commands(), ["rdp_save_choose", "rdp_save_download"])
    const { onProgress, ...args } = f.calls[1].args
    assert.ok(onProgress instanceof f.bridge.Channel)
    assert.deepEqual(args, { ...control, saveId, transferId: task.transferId, bytesTotal: size })
    assert.equal(await picked.release(), false)
    f.controller.abort()
    await rejected(picked.save(control, post, size, noop), "check")
    assert.equal(f.calls.length, 2)
  }
})

test("unsafe names, dialog titles and credentials never reach the bridge", async () => {
  const f = fixture()
  for (const name of [null, 3, {}, "", ".", "..", "aux.txt", "a.", "a ", "CONOUT$", "x\u202e.exe",
    "../file", "dir/file", "C:\\file", "\\\\host\\x", "dir\\file", "a:b", "a\0b", "\ud800", "文".repeat(67),
    "file.LNK", "run.Url", "link.webloc", "zip/dir.zip"]) await rejected(f.choose(name), "unsafePath")
  for (const title of [null, 2, "", " ", "Save as...", "另存为", "line\nbreak", "D:\\file", "/private/file", "t".repeat(129)])
    await rejected(f.choose("file", title), "check")
  for (const bad of [null, {}, { sid: "s" }, { ...control, sid: "" }, { ...control, sid: "../s" },
    { ...control, controlToken: " " }, { ...control, controlToken: "t".repeat(129) }])
    await rejected(chooseNativeSave(bad, "file", zh.saveAs, f.controller.signal, f.bridge), "blocked")
  await rejected(chooseNativeSave(control, "file", zh.saveAs, null, f.bridge), "check")
  f.controller.abort("sensitive reason")
  await rejected(f.choose(), "canceled")
  assert.deepEqual(f.calls, [])
})

test("the Rust titles are exact and only the ZIP suffix may exceed the component byte limit", async () => {
  assert.deepEqual([zh.saveAs, en.saveAs], ["另存为…", "Save as…"])
  const base = "文".repeat(66) + "ab"
  for (const name of [base, base + ".zip"]) {
    const f = fixture()
    await (await f.choose(name)).release()
    assert.equal(f.calls[0].args.name, name)
  }
  const f = fixture()
  for (const name of [base + "a", base + "a.zip", base + ".ZIP", base + ".zip.zip", base.slice(1) + " .zip"])
    await rejected(f.choose(name), "unsafePath")
  assert.deepEqual(f.calls, [])
})

test("only null or an exact lowercase 128-bit ticket is accepted from choose", async () => {
  const f = fixture()
  f.handlers.rdp_save_choose = () => null
  assert.equal(await f.choose(), null)
  for (const value of [false, undefined, saveId, [], {}, { saveId: null }, { saveId: [saveId] },
    { saveId: saveId.toUpperCase() }, { saveId: saveId.slice(1) }, { saveId: saveId + "0" },
    { saveId: "g".repeat(32) }, { saveId, path: "/private/file" }]) {
    f.handlers.rdp_save_choose = () => value
    await rejected(f.choose(), "check")
  }
  assert.ok(f.commands().every(cmd => cmd === "rdp_save_choose"))
})

test("abort while choosing drains immediately and releases a late ticket with no control token", async () => {
  const f = fixture(), dialog = Promise.withResolvers()
  f.handlers.rdp_save_choose = () => dialog.promise
  const choice = f.choose()
  assert.deepEqual(f.commands(), ["rdp_save_choose"])
  f.controller.abort()
  await rejected(choice, "canceled")
  dialog.resolve({ saveId })
  await tick()
  assert.deepEqual(f.commands(), ["rdp_save_choose", "rdp_save_cancel"])
  assert.deepEqual(f.calls[1].args, { sid: control.sid, saveId })
})

test("release during POST and explicit relinquishment consume an unused ticket exactly once", async () => {
  for (const abort of [true, false]) {
    const f = fixture(), picked = await f.choose()
    if (abort) f.controller.abort()
    assert.deepEqual(await Promise.all([picked.release(), picked.release()]), [true, true])
    await rejected(picked.save(control, task, 7, noop), abort ? "canceled" : "check")
    assert.deepEqual(f.commands(), ["rdp_save_choose", "rdp_save_cancel"])
    assert.deepEqual(f.calls[1].args, { sid: control.sid, saveId })
  }
  for (const value of [false, "true", 1, null, undefined, { ok: true }]) {
    const f = fixture(), picked = await f.choose()
    f.handlers.rdp_save_cancel = () => value
    if (value === false) assert.equal(await picked.release(), false)
    else await rejected(picked.release(), "check")
    await rejected(picked.save(control, task, 7, noop), "check")
    assert.equal(f.calls.length, 2)
  }
})

test("foreign, already consumed or malformed POST results cannot start a native stream", async () => {
  for (const change of [{ sid: "other" }, { direction: "upload" }, { stage: "snapshot" }, { status: "running" },
    { status: "completed", stage: "sentToBrowser", bytesDone: 7 }, { status: "failed" }, { status: "canceled" },
    { status: "saved" }, { transferId: "" }, { transferId: "../other" }, { transferId: 7 }, { bytesDone: 1 },
    { bytesDone: null }, { bytesTotal: 8 }, { errorCode: "RDP_FILE_IO" }, { placedPath: "file" }]) {
    const f = fixture(), picked = await f.choose()
    await rejected(picked.save(control, { ...task, ...change }, 7, noop), "check")
    await rejected(picked.save(control, task, 7, noop), "check")
    assert.deepEqual(f.commands(), ["rdp_save_choose", "rdp_save_cancel"])
  }
  for (const size of [undefined, null, -1, 0.1, "7", Infinity, NaN, Number.MAX_SAFE_INTEGER + 1]) {
    const f = fixture(), picked = await f.choose()
    await rejected(picked.save(control, { ...task, bytesTotal: size }, size, noop), "check")
    assert.deepEqual(f.commands(), ["rdp_save_choose", "rdp_save_cancel"])
  }
  const f = fixture(), picked = await f.choose()
  await rejected(picked.save({ ...control, sid: "other" }, task, 7, noop), "blocked")
  assert.deepEqual(f.calls[1], { command: "rdp_save_cancel", args: { sid: control.sid, saveId } })
})

test("progress is bounded, monotonic and terminally fenced, with no success inferred from bytes or commit", async () => {
  const f = fixture(), picked = await f.choose(), pending = Promise.withResolvers()
  f.handlers.rdp_save_download = () => pending.promise
  const events = []
  let finished = false
  const result = picked.save(control, task, 7, event => {
    events.push(event)
    if (event.bytesDone === 2) throw Error("observer")
  }).finally(() => { finished = true })
  const { onProgress } = f.calls[1].args
  const emit = onProgress.onmessage
  for (const bytesDone of [0, 0, 2, 1, NaN, Infinity, 4.5, -1, "5", 8])
    emit({ stage: "saving", bytesDone })
  for (const value of [undefined, null, [], {}, { stage: "saved", bytesDone: 7 },
    { stage: "saving", bytesDone: 4, path: "/private" }, { stage: "committing", bytesDone: 6 }]) emit(value)
  emit({ stage: "saving", bytesDone: 7 })
  emit({ stage: "committing", bytesDone: 7 })
  emit({ stage: "saving", bytesDone: 7 })
  emit({ stage: "committing", bytesDone: 7 })
  await tick()
  assert.equal(finished, false)
  assert.deepEqual(events.map(p => [p.stage, p.bytesDone]), [
    ["saving", 0], ["saving", 2], ["saving", 7], ["committing", 7],
  ])
  f.controller.abort()
  assert.equal(await picked.release(), false)
  pending.resolve(saved)
  assert.deepEqual(await result, saved)
  emit({ stage: "saving", bytesDone: 7 })
  onProgress.onmessage({ stage: "committing", bytesDone: 7 })
  assert.equal(events.length, 4)
  assert.deepEqual(f.commands(), ["rdp_save_choose", "rdp_save_download"])
})

test("concurrent saves cannot reuse a ticket, and a successful commit wins even over acknowledged cancellation", async () => {
  for (const cancelResult of [true, false, undefined]) {
    const f = fixture(), picked = await f.choose(), pending = Promise.withResolvers()
    f.handlers.rdp_save_download = () => pending.promise
    f.handlers.rdp_save_cancel = () => cancelResult
    const result = picked.save(control, task, 7, noop)
    await rejected(picked.save(control, task, 7, noop), "check")
    f.controller.abort()
    assert.deepEqual(f.calls[2], { command: "rdp_save_cancel", args: { sid: control.sid, saveId } })
    pending.resolve(saved)
    assert.deepEqual(await result, saved)
    assert.equal(await picked.release(), false)
    assert.equal(f.calls.length, 3)
  }
})

test("channel setup failure releases the unused ticket without invoking download", async () => {
  const f = fixture(), picked = await f.choose()
  f.bridge.Channel = class { constructor() { throw Error("internal detail") } }
  await rejected(picked.save(control, task, 7, noop), "check")
  await rejected(picked.save(control, task, 7, noop), "check")
  assert.deepEqual(f.commands(), ["rdp_save_choose", "rdp_save_cancel"])
})

test("only the exact native receipt proves a save, including after cancellation or commit", async () => {
  for (const response of [null, undefined, true, "saved", [], {}, { ...saved, status: "completed" },
    { ...saved, status: "canceled" }, { ...saved, transferId: "other" }, { ...saved, bytesDone: 6 },
    { ...saved, bytesDone: 8 }, { ...saved, bytesDone: "7" }, { ...saved, path: "/private" }]) {
    const f = fixture(), picked = await f.choose()
    f.handlers.rdp_save_download = () => response
    await rejected(picked.save(control, task, 7, noop), "check")
    assert.deepEqual(f.commands(), ["rdp_save_choose", "rdp_save_download"])
  }
  for (const committing of [false, true]) {
    const f = fixture(), picked = await f.choose(), pending = Promise.withResolvers()
    f.handlers.rdp_save_download = () => pending.promise
    const result = picked.save(control, task, 7, noop)
    if (committing) f.calls[1].args.onProgress.onmessage({ stage: "committing", bytesDone: 7 })
    f.controller.abort()
    pending.reject("RDP_SAVE_CANCELED")
    await rejected(result, committing ? "check" : "canceled")
    assert.equal(f.calls.length, committing ? 2 : 3)
  }
})

test("only exact native rejection strings survive as safe UI keys, with no fallback or automatic retry", async () => {
  for (const [reason, key] of [
    ["RDP_SAVE_CANCELED", "canceled"], ["RDP_SAVE_CHANGED", "changedFile"], ["RDP_SAVE_UNSAFE", "unsafePath"],
    ["RDP_SAVE_IO", "saveIO"], ["RDP_SAVE_CLEANUP", "cleanupFailed"], ["RDP_ACCESS_DENIED", "blocked"],
    ["RDP_SAVE_CHANGED: /private", "check"], [Error("RDP_SAVE_IO"), "check"], ["RDP_SAVE_UNKNOWN", "check"],
    [{ message: "RDP_SAVE_IO" }, "check"], [undefined, "check"],
  ]) {
    for (const command of ["rdp_save_choose", "rdp_save_download", "rdp_save_cancel"]) {
      const f = fixture()
      f.handlers[command] = () => { throw reason }
      if (command === "rdp_save_choose") await rejected(f.choose(), key === "check" ? "saveUnavailable" : key)
      else {
        const picked = await f.choose()
        await rejected(command === "rdp_save_cancel" ? picked.release() : picked.save(control, task, 7, noop), key)
        await rejected(picked.save(control, task, 7, noop), "check")
      }
      assert.deepEqual(f.commands(), command === "rdp_save_choose" ? [command] : ["rdp_save_choose", command])
    }
  }
})

test("uncertain publication survives missed progress and cancellation, old IO depends on commit", async () => {
  for (const committing of [false, true]) for (const reason of ["RDP_SAVE_UNCONFIRMED", "RDP_SAVE_IO"]) {
    const f = fixture(), picked = await f.choose(), pending = Promise.withResolvers()
    f.handlers.rdp_save_download = () => pending.promise
    const result = picked.save(control, task, 7, noop)
    if (committing) f.calls[1].args.onProgress.onmessage({ stage: "committing", bytesDone: 7 })
    if (reason === "RDP_SAVE_UNCONFIRMED") f.controller.abort()
    pending.reject(reason)
    await rejected(result, committing || reason === "RDP_SAVE_UNCONFIRMED" ? "check" : "saveIO")
    assert.equal(await picked.release(), false)
  }
})

test("slow streams keep their deadline beyond 100 advances, never on duplicate or invalid samples", async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] })
  for (const stall of [false, true]) {
    const f = fixture(), picked = await f.choose(), pending = Promise.withResolvers(), events = []
    f.handlers.rdp_save_download = () => pending.promise
    const result = picked.save(control, { ...task, bytesTotal: 130 }, 130, p => events.push(p.bytesDone))
    const emit = f.calls[1].args.onProgress.onmessage
    for (let bytesDone = 1; bytesDone <= 130; bytesDone++) {
      t.mock.timers.tick(10_000)
      emit({ stage: "saving", bytesDone })
    }
    assert.deepEqual(events, Array.from({ length: 130 }, (_, i) => i + 1))
    t.mock.timers.tick(110_000)
    for (const bytesDone of [130, 129, 131, 129.5]) emit({ stage: "saving", bytesDone })
    if (stall) {
      t.mock.timers.tick(10_001)
      await rejected(result, "check")
    } else {
      pending.resolve({ ...saved, bytesDone: 130 })
      assert.equal((await result).bytesDone, 130)
    }
    assert.equal(events.length, 130)
  }
})

test("a late initial zero sample does not defer the inactivity timeout", async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] })
  const f = fixture(), picked = await f.choose()
  f.handlers.rdp_save_download = () => new Promise(noop)
  const result = picked.save(control, task, 7, noop)
  t.mock.timers.tick(100_000)
  f.calls[1].args.onProgress.onmessage({ stage: "saving", bytesDone: 0 })
  t.mock.timers.tick(20_001)
  await rejected(result, "check")
})

test("lost native receipt stays unconfirmed, fences late progress and permits only a new choice on retry", async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] })
  const f = fixture(), picked = await f.choose(), pending = Promise.withResolvers(), events = []
  f.handlers.rdp_save_download = () => pending.promise
  const result = picked.save(control, task, 7, p => events.push(p))
  const emit = f.calls[1].args.onProgress.onmessage
  t.mock.timers.tick(100_000)
  emit({ stage: "saving", bytesDone: 3 })
  t.mock.timers.tick(100_000)
  emit({ stage: "saving", bytesDone: 3 })
  t.mock.timers.tick(20_001)
  await rejected(result, "check")
  emit({ stage: "committing", bytesDone: 7 })
  pending.resolve(saved)
  await tick()
  assert.deepEqual(events, [{ stage: "saving", bytesDone: 3 }])
  await rejected(picked.save(control, task, 7, noop), "check")
  assert.deepEqual(f.commands(), ["rdp_save_choose", "rdp_save_download"])
  const nextId = "a".repeat(32)
  f.handlers.rdp_save_choose = () => ({ saveId: nextId })
  f.handlers.rdp_save_download = () => ({ ...saved, transferId: "download-2" })
  const next = await f.choose()
  const nextTask = { ...task, transferId: "download-2" }
  assert.equal((await next.save(control, nextTask, 7, noop)).status, "saved")
  assert.equal(f.calls[3].args.saveId, nextId)
})
