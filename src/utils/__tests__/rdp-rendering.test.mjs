import assert from "node:assert/strict"
import { test } from "node:test"
import { fits, nativeRect, NativeSurface, validPresentation } from "../rdpNative.ts"
import { bounded, gpuRenderer, webPaths } from "../rdpWeb.ts"
import { frameBudget } from "../rdpFrame.ts"

const binding = { sid: "s", controlToken: "test", viewId: "v" }
const rect = { x: 10, y: 20, width: 800, height: 600 }
const tile = { x: 10, y: 20, width: 1, height: 1, codec: 0, bytes: Uint8Array.of(1,2,3,255) }
const frame = { epoch: 1, seq: 2, full: false, parts: [tile, { ...tile, x: 11 }] }

test("tile processing yields to pending work only after exhausting its time slice",async()=>{
  let now=0
  const checkpoint=frameBudget(()=>now)
  assert.equal(checkpoint(),undefined)
  now=3
  assert.equal(checkpoint(),undefined)
  now=4
  const pending=checkpoint()
  assert.ok(pending instanceof Promise)
  now=20
  await pending
  assert.equal(checkpoint(),undefined)
})

test("native geometry rejects clipping, hidden and non-finite rectangles", () => {
  assert.ok(fits(rect, rect))
  for (const change of [{ x: 9.9 }, { width: 0 }, { height: 601 }, { y: NaN }])
    assert.equal(fits({ ...rect, ...change }, rect), false)
})

test("only the current visible floating tool can reserve a CSS rectangle at fractional DPI",t=>{
  const bounds=({x,y,width,height})=>({x,y,width,height,left:x,top:y,right:x+width,bottom:y+height})
  const workspace={getBoundingClientRect:()=>bounds({x:0,y:0,width:900,height:650})}
  const viewport={getBoundingClientRect:()=>bounds(rect),closest:()=>workspace}
  const picture={getBoundingClientRect:()=>bounds(rect),contains:node=>node===picture}
  const hole={x:590.25,y:4,width:290.5,height:630}
  const panel={parentElement:workspace,isConnected:true,matches:s=>s==="aside[data-rdp-tools]",
    getClientRects:()=>[bounds(hole)],getBoundingClientRect:()=>bounds(hole),contains:node=>node===panel}
  const overlays=[panel]
  const document={querySelectorAll:()=>overlays,elementFromPoint:x=>x>=hole.x?panel:picture}
  Object.assign(globalThis,{document,innerWidth:900,innerHeight:650,getComputedStyle:()=>({visibility:"visible"})})
  t.after(()=>{for(const k of ["document","innerWidth","innerHeight","getComputedStyle"])delete globalThis[k]})
  assert.equal(nativeRect(picture,viewport),null)
  assert.deepEqual(nativeRect(picture,viewport,panel),{...rect,overlayRect:hole})
  overlays.push({contains:()=>false,getBoundingClientRect:()=>bounds({x:100,y:80,width:20,height:20})})
  assert.equal(nativeRect(picture,viewport,panel),null)
  overlays.pop()
  panel.parentElement={}
  assert.equal(nativeRect(picture,viewport,panel),null)
  panel.parentElement=workspace
  hole.width=Infinity
  assert.equal(nativeRect(picture,viewport,panel),null)
})

test("overlay layout is deduplicated, clears by omission and fails back on rejection",async()=>{
  const calls=[], changes=[]
  let accept=true
  const surface=new NativeSurface({
    layout:async layout=>{calls.push(layout);return accept},
    detach:async()=>{calls.push("detach");return true},
  },mode=>changes.push(mode))
  const overlayRect={x:610,y:20,width:200,height:600}
  const place=hole=>surface.place(binding,hole?{...rect,overlayRect:hole}:rect,1.25)
  await place()
  await place(overlayRect)
  await place({...overlayRect})
  await place({...overlayRect,x:609})
  await place()
  assert.deepEqual(changes,["switch","native"])
  assert.deepEqual(calls.map(c=>c.overlayRect?.x),[undefined,610,609,undefined])
  assert.equal("overlayRect" in calls.at(-1),false)
  accept=false
  await place(overlayRect)
  assert.equal(surface.active,false)
  assert.equal(calls.at(-1),"detach")
  assert.equal(changes.at(-1),"failed")
})

