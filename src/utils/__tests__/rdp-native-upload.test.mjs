import { test } from "node:test"
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { chooseNativeUpload } from "../rdpNativeUpload.ts"
import { defaults } from "../rdpFiles.ts"

const owner = { sid: "session", controlToken: "token" }
const selectionId = "a".repeat(32), sourceId = "b".repeat(32)
const item = { sourceId, name: "文.txt", relativePath: "目录/文.txt", size: 3 }
const task = { sid: owner.sid, transferId: "t", direction: "upload", stage: "upload", status: "queued", bytesDone: 0, bytesTotal: 3 }
const placed = { ...task, stage: "placed", status: "completed", bytesDone: 3, placedPath: "目录/new-文.txt" }

function fixture() {
  const calls = []
  const handlers = {
    rdp_upload_choose: () => ({ selectionId, names: ["目录"] }),
    rdp_upload_collect: () => ({ selectionId, items: [item] }),
    rdp_upload_send: () => placed,
    rdp_upload_release: () => true,
  }
  const bridge = {
    Channel: class {},
    async invoke(command, args) {
      calls.push([command,args])
      return handlers[command](args)
    },
  }
  const choose = (choice = {kind:"folder"}, current = () => true) =>
    chooseNativeUpload(owner, choice, defaults, current, bridge)
  const collect = async () => (await choose()).collect(owner, defaults)
  const controller = new AbortController()
  return { calls, handlers, choose, collect, controller, signal:controller.signal }
}

test("only drop forwards unmodified OS paths, tickets stay inside local commands", async () => {
  const f = fixture(), paths = ["C:/private/目录"]
  const choice = await f.choose({kind:"drop", paths})
  assert.deepEqual(choice.names, ["目录"])
  assert.deepEqual(f.calls, [["rdp_upload_choose",{...owner,kind:"drop",paths}]])
  const [file] = await choice.collect(owner, defaults)
  assert.deepEqual(f.calls[1], ["rdp_upload_collect",{...owner,selectionId}])
  await assert.rejects(choice.collect(owner,defaults), /blocked/)
  assert.doesNotMatch(JSON.stringify(file), /private|sourceId|selectionId/)
  assert.deepEqual(await file.send(owner,task,f.signal,()=>{}),placed)
  const [command,{onProgress,...args}] = f.calls[2]
  assert.equal(command,"rdp_upload_send")
  assert.equal(typeof onProgress.onmessage,"function")
  assert.deepEqual(args,{...owner,selectionId,sourceId,transferId:"t"})
  await assert.rejects(file.send(owner,task,f.signal,()=>{}),/check/)
  await Promise.all([choice.release(), file.release()])
  assert.deepEqual(f.calls[3],["rdp_upload_release",{sid:owner.sid,selectionId}])
  await assert.rejects(file.send(owner,{...task,transferId:"other"},f.signal,()=>{}),/blocked/)
  assert.equal(f.calls.length,4)
})

test("picker arguments, display names, cancellation and drop mismatch fail closed", async () => {
  for (const kind of ["files","folder"]) {
    const f = fixture()
    await assert.rejects(f.choose({kind,paths:["/private"]}),/unsafePath/)
    assert.equal(f.calls.length,0)
    f.handlers.rdp_upload_choose = () => null
    assert.equal(await f.choose({kind}),null)
    assert.deepEqual(f.calls,[["rdp_upload_choose",{...owner,kind}]])
  }
  for (const change of [{selectionId:"A".repeat(32)}, {selectionId:"short"}, {path:"/private"},
    ...[[],[""],["a","b"],["/private"],[".."],["a.lnk"],["\udfff"],["CON"],[1]].map(names=>({names}))]) {
    const f = fixture()
    f.handlers.rdp_upload_choose = () => ({selectionId,names:["目录"],...change})
    await assert.rejects(f.choose(),/unsafePath/)
    if (!change.selectionId) assert.equal(f.calls.at(-1)[0],"rdp_upload_release")
  }
  const f = fixture()
  await assert.rejects(f.choose({kind:"drop",paths:["/different"]}),/unsafePath/)
  f.handlers.rdp_upload_choose = () => Promise.reject("RDP_UPLOAD_UNSAFE")
  await assert.rejects(f.choose({kind:"drop",paths:["/目录"]}),/usePicker/)
  f.handlers.rdp_upload_choose = () => Promise.reject("Command rdp_upload_choose not found /private")
  await assert.rejects(f.choose(),{message:"uploadUnavailable"})
})