test("a docked sidebar at fractional DPI leaves the entire split picture hittable", t=>{
  const box={x:262.4,y:94.4,left:262.4,top:94.4,width:524.8,height:656,right:787.2,bottom:750.4}
  const viewport={getBoundingClientRect:()=>box,clientWidth:525,offsetWidth:525,clientHeight:656,offsetHeight:656}
  const picture={getBoundingClientRect:()=>box,contains:item=>item===picture}
  let edge=box.left
  const drawer={contains:()=>false,getBoundingClientRect:()=>({left:0,right:edge,width:edge,top:0,bottom:784,height:784})}
  const document={querySelectorAll:()=>[drawer],elementFromPoint:(x)=>x<edge?drawer:picture}
  Object.assign(globalThis,{document,innerWidth:1328,innerHeight:784,getComputedStyle:()=>({visibility:"visible"})})
  t.after(()=>{for(const k of ["document","innerWidth","innerHeight","getComputedStyle"])delete globalThis[k]})
  assert.ok(nativeRect(picture,viewport))
  edge+=2
  assert.equal(nativeRect(picture,viewport),null)
  edge=0
  assert.ok(nativeRect(picture,viewport))
})

test("split at 125% DPI tolerates edge rounding but rejects a layout unit of clipping", () => {
  const clip = { x: 395.6, y: 82.35, width: 464.4, height: 456.725 }
  const picture = { x: 395.612518310546875, y: 93.025, width: 464.38751220703125, height: 435.3625 }
  assert.ok(picture.x + picture.width > clip.x + clip.width)
  assert.ok(fits(picture, clip))
  assert.ok(fits({...clip,x:clip.x-0.00001,y:clip.y-0.000001},clip))
  assert.equal(fits({...clip,x:clip.x-1/64},clip),false)
  assert.equal(fits({ ...picture, width: picture.width + 1 / 64 }, clip), false)
})

test("native fit keeps fractional CSS edges but rejects clipping and scrollbars", t => {
  const clip = { x: 0, y: 87.75, width: 1040, height: 652.25 }
  const viewport = { getBoundingClientRect: () => clip, clientWidth: 1040, offsetWidth: 1040,
    clientHeight: 652, offsetHeight: 652 }
  const box = { ...clip }
  const picture = {
    getBoundingClientRect: () => ({ ...box, left: box.x, top: box.y,
      right: box.x + box.width, bottom: box.y + box.height }),
    contains: hit => hit === picture,
  }
  const document = {
    querySelectorAll: () => [],
    elementFromPoint: (x, y) => Math.round(x) < 1040 && Math.round(y) < 740 ? picture : null,
  }
  Object.assign(globalThis, { innerWidth: 1040, innerHeight: 740, document })
  t.after(() => {
    delete globalThis.innerWidth
    delete globalThis.innerHeight
    delete globalThis.document
  })
  assert.deepEqual(nativeRect(picture, viewport), clip)
  box.width += 0.125
  assert.equal(nativeRect(picture, viewport), undefined)
  const hit = document.elementFromPoint
  document.elementFromPoint = () => ({})
  assert.equal(nativeRect(picture, viewport), null)
  document.elementFromPoint = hit
  assert.equal(nativeRect(picture, viewport), undefined)
  box.width = clip.width
  viewport.clientHeight -= 16
  assert.equal(nativeRect(picture, viewport), undefined)
  viewport.clientHeight = viewport.offsetHeight
  viewport.clientWidth -= 16
  assert.equal(nativeRect(picture, viewport), undefined)
  viewport.clientWidth = viewport.offsetWidth
  document.elementFromPoint = (x, y) => x === 1039 && y === 739 ? null : picture
  assert.equal(nativeRect(picture, viewport), null)
})