test("manifest binds exact roots, unique source ids, safe relative paths and integer byte counts",async()=>{
  for (const change of [{selectionId:sourceId},{path:"/private"},{items:[]},{items:[item,item]},
    ...[{sourceId:selectionId},{sourceId:1},{sourceId:"A".repeat(32)},{file:{}},{path:"/private"},
      {relativePath:"文.txt"},{relativePath:"other/文.txt"},{relativePath:"目录/../文.txt"},
      {relativePath:"目录\\文.txt"},{name:"other"},{size:-1},{size:3.1},{size:"3"},
      {size:defaults.fileBytes+1}].map(delta=>({items:[{...item,...delta}]}))]) {
    const f=fixture()
    f.handlers.rdp_upload_collect=()=>({selectionId,items:[item],...change})
    await assert.rejects(f.collect(),/unsafePath|quota|useFolder/)
    assert.equal(f.calls.length,2)
  }
  const f=fixture()
  f.handlers.rdp_upload_collect=()=>({selectionId,items:[{...item,size:0}]})
  const [file]=await f.collect()
  f.handlers.rdp_upload_send=()=>({...placed,bytesDone:0,bytesTotal:0})
  assert.equal((await file.send(owner,{...task,bytesTotal:0},f.signal,()=>{})).bytesDone,0)
})

test("only matching grants and fresh queued tasks may send, progress is bounded and closes with the receipt", async()=>{
  const f=fixture(), [file]=await f.collect(), events=[]
  await assert.rejects(file.send({...owner},task,f.signal,()=>{}),/blocked/)
  for(const delta of [{sid:"foreign"},{transferId:"../x"},{direction:"download"},{status:"running"},
    {stage:"placed"},{bytesTotal:4},{bytesDone:1},{errorCode:"x"},{placedPath:"x"}])
    await assert.rejects(file.send(owner,{...task,...delta},f.signal,()=>{}),/check/)
  assert.equal(f.calls.length,2)
  let report
  f.handlers.rdp_upload_send=({onProgress})=>{
    report=onProgress.onmessage
    report({bytesDone:1,path:"/private"})
    for(const bytesDone of [-1,0,2,1,2,"3",2.5,4,NaN]) report({bytesDone})
    return placed
  }
  await file.send(owner,task,f.signal,n=>events.push(n))
  report({bytesDone:3})
  assert.deepEqual(events,[0,2])
})

test("full progress cannot replace a receipt or complete a canceled invocation",async()=>{
  for(const delta of [{transferId:"foreign"},{sid:"foreign"},{direction:"download"},{bytesTotal:2},
    {bytesDone:2},{status:"running"},{stage:"upload"},{placedPath:undefined},{placedPath:"/private"},{errorCode:"x"}]){
    const f=fixture(), [file]=await f.collect()
    f.handlers.rdp_upload_send=({onProgress})=>{onProgress.onmessage({bytesDone:3});return {...placed,...delta}}
    await assert.rejects(file.send(owner,task,f.signal,()=>{}),/check/)
  }
  const f=fixture(), [file]=await f.collect(), pending=Promise.withResolvers(), events=[]
  f.handlers.rdp_upload_send=()=>pending.promise
  const sending=file.send(owner,task,f.signal,n=>events.push(n))
  f.controller.abort()
  await assert.rejects(sending,/check/)
  f.calls.at(-1)[1].onProgress.onmessage({bytesDone:3})
  pending.resolve(placed)
  assert.deepEqual(events,[])
})

test("RDP desktop upload has no path-based HTTP, JavaScript file read or generic picker fallback",()=>{
  for(const path of ["../rdpDesktopFiles.ts","../rdpNativeUpload.ts","../rdpFiles.ts","../../components/RdpFiles.vue"]){
    const code=readFileSync(new URL(path,import.meta.url),"utf8")
    assert.doesNotMatch(code,/listLocalFs|requestRaw|read_stream|\/api\/local|new (Blob|File)\(|pickTransferFilePaths|pickTransferDir/)
  }
})