test("fullscreen exit and confirmation overlays leave geometry unchanged and fall back only on overlap",t=>{
  const box={...rect,left:10,top:20,right:810,bottom:620}
  const picture={getBoundingClientRect:()=>box,contains:node=>node===picture}
  const viewport={getBoundingClientRect:()=>box}
  const overlays=[]
  const document={fullscreenElement:{contains:()=>true},elementFromPoint:()=>picture,
    querySelectorAll:selector=>{assert.match(selector,/\[data-rdp-tools\]/);return overlays}}
  Object.assign(globalThis,{document,innerWidth:820,innerHeight:640,getComputedStyle:()=>({visibility:"visible"})})
  t.after(()=>{for(const key of ["document","innerWidth","innerHeight","getComputedStyle"])delete globalThis[key]})
  const before=nativeRect(picture,viewport)
  assert.deepEqual(before,rect)
  const exit={left:387,right:433,width:46,top:0,bottom:18,height:18}
  overlays.push({contains:()=>false,getBoundingClientRect:()=>exit})
  assert.deepEqual(nativeRect(picture,viewport),before)
  exit.height=exit.bottom=35
  assert.equal(nativeRect(picture,viewport),null)
  Object.assign(exit,{left:14,right:380,width:366,top:580,bottom:616,height:36})
  assert.equal(nativeRect(picture,viewport),null)
  overlays.pop()
  assert.deepEqual(nativeRect(picture,viewport),before)
})

test("only latest native revision wins and DPI does not scale CSS coordinates twice", async () => {
  const layouts = [], modes = []
  const surface = new NativeSurface({
    async layout(value) { layouts.push(value); return true },
    async detach() { return true },
  }, mode => modes.push(mode))
  void surface.place(binding, { ...rect, width: 300 }, 1)
  await surface.place(binding, rect, 2)
  await surface.place(binding, rect, 2)
  assert.deepEqual(layouts, [{ ...binding, ...rect, visible: true, revision: 2 }])
  await surface.place(binding, rect, 1.25)
  assert.equal(layouts.at(-1).revision, 3)
  assert.deepEqual(modes, ["switch", "native"])
  assert.equal(surface.active, true)
  await surface.detach()
  assert.equal(surface.reserved, false)
})

test("closing while native layout is pending fences its success and waits for detach", async () => {
  const entered = Promise.withResolvers()
  const finish = Promise.withResolvers()
  const modes = []
  const surface = new NativeSurface({
    async layout() { entered.resolve(); return finish.promise },
    async detach(value) { assert.deepEqual(value, binding); modes.push("detached"); return true },
  }, mode => modes.push(mode))
  void surface.place(binding, rect, 1)
  await entered.promise
  const stop = surface.detach()
  assert.equal(surface.active, false)
  assert.equal(surface.reserved, true)
  finish.resolve(true)
  await stop
  assert.deepEqual(modes, ["switch", "switch", "detached", "web"])
  assert.equal(surface.reserved, false)
})

test("unsupported native backend returns to web after detaching", async () => {
  const events = []
  const surface = new NativeSurface({
    async layout() { return false },
    async detach() { events.push("detach"); return true },
  }, mode => events.push(mode))
  await surface.place(binding, rect, 1)
  assert.deepEqual(events.slice(-2), ["detach", "failed"])
  assert.equal(surface.reserved, false)
  assert.deepEqual(webPaths, ["WebGPU", "WebGL2", "Canvas 2D"])
})

test("GPU bridge uploads all slices before one present and retains the borrow until completion", async () => {
  const calls = []
  const finish = Promise.withResolvers()
  const renderer = gpuRenderer("WebGPU", {
    upload(...args) { calls.push(args) },
    present() { calls.push("present"); return finish.promise },
    lost() { return false },
    free() { calls.push("free") },
  }, () => assert.fail())
  const submitting = renderer.render(frame, () => true)
  renderer.dispose()
  assert.deepEqual(calls, [[10,20,1,1,tile.bytes], [11,20,1,1,tile.bytes], "present"])
  finish.resolve()
  await submitting
  renderer.dispose()
  assert.equal(calls.length, 4)
  assert.equal(calls[3], "free")
})

test("stale frames and interrupted uploads cannot present, lost devices reject", async () => {
  let failed = false, presentations = 0
  const renderer = gpuRenderer("WebGL2", {
    upload() { if (failed) throw Error("upload") },
    async present() { presentations++ },
    lost() { return true },
    free() {},
  }, () => {})
  try {
    await renderer.render(frame, () => false)
    failed = true
    await assert.rejects(renderer.render(frame, () => true), /upload/)
    assert.equal(presentations, 0)
    failed = false
    await assert.rejects(renderer.render(frame, () => true), /lost/)
  } finally { renderer.dispose() }
})

test("late adapter creation is disposed after timeout", async () => {
  const pending = Promise.withResolvers()
  const released = []
  await assert.rejects(bounded(pending.promise, 1, value => released.push(value)), /timeout/)
  pending.resolve("late")
  await pending.promise
  assert.deepEqual(released, ["late"])
})

test("failed detach never announces canvas ownership", async () => {
  for (const detach of [async () => false, async () => { throw Error("ipc") }]) {
    const modes = []
    const surface = new NativeSurface({ async layout() { return true }, detach }, mode => modes.push(mode))
    await surface.place(binding, rect, 1)
    await surface.detach()
    assert.equal(modes.at(-1), "unsafe")
    assert.equal(modes.includes("web"), false)
  }
})

test("native recovery waits for a new epoch with a complete frame", () => {
  const prior = { epoch: 5, seq: 10, synced: false }
  const fresh = { epoch: 6, seq: 11, full: true, backend: "DX12" }
  for (const change of [{ epoch: 5 }, { seq: 10 }, { epoch: 4 }, { full: false }, { epoch: Infinity }])
    assert.equal(validPresentation({ ...fresh, ...change }, prior), false)
  assert.equal(validPresentation(fresh, prior), true)
  assert.equal(validPresentation({ ...fresh, full: false, seq: 12 }, { ...fresh, synced: true }), true)
})

test("only authority retirement fences a late detach failure, a queued layout cannot hide it",async()=>{
  for(const retired of [true,false]){
    const pending=Promise.withResolvers(),started=Promise.withResolvers()
    const modes=[],layouts=[]
    const surface=new NativeSurface({
      async layout(value){layouts.push(value.controlToken);return true},
      detach(){started.resolve();return pending.promise},
    },mode=>modes.push(mode))
    await surface.place(binding,rect,1)
    void surface.detach()
    await started.promise
    if(retired){
      surface.retire()
      assert.equal(surface.reserved,false)
    }
    const next=surface.place(retired?{...binding,controlToken:"rotated"}:binding,rect,2)
    pending.resolve(false)
    await next
    assert.deepEqual(layouts,retired?["test","rotated"]:["test"])
    assert.equal(modes.at(-1),retired?"native":"unsafe")
    assert.equal(surface.active,retired)
    assert.equal(surface.reserved,true)
    assert.equal(modes.includes("web"),false)
  }
})

test("device loss interrupts a pending present and never notifies a retired surface", async () => {
  for (const retired of [true, false]) {
    const device = Promise.withResolvers()
    const finish = Promise.withResolvers()
    let losses = 0, frees = 0
    const renderer = gpuRenderer("WebGPU", {
      upload() {},
      present() { return finish.promise },
      lost() { return false },
      free() { frees++ },
    }, () => { losses++ }, device.promise)
    try {
      const pending = renderer.render(frame, () => true)
      if (retired) renderer.dispose()
      device.resolve()
      await device.promise
      assert.equal(losses, retired ? 0 : 1)
      assert.equal(frees, 0)
      finish.resolve()
      if (retired) await pending
      else {
        await assert.rejects(pending, /lost/)
        await assert.rejects(renderer.render(frame, () => true), /lost/)
      }
    } finally { renderer.dispose() }
    assert.equal(frees, 1)
  }
})
