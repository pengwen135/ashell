import * as helpers from "../rdpFiles.ts"
import { test } from "node:test"
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { stripTypeScriptTypes } from "node:module"
import { compile } from "vue"
import zh from "../../locales/zh-CN/rdp.ts"
import en from "../../locales/en-US/rdp.ts"
import { defaults, localPath, placed, relative, validateBatch } from "../rdpFiles.ts"
import { chooseNativeSave } from "../rdpNativeSave.ts"
import { chooseNativeUpload, queuedUpload } from "../rdpNativeUpload.ts"

const selectionId="a".repeat(32)
const sourceId="b".repeat(32)
function uploadHost(overrides={}) {
  return nativeHost({
    rdp_upload_choose:()=>({selectionId,names:["x"]}),
    rdp_upload_collect:()=>({selectionId,items:[{name:"x",relativePath:"x",size:3,sourceId}]}),
    rdp_upload_send:({transferId})=>({...completed,transferId,placedPath:"x"}),
    rdp_upload_release:()=>true,
    ...overrides,
  })
}
function desktopApi() {
  const backend=api(),start=backend.start
  backend.start=async(...args)=>({...await start(...args),stage:"upload",status:"queued",bytesDone:0})
  backend.upload=()=>assert.fail("desktop must never PUT a file")
  return backend
}

test("only the native webview callback grants a single-use drop, independent of event detail", () => {
  const script = readFileSync(new URL("../../composables/useFileDropBridge.ts", import.meta.url), "utf8")
    .replace(/^import .*$/gm, "").replace(/^export /gm, "")
  let native
  const received = []
  const el = { dispatchEvent(e) {
    e.detail.paths[0] = "/mutated"
    received.push(bridge.takeOsDrop(e))
    assert.equal(bridge.takeOsDrop(e), undefined)
  } }
  const win = {}
  const bridge = new Function("window","document","isTauri","getCurrentWebview",
    stripTypeScriptTypes(script) + ";return {installFileDropBridge,dispatchPathDrop,takeOsDrop}")(
    win, { elementFromPoint: () => el }, true, () => ({ async onDragDropEvent(cb) { native = cb } }))
  bridge.installFileDropBridge()
  bridge.dispatchPathDrop(el, ["/sftp"])
  win.__ashellFileDrop({ x:1, y:1, paths:["/fake"] })
  native({ payload:{ type:"drop", position:{x:1,y:1}, paths:["/real"] } })
  assert.deepEqual(received, [undefined, undefined, ["/real"]])
})

test("absolute paths, names and depth reject traversal, device paths and spoofed extensions", () => {
  assert.equal(localPath("C:/Users/me/file").dir, "C:\\Users\\me")
  assert.equal(localPath("/file").dir, "/")
  for (const bad of ["/", "C:\\", "not/absolute", "C:file", "//host/share", "\\\\?\\C:\\path", "/a/../b",
    "/a/./b", "/a//b", "/a\\b", "/a:b", "/con.txt", "/lpt2", "/a. ", "/a\u202eb", "/a\0b"])
    assert.throws(() => localPath(bad), /unsafePath/)
  for (const bad of ["../f", "/f", "a\\f", "b", "x/".repeat(16)+"f", "中".repeat(67)+"/f"])
    assert.throws(() => relative(bad, "f"), /unsafePath/)
})

test("collect nested and empty files without flattening and reject oversized batches", async () => {
  const host=uploadHost({
    rdp_upload_choose:()=>({selectionId,names:["docs"]}),
    rdp_upload_collect:()=>({selectionId,items:[
      {sourceId,name:"空.txt",size:0,relativePath:"docs/目录/空.txt"},
      {sourceId:"c".repeat(32),name:"file",size:3,relativePath:"docs/目录/file"},
    ]}),
  })
  const owner={sid:"s",controlToken:"t"}
  const collect=async limits=>(await chooseNativeUpload(owner,{kind:"folder"},limits,()=>true,host.bridge)).collect(owner,limits)
  const items = await collect(defaults)
  assert.deepEqual(items.map(i => [i.relativePath, i.size]), [["docs/目录/空.txt",0],["docs/目录/file",3]])
  validateBatch(items, defaults)
  for (const reduction of [{fileBytes:2}, {fileCount:1}, {sessionBytes:2}]) {
    const limits = { ...defaults, ...reduction }
    await assert.rejects(collect(limits), /quota/)
    assert.throws(() => validateBatch(items, limits), /quota/)
  }
  assert.throws(() => validateBatch(items, defaults, 0, defaults.sessionBytes - 1), /quota/)
  assert.throws(() => validateBatch([{fileId:"id",name:"file",size:0,ready:false}],defaults), /notReady/)
})

test("unsafe links and out-of-scope children rejected by Rust never reach POST", async () => {
  for(const reason of ["RDP_UPLOAD_UNSAFE","RDP_UPLOAD_USE_FOLDER","RDP_FILE_CHANGED"]){
    const host=uploadHost({rdp_upload_collect:()=>Promise.reject(reason)})
    const ui=panel(false,desktopApi(),host)
    await ui.pickNative(false)
    await ui.confirmLocal(ui.pending.value)()
    assert.equal(ui.error.value,"rdp."+helpers.transferMessage(reason,true))
    assert.deepEqual(host.commands(),["rdp_upload_choose","rdp_upload_collect","rdp_upload_release"])
    assert.equal(ui.jobs.value.length,0)
  }
})

test("only matching completed uploads with the exact length count as placed", () => {
  const record = { sid:"s", transferId:"t", bytesTotal:0, bytesDone:0, stage:"placed", status:"completed", direction:"upload" }
  assert.ok(placed(record,"t","s",0))
  for (const change of [{sid:"x"},{transferId:"x"},{stage:"download"},{status:"canceled"},{bytesTotal:3},{bytesDone:3}])
    assert.equal(placed({...record,...change},"t","s",0),false)
})

const template = readFileSync(new URL("../../components/RdpFiles.vue", import.meta.url), "utf8")
const render = compile(template.slice(template.indexOf("<template>")+10, template.lastIndexOf("</template>")))
function panel(isWeb, rdp, desktop, directoryDownload, locale = zh, controlToken = "test") {
  const script = readFileSync(new URL("../../components/RdpFiles.vue", import.meta.url), "utf8")
    .split("</script>")[0].split('<script setup lang="ts">')[1]
    .replace(/^import [^;]*? from "[^"]+"$/gm, "")
  const downloads = [], copied = []
  const control={sid:"s",controlToken}
  const allowed=owner=>owner===control
  const props = { directoryDownload, mappingSupported:false, active:true, open:true, blocked:false, control, pathAccess:allowed }
  let write=()=>{}
  const watchers=[]
  let unmount
  const bindings = {
    ...helpers, isWeb, rdp, defineProps:()=>props, useI18n:()=>({t:k=>k==="rdp.saveAs"?locale.saveAs:k}),
    chooseNativeSave(...args){
      assert.equal(isWeb,false)
      assert.ok(desktop?.bridge)
      return chooseNativeSave(...args,desktop.bridge)
    },
    ref:value=>({value}), computed:f=>({ get value(){return f()} }),
    queuedUpload,
    chooseNativeUpload(...args){
      assert.equal(isWeb,false)
      return chooseNativeUpload(...args,desktop.bridge)
    },
    nextTick:async()=>{result.remount?.()},
    downloads, copied, copyText:value=>{copied.push(value);return write()}, window:{setTimeout:fn=>fn(),confirm:()=>desktop.confirm()},
    document:{ body:{appendChild(){}}, createElement:()=>({click(){downloads.push(this.download)},remove(){}}) },
    watch(get,run){if(typeof get==="function")watchers.push({get,run})}, onMounted(){}, onBeforeUnmount(fn){unmount=fn}, defineExpose(){},
  }
  const result=new Function(...Object.keys(bindings),stripTypeScriptTypes(script) +
    ";return { pickNative,choosing,scanning,stopScan,dropEntries,reserveDrop,invalidateSelection,pickWeb,pickFiles,pickFolder,pick,cancelPick,inputKey,requestDownload,confirmSnapshot,snapshot,downloads,files,refresh,error,offerLocal,confirmLocal,pending,addFiles,jobs,settled:()=>queue,retry,cancel,clear,sources,relinquish,revoke,cancelAll,unmatched,stopUnmatched,copy,copied,paths,canCopy }")(...Object.values(bindings))
  result.write=fn=>{write=fn}
  result.allowed=allowed
  result.rendered=(locale=zh)=>{
    const tree=render({...props,...result,isWeb,limits:defaults,readableBytes:helpers.readableBytes,
      t:key=>locale[key.slice(4)],files:[],pending:result.pending.value,snapshot:null,error:"",
      scanning:result.scanning.value,choosing:result.choosing.value,inputKey:result.inputKey.value,canFolder:false,loading:false,listError:"",outstanding:false,cancelAll:result.cancelAll,
      jobs:result.jobs.value,unmatched:result.unmatched.value,busy:[]},[])
    function nodes(node) {
      return [node,...(Array.isArray(node.children)?node.children.flatMap(nodes):[])]
    }
    const elements=nodes(tree)
    const roots=elements.filter(n=>n.type==="code").map(n=>n.children)
    const buttons=elements.filter(n=>n.type==="button" && n.children===locale.copy).map(n=>n.props.onClick)
    const rows=elements.filter(n=>n.type==="section").map(section=>{
      const all=nodes(section)
      return {
        names:all.filter(n=>n.type==="bdi").map(n=>n.children),
        text:all.map(n=>typeof n.children==="string"?n.children:"").join(""),
        copy:all.find(n=>n.type==="button" && n.children===locale.copyRemotePath)?.props.onClick,
      }
    })
    return {roots,buttons,rows,cancelScan:elements.find(n=>n.type==="button" && n.children===locale.cancel)?.props.onClick,noMapping:elements.some(n=>n.children===locale.noMapping)}
  }
  result.rows=locale=>result.rendered(locale).rows
  result.unmount=unmount
  result.update=changes=>{
    const before=watchers.map(w=>w.get())
    Object.assign(props,changes)
    watchers.forEach((w,i)=>{if(w.get()!==before[i])w.run(w.get())})
  }
  result.block=value=>result.update({blocked:value})
  return result
}

function api() {
  let seq = 0
  return {
    async files(){ return [] }, async tasks(){ return [] },
    async start(_,body){ return { transferId:String(++seq),direction:"upload",sid:"s",bytesTotal:body.size } },
    async cancel(){ return {status:"canceled"} },
    async upload(_,id,file,signal,progress){
      signal.throwIfAborted()
      progress(file.size)
      return { transferId:id,sid:"s",direction:"upload",stage:"placed",status:"completed",bytesTotal:file.size,bytesDone:file.size }
    },
  }
}

const original = "项目/中文二级/同名.bin"
const renamed = "项目/中文二级/725ee857-同名.bin"
const remote = "\\\\tsclient\\AShell\\上传\\项目\\中文二级\\725ee857-同名.bin"
const completed = { sid:"s",transferId:"1",direction:"upload",stage:"placed",status:"completed",
  bytesDone:3,bytesTotal:3,placedPath:renamed }
function nested() {
  return Object.assign(new File(["abc"],"同名.bin"),{webkitRelativePath:original})
}

test("PUT keeps original name and status, shows only changed paths and copies both exact UNC names",async()=>{
  const backend=api()
  backend.upload=async(_,id)=>({...completed,transferId:id,placedPath:id==="1"?original:renamed})
  const ui=panel(true,backend)
  ui.addFiles([nested(),nested()])
  await ui.settled()
  for(const locale of [zh,en]){
    const rows=ui.rows(locale)
    assert.deepEqual(rows.map(r=>r.names),[[original],[original,renamed]])
    for(const row of rows){
      assert.ok(row.text.includes(locale.placed))
      await row.copy()
    }
    assert.deepEqual(ui.copied.splice(0),["\\\\tsclient\\AShell\\上传\\项目\\中文二级\\同名.bin",remote])
  }
})

test("only an active granted panel exposes both roots and the confirmed UNC, independent of upload admission",async()=>{
  for(const history of [false,true]){
    const backend=api(),ui=panel(true,backend)
    let puts=0
    backend.upload=async()=>{puts++;return completed}
    backend.tasks=async()=>[completed]
    ui.update({pathAccess:undefined})
    if(history) await ui.refresh()
    else {ui.addFiles([nested()]);await ui.settled();await turn()}
    function restricted(){
      for(const locale of [zh,en]){
        const {roots,buttons,rows}=ui.rendered(locale)
        assert.deepEqual(roots,[])
        assert.deepEqual(buttons,[])
        assert.equal(rows[0].copy,undefined)
        assert.ok(rows[0].text.includes(locale.placed))
        assert.ok(!rows[0].text.includes(locale.placedUnknown))
        assert.deepEqual(rows[0].names,history?[renamed]:[original,renamed])
      }
    }
    restricted()
    ui.update({pathAccess:ui.allowed})
    const granted=ui.rendered()
    assert.deepEqual(granted.roots,[helpers.uploadRoot,"\\\\tsclient\\AShell\\下载"])
    for(const click of granted.buttons) await click()
    await granted.rows[0].copy()
    assert.deepEqual(ui.copied.splice(0),[...granted.roots,remote])
    for(const [key,value,restore] of [["blocked",true,false],["active",false,true],["open",false,true],
      ["pathAccess",()=>false,ui.allowed],["pathAccess",undefined,ui.allowed]]){
      const {buttons,rows}=ui.rendered()
      ui.update({[key]:value})
      await turn()
      await ui.refresh()
      restricted()
      for(const click of [...buttons,rows[0].copy]) await click()
      ui.update({[key]:restore})
      await turn()
      for(const click of [...buttons,rows[0].copy]) await click()
      assert.deepEqual(ui.copied,[])
      await ui.rows()[0].copy()
      assert.deepEqual(ui.copied.splice(0),[remote])
    }
    const {buttons,rows}=ui.rendered()
    await ui.relinquish()
    for(const click of [...buttons,rows[0].copy]) await click()
    assert.deepEqual(ui.copied,[])
    assert.equal(puts,history?0:1)
  }
})

test("retired owners, removed tasks and stale clipboard failures cannot affect the new panel state",async()=>{
  for(const action of ["retire","rotate","clear","remove","revoke","newer","error","unmount"]){
    const backend=api(),ui=panel(true,backend),pending=Promise.withResolvers()
    backend.upload=async()=>completed
    if(action==="remove"){
      backend.tasks=async()=>[completed]
      await ui.refresh()
    }else{
      ui.addFiles([nested()])
      await ui.settled()
      await turn()
    }
    const {rows,buttons}=ui.rendered()
    ui.write(()=>pending.promise)
    const copying=rows[0].copy()
    ui.write(()=>{})
    if(action==="retire") await ui.relinquish()
    if(action==="rotate") ui.update({control:{sid:"s",controlToken:"rotated"}})
    if(action==="clear") ui.clear()
    if(action==="remove"){backend.tasks=async()=>[];await ui.refresh()}
    if(action==="revoke"){ui.block(true);ui.block(false)}
    if(action==="newer") await buttons[0]()
    if(action==="error") ui.error.value="new state"
    if(action==="unmount") ui.unmount()
    pending.reject(Error("private detail"))
    await copying
    assert.equal(ui.error.value,action==="error"?"new state":"")
    if(!["newer","error"].includes(action)) await rows[0].copy()
    assert.deepEqual(ui.copied,action==="newer"?[remote,helpers.uploadRoot]:[remote])
  }
})

test("only a capable desktop replaces the old mapping limitation in the exchange panel",()=>{
  for(const locale of [zh,en]) for(const web of [true,false]){
    const ui=panel(web,api())
    assert.equal(ui.rendered(locale).noMapping,!web)
    ui.update({mappingSupported:true})
    assert.equal(ui.rendered(locale).noMapping,false)
  }
})

test("confirmed file revocation aborts the PUT, retires queued work and invalidates rendered path buttons",async()=>{
  const backend=api(),ui=panel(true,backend),pending=Promise.withResolvers(),calls=[]
  const start=backend.start
  backend.start=(...args)=>{calls.push("start");return start(...args)}
  backend.upload=async(_,id,file,signal)=>{calls.push(signal);return pending.promise}
  backend.cancel=async()=>calls.push("delete")
  const copy=ui.rendered().buttons[0]
  ui.addFiles([nested(),new File(["abc"],"second.bin")])
  await turn()
  assert.equal(calls[1].aborted,false)
  ui.revoke()
  assert.equal(calls[1].aborted,true)
  ui.cancelAll()
  ui.addFiles([nested()])
  pending.reject(Error("aborted"))
  await ui.settled()
  await copy()
  assert.deepEqual(ui.copied,[])
  assert.equal(ui.sources.size,0)
  assert.deepEqual(calls,["start",calls[1]])
})

test("drive denial during PUT hides paths without canceling or re-uploading",async()=>{
  const backend=api(),ui=panel(true,backend),pending=Promise.withResolvers()
  const calls=[]
  backend.upload=async(_,id,file,signal)=>{calls.push([id,signal]);return pending.promise}
  backend.cancel=async()=>calls.push("cancel")
  ui.addFiles([nested()])
  await turn()
  ui.block(true)
  ui.addFiles([nested()])
  pending.resolve(completed)
  await ui.settled()
  assert.equal(calls.length,1)
  assert.equal(calls[0][1].aborted,false)
  assert.equal(ui.jobs.value[0].state,"placed")
  assert.equal(ui.rows()[0].copy,undefined)
  ui.block(false)
  ui.update({pathAccess:undefined})
  assert.equal(ui.rows()[0].copy,undefined)
  ui.update({pathAccess:ui.allowed})
  await ui.rows()[0].copy()
  assert.deepEqual(ui.copied,[remote])
})

test("name conflict guides reselection on PUT, recovery and handover without replay",async()=>{
  const errorCode="RDP_FILE_NAME_CONFLICT"
  const failed={...completed,stage:"upload",status:"failed",placedPath:undefined,errorCode}
  assert.equal(helpers.fileMessage(Error("conflict: "+errorCode)),"fileNameConflict")
  assert.equal(helpers.fileMessage(Error(errorCode+"_OTHER")),"fileError")
  for(const mode of ["put","cancel","refresh","history"]){
    const backend=api()
    let puts=0
    backend.upload=async()=>{puts++;throw Error(mode==="put"?errorCode:"Network Error")}
    backend.cancel=async()=>mode==="refresh"?undefined:mode==="cancel"?failed:{status:"failed"}
    backend.tasks=async()=>[failed]
    const ui=panel(true,backend)
    if(mode!=="history"){
      ui.addFiles([nested()])
      await ui.settled()
      // enqueue schedules a separate history refresh after the upload queue.
      await new Promise(resolve=>setImmediate(resolve))
    }
    await ui.refresh()
    for(const locale of [zh,en]){
      const rows=ui.rows(locale)
      assert.equal(rows.length,1)
      assert.ok(rows[0].text.includes(locale.fileNameConflict))
      assert.ok(!rows[0].text.includes(locale.retryTransfer))
      assert.equal(rows[0].copy,undefined)
    }
    assert.equal(ui.sources.size,0)
    assert.equal(puts,mode==="history"?0:1)
  }
})

const uploadFailure=(errorCode,change={})=>({
  sid:"s",transferId:"1",direction:"upload",stage:"upload",status:"failed",
  bytesTotal:3,bytesDone:1,errorCode,...change,
})
const turn=()=>new Promise(resolve=>setImmediate(resolve))

test("upload HTTP hints distinguish exchange writes, stalls, interruption and quotas without exposing details",()=>{
  for(const [message,state] of [
    ["RDP_FILE_IO: check space, permissions and open files","uploadWriteFailed"],
    ["RDP_TRANSFER_TIMEOUT","uploadTimeout"],["RDP_TRANSFER_INTERRUPTED","interrupted"],
    ["RDP_UPLOAD_INTERRUPTED","interrupted"],["Network Error","interrupted"],
    ["HTTP 413","quota"],["RDP_FILE_QUOTA","quota"],["RDP_TRANSFER_LIMIT","busyFiles"],
    ["RDP_FILE_NOT_READY","notReady"],["RDP_ACCESS_DENIED","blocked"],["cleanupFailed","cleanupFailed"],
    ["RDP_FILE_IO_EXTRA","fileError"],["RDP_TRANSFER_TIMEOUT_EXTRA","fileError"],
    ["RDP_UPLOAD_INTERRUPTED_EXTRA","fileError"],["RDP_UNKNOWN","fileError"],
  ])assert.equal(helpers.fileMessage(Error(message)),state)
  assert.equal(helpers.fileMessage("RDP_FILE_IO"),"fileError")
  assert.equal(helpers.fileMessage(Error("RDP_FILE_IO"),false),"fileError")
  assert.equal(helpers.fileMessage(Error("RDP_TRANSFER_TIMEOUT"),false),"interrupted")
  assert.match(zh.uploadWriteFailed,/交换区.*可用空间.*权限.*占用/)
  assert.match(en.uploadWriteFailed,/exchange.*free space.*permissions.*in use/i)
  assert.match(zh.uploadTimeout,/超时.*连接.*从头/)
  assert.match(en.uploadTimeout,/timed out.*connection.*beginning/i)
  for(const locale of [zh,en])assert.notEqual(locale.uploadTimeout,locale.interrupted)
})

test("matched failures override misleading HTTP hints and retry only by starting a new upload",async()=>{
  for(const [code,done,state,http] of [
    ["RDP_FILE_IO",0,"uploadWriteFailed","RDP_TRANSFER_TIMEOUT"],
    ["RDP_FILE_IO",3,"uploadWriteFailed","RDP_FILE_NAME_CONFLICT"],
    ["RDP_TRANSFER_TIMEOUT",1,"uploadTimeout","RDP_UPLOAD_INTERRUPTED"],
    ["RDP_TRANSFER_INTERRUPTED",2,"interrupted","RDP_FILE_IO"],
    ["RDP_UPLOAD_INTERRUPTED",0,"interrupted","RDP_FILE_QUOTA"],
    ["RDP_FILE_QUOTA",1,"quota","RDP_FILE_IO"],
  ]){
    const backend=api(),calls=[],send=backend.upload
    backend.upload=async(c,id,file,signal,progress)=>{
      calls.push([id,await file.text()])
      if(id==="1"){progress(3);throw Error(http+": /private/raw")}
      return send(c,id,file,signal,progress)
    }
    backend.cancel=async()=>uploadFailure(code,{bytesDone:done})
    const ui=panel(true,backend)
    ui.addFiles([nested()])
    await ui.settled()
    const [job]=ui.jobs.value
    assert.deepEqual([job.state,job.done,job.retry],[state,done,true])
    for(const locale of [zh,en]){
      const [row]=ui.rows(locale)
      assert.ok(row.text.includes(locale[state]) && row.text.includes(locale.retryTransfer))
      assert.doesNotMatch(row.text,/private|RDP_/)
      assert.equal(row.copy,undefined)
    }
    assert.deepEqual(calls,[["1","abc"]])
    ui.retry(job)
    ui.retry(job)
    await ui.settled()
    assert.deepEqual(calls,[["1","abc"],["2","abc"]])
    assert.deepEqual(ui.jobs.value.map(j=>[j.task,j.state]),[["2","placed"]])
  }
})

test("foreign, provisional or inconsistent snapshots leave a lost PUT unconfirmed until a matching GET",async()=>{
  for(const change of [
    {sid:"x"},{transferId:"other"},{direction:"download"},{stage:"placed"},{stage:"snapshot"},
    {status:"running"},{status:"queued"},{status:"completed"},{status:"unknown"},
    {bytesTotal:4},{bytesTotal:null},{bytesDone:-1},{bytesDone:4},{bytesDone:0.5},{bytesDone:NaN},
    {bytesDone:"1"},{placedPath:"/private/raw"},
  ]){
    const backend=api(),ui=panel(true,backend)
    let puts=0
    backend.upload=async()=>{puts++;throw Error("Network Error")}
    const wrong=uploadFailure("RDP_FILE_IO",change)
    backend.cancel=async()=>wrong
    backend.tasks=async()=>[wrong]
    ui.addFiles([nested()])
    await ui.settled()
    await turn()
    const [job]=ui.jobs.value
    assert.deepEqual([job.state,job.retry,job.location],["check",false,undefined])
    ui.retry(job)
    backend.tasks=async()=>[uploadFailure("RDP_FILE_IO"),uploadFailure("RDP_TRANSFER_TIMEOUT")]
    await ui.refresh()
    assert.equal(job.state,"check")
    backend.tasks=async()=>[uploadFailure("RDP_TRANSFER_TIMEOUT")]
    await ui.refresh()
    assert.deepEqual([job.state,job.retry,puts],["uploadTimeout",true,1])
  }
})

test("untrusted task codes cannot become UI keys, raw paths or fabricated causes after handover",async()=>{
  for(const code of [undefined,null,12,{},["RDP_FILE_IO"],"cleanupFailed","placed","__proto__",
    "RDP_UNKNOWN","RDP_TRANSFER_TIMEOUT_EXTRA","RDP_FILE_IO: /private/raw","/private/raw"]){
    const backend=api(),ui=panel(true,backend)
    backend.tasks=async()=>[uploadFailure(code)]
    await ui.refresh()
    const [task]=ui.unmatched.value
    assert.equal(task.state,"fileError")
    assert.equal(task.errorCode,undefined)
    for(const locale of [zh,en]){
      const [row]=ui.rows(locale)
      assert.ok(row.text.includes(locale.fileError))
      assert.doesNotMatch(row.text,/private|RDP_|__proto__/)
      assert.equal(row.copy,undefined)
    }
  }
})

test("start, PUT, history and cancellation after handover agree on upload failures without replay",async()=>{
  for(const mode of ["start","put","history","stop"]){
    const backend=api(),ui=panel(true,backend)
    const failed=uploadFailure("RDP_FILE_IO",{bytesDone:3})
    const running=uploadFailure(null,{status:"running"})
    let puts=0
    backend.upload=async()=>{puts++;return failed}
    if(mode==="start")backend.start=async()=>failed
    if(mode==="history" || mode==="stop"){
      backend.tasks=async()=>[mode==="stop"?running:failed]
      await ui.refresh()
      if(mode==="stop"){
        backend.cancel=async()=>failed
        await ui.stopUnmatched("1")
      }
    }else{
      ui.addFiles([nested()])
      await ui.settled()
    }
    for(const locale of [zh,en]){
      const [row]=ui.rows(locale)
      assert.ok(row.text.includes(locale.uploadWriteFailed))
      assert.equal(row.copy,undefined)
      assert.equal(row.text.includes(locale.retryTransfer),mode==="start" || mode==="put")
    }
    assert.equal(puts,Number(mode==="put"))
  }
})

test("late DELETE cannot replace a GET-confirmed placement or cancellation in either window",async()=>{
  for(const moved of [false,true])for(const terminal of [completed,uploadFailure(null,{status:"canceled"})]){
    const backend=api(),ui=panel(true,backend),pending=Promise.withResolvers()
    let puts=0
    backend.upload=async()=>{puts++;throw Error("Network Error")}
    backend.cancel=async()=>undefined
    if(moved){
      backend.tasks=async()=>[uploadFailure(null,{status:"running"})]
      await ui.refresh()
    }else{
      ui.addFiles([nested()])
      await ui.settled()
      await turn()
    }
    backend.cancel=()=>pending.promise
    const stopping=ui.stopUnmatched("1")
    backend.tasks=async()=>[terminal]
    await ui.refresh()
    pending.resolve(uploadFailure("RDP_FILE_IO"))
    await stopping
    backend.tasks=async()=>[uploadFailure("RDP_TRANSFER_TIMEOUT")]
    await ui.refresh()
    const [row]=ui.rows()
    if(terminal===completed){
      await row.copy()
      assert.deepEqual(ui.copied,[remote])
      assert.ok(!row.text.includes(zh.retryTransfer))
    }else assert.ok(row.text.includes(zh.canceled))
    assert.equal(puts,Number(!moved))
  }
})

test("a poll during PUT cleanup can confirm publication before a late failure arrives",async()=>{
  const backend=api(),ui=panel(true,backend)
  const entered=Promise.withResolvers(),pending=Promise.withResolvers()
  let puts=0
  backend.upload=async()=>{puts++;throw Error("RDP_TRANSFER_TIMEOUT")}
  backend.cancel=()=>{entered.resolve();return pending.promise}
  ui.addFiles([nested()])
  await entered.promise
  backend.tasks=async()=>[completed]
  await ui.refresh()
  pending.resolve(uploadFailure("RDP_FILE_IO"))
  await ui.settled()
  ui.retry(ui.jobs.value[0])
  await ui.settled()
  assert.equal(puts,1)
  await ui.rows()[0].copy()
  assert.deepEqual(ui.copied,[remote])
})

test("handover ignores contradictory upload metadata and a retired panel cannot use late DELETE results",async()=>{
  const backend=api(),ui=panel(true,backend)
  const running=uploadFailure(null,{status:"running"})
  backend.tasks=async()=>[running]
  await ui.refresh()
  for(const change of [{bytesTotal:4},{stage:"placed"},{placedPath:"/private/raw"},{bytesDone:"/private/raw"},
    {sid:"wrong"},{direction:"download"},{transferId:"../other"}]){
    backend.tasks=async()=>[uploadFailure("RDP_FILE_IO",change)]
    await ui.refresh()
    assert.ok(ui.rows().every(row=>!row.text.includes(zh.uploadWriteFailed) && !row.text.includes("private")))
  }
  backend.tasks=async()=>[running]
  await ui.refresh()
  const pending=Promise.withResolvers()
  backend.cancel=()=>pending.promise
  const stopping=ui.stopUnmatched("1")
  await ui.relinquish()
  backend.tasks=async()=>[uploadFailure("RDP_TRANSFER_INTERRUPTED")]
  pending.resolve(uploadFailure("RDP_FILE_IO"))
  await stopping
  assert.equal(ui.unmatched.value[0].state,"running")
  const next=panel(true,backend)
  await next.refresh()
  assert.equal(next.unmatched.value[0].state,"interrupted")
  assert.equal(next.sources.size,0)
})

test("a stale GET cannot reopen a settled DELETE or copy a guessed upload path",async()=>{
  for(const terminal of [completed,uploadFailure(null,{status:"canceled"}),uploadFailure("RDP_TRANSFER_TIMEOUT")]){
    const backend=api(),ui=panel(true,backend)
    const running=uploadFailure(null,{status:"running"})
    backend.tasks=async()=>[running]
    await ui.refresh()
    const pending=Promise.withResolvers()
    backend.tasks=()=>pending.promise
    const polling=ui.refresh()
    backend.cancel=async()=>terminal
    await ui.stopUnmatched("1")
    pending.resolve([running])
    await polling
    const [task]=ui.unmatched.value
    assert.equal(task.state,terminal===completed?"placed":terminal.status==="failed"?"uploadTimeout":"canceled")
    assert.equal(task.location?.unc,terminal===completed?remote:undefined)
  }
})

test("cancellation during PUT respects the server winner and does not infer a failure from the late HTTP response",async()=>{
  for(const [response,expected] of [
    [uploadFailure(null,{status:"canceled"}),"canceled"],
    [uploadFailure("RDP_TRANSFER_TIMEOUT"),"uploadTimeout"],
    [undefined,"check"],[uploadFailure("RDP_FILE_IO",{transferId:"other"}),"check"],
  ]){
    const backend=api(),entered=Promise.withResolvers(),pending=Promise.withResolvers()
    let puts=0
    backend.upload=()=>{puts++;entered.resolve();return pending.promise}
    backend.cancel=async()=>response
    const ui=panel(true,backend)
    ui.addFiles([nested()])
    await entered.promise
    const [job]=ui.jobs.value
    ui.cancel(job)
    pending.reject(Error("RDP_FILE_IO: /private/raw"))
    await ui.settled()
    assert.deepEqual([job.state,job.retry,puts],[expected,expected!=="check",1])
  }
})

test("unknown failure details use the HTTP hint only after failure is confirmed",async()=>{
  for(const [response,state] of [
    [uploadFailure("RDP_UNKNOWN"),"uploadTimeout"],
    [uploadFailure(["RDP_FILE_IO"]),"uploadTimeout"],
    [uploadFailure("RDP_FILE_IO: /private/raw"),"uploadTimeout"],
    [{status:"canceled"},"uploadTimeout"],
    [undefined,"check"],
  ]){
    const backend=api(),ui=panel(true,backend)
    backend.upload=async()=>{throw Error("RDP_TRANSFER_TIMEOUT")}
    backend.cancel=async()=>response
    ui.addFiles([nested()])
    await ui.settled()
    assert.equal(ui.jobs.value[0].state,state)
    assert.doesNotMatch(ui.rows()[0].text,/private|RDP_/)
  }
})

test("download snapshots and desktop cleanup do not acquire upload guidance",async()=>{
  const backend=exchange()
  backend.tasks=async()=>[{...zipTask,status:"failed",stage:"snapshot",bytesDone:0,bytesTotal:null,errorCode:"RDP_FILE_IO"}]
  const moved=panel(true,backend)
  await moved.refresh()
  assert.equal(moved.unmatched.value[0].state,"fileError")
  const ui=panel(false,backend,nativeHost({rdp_save_download:()=>Promise.reject("RDP_SAVE_CLEANUP")}),true)
  await ui.refresh()
  ui.requestDownload(folder)
  ui.confirmSnapshot()
  await ui.settled()
  assert.equal(ui.jobs.value[0].state,"cleanupFailed")
})

test("missing or unsafe names preserve success without retry or copying a guessed name",async()=>{
  const backend=api()
  const bad=[undefined,null,42,{},["a"],"", "/a","a/","../x","a/./x","a//x","a\\b","C:/local",
    "\\\\host\\share","aux.bin","COM¹","a. ","a:b","x\u202ey","x\0y","\ud800","中".repeat(67),
    "a/".repeat(16)+"x",("a".repeat(200)+"/").repeat(5)+"b".repeat(20)]
  backend.upload=async(_,id)=>({...completed,transferId:id,placedPath:bad[Number(id)-1]})
  const ui=panel(true,backend)
  ui.addFiles(bad.map(nested))
  await ui.settled()
  assert.equal(ui.jobs.value.length,bad.length)
  assert.ok(ui.jobs.value.every(j=>j.state==="placed" && !j.retry))
  for(const row of ui.rows()){
    assert.deepEqual(row.names,[original])
    assert.ok(row.text.includes(zh.placedUnknown))
    assert.equal(row.copy,undefined)
  }
  const exact=("a".repeat(200)+"/").repeat(5)+"中".repeat(5)+"😀"
  assert.equal(helpers.placement({...completed,placedPath:exact},"1","s",3).path,exact)
})

test("resubscription accepts only unique same-session completed uploads with checked counts",async()=>{
  const backend=api(), ui=panel(true,backend)
  for(const change of [{sid:"other"},{transferId:""},{direction:"download"},{stage:"upload"},
    {status:"running"},{status:"failed"},{bytesTotal:null},{bytesDone:2},{bytesDone:-1,bytesTotal:-1},
    {bytesTotal:0.5,bytesDone:0.5},{placedPath:"../file"},{placedPath:undefined}]){
    backend.tasks=async()=>[{...completed,...change}]
    await ui.refresh()
    assert.ok(ui.rows().every(r=>!r.copy && !r.text.includes(renamed)))
  }
  backend.tasks=async()=>[completed,{...completed,placedPath:"other"}]
  await ui.refresh()
  assert.deepEqual(ui.rows(),[])
  backend.tasks=async()=>[completed]
  await ui.refresh()
  const [row]=ui.rows()
  assert.deepEqual(row.names,[renamed])
  await row.copy()
  assert.deepEqual(ui.copied,[remote])
})

test("resubscribed uploads cannot change the original byte count on completion",async()=>{
  const backend=api(), ui=panel(true,backend)
  backend.tasks=async()=>[{...completed,status:"running",stage:"upload",bytesDone:1}]
  await ui.refresh()
  backend.tasks=async()=>[{...completed,bytesDone:4,bytesTotal:4}]
  await ui.refresh()
  assert.equal(ui.rows()[0].copy,undefined)
  assert.ok(ui.rows()[0].text.includes(zh.check))
  backend.tasks=async()=>[completed]
  await ui.refresh()
  await ui.rows()[0].copy()
  assert.deepEqual(ui.copied,[remote])
})

test("lost PUT response reconciles check only with matching GET identity and original length",async()=>{
  const backend=api(), ui=panel(true,backend)
  backend.upload=backend.cancel=async()=>{throw Error("Network Error")}
  ui.addFiles([nested()])
  await ui.settled()
  await new Promise(resolve=>setImmediate(resolve))
  const [job]=ui.jobs.value
  for(const change of [{sid:"other"},{transferId:"2"},{bytesDone:4,bytesTotal:4},{stage:"upload"}]){
    backend.tasks=async()=>[{...completed,...change}]
    await ui.refresh()
    assert.equal(job.state,"check")
    assert.equal(job.location,undefined)
  }
  backend.tasks=async()=>[completed]
  await ui.refresh()
  assert.equal(job.state,"placed")
  await ui.rows()[0].copy()
  assert.deepEqual(ui.copied,[remote])
})

test("DELETE racing publication confirms the actual path even after moving to another panel",async()=>{
  const backend=api(), entered=Promise.withResolvers()
  backend.upload=async(_,id,file,signal)=>{
    entered.resolve()
    await new Promise(resolve=>signal.addEventListener("abort",resolve,{once:true}))
    signal.throwIfAborted()
  }
  backend.cancel=async()=>completed
  const ui=panel(true,backend)
  ui.addFiles([nested()])
  await entered.promise
  ui.cancel(ui.jobs.value[0])
  await ui.settled()
  assert.equal(ui.jobs.value[0].state,"placed")
  await ui.rows()[0].copy()
  assert.deepEqual(ui.copied,[remote])
  await ui.relinquish()
  const moved=panel(true,backend)
  backend.tasks=async()=>[{...completed,status:"running",stage:"upload",bytesDone:1}]
  await moved.refresh()
  assert.equal(moved.rows()[0].copy,undefined)
  backend.tasks=async()=>{throw Error("Network Error")}
  await moved.stopUnmatched("1")
  await moved.rows()[0].copy()
  assert.deepEqual(moved.copied,[remote])
})

const retireSelection={
  reopen(ui){ui.update({open:false});ui.update({open:true})},
  inactive(ui){ui.update({active:false});ui.update({active:true})},
  denied(ui){ui.block(true);ui.block(false)},
  cancel(ui){ui.cancelAll()},
  rotate(ui){ui.update({control:{sid:"other",controlToken:"next"}})},
  handover(ui){void ui.relinquish()},
  revoke(ui){ui.revoke()},
  destroy(ui){ui.unmount()},
}

test("picker success and errors cannot outlive a panel or replace a newer desktop selection",async()=>{
  for(const retire of Object.values(retireSelection)) for(const failed of [true,false]){
    const first=Promise.withResolvers(),calls=[]
    const host=uploadHost({rdp_upload_choose({kind}){
      if(kind==="drop")return {selectionId,names:["new"]}
      calls.push(kind==="folder")
      return first.promise
    }})
    const ui=panel(false,desktopApi(),host)
    const pending=ui.pickNative(false)
    await ui.pickNative(true)
    assert.deepEqual(calls,[false])
    retire(ui)
    assert.equal(ui.choosing.value,false)
    await ui.offerLocal(["/new"])
    const expected=ui.pending.value
    ui.error.value="current"
    if(failed) first.reject(Error("private"))
    else first.resolve({selectionId:sourceId,names:["old"]})
    await pending
    if(!failed) assert.deepEqual(host.calls.at(-1).args,{sid:"s",selectionId:sourceId})
    assert.equal(ui.pending.value,expected)
    assert.equal(ui.error.value,"current")
    assert.equal(ui.jobs.value.length,0)
  }
})

test("cancel, picker errors and a replacement dialog retain only the latest request",async()=>{
  const old=Promise.withResolvers(),current=Promise.withResolvers()
  const ui=panel(false,api(),uploadHost({rdp_upload_choose:({kind})=>kind==="folder"?current.promise:old.promise}))
  const stale=ui.pickNative(false)
  ui.cancelAll()
  const live=ui.pickNative(true)
  old.reject(Error("private"))
  await stale
  assert.equal(ui.choosing.value,true)
  assert.equal(ui.error.value,"")
  current.resolve(null)
  await live
  assert.equal(ui.choosing.value,false)
  assert.deepEqual(ui.pending.value,[])
  await ui.pickNative(false)
  assert.equal(ui.error.value,"rdp.usePicker")
  assert.equal(ui.jobs.value.length,0)
})

test("desktop drop supersedes a dialog, stale confirmation cannot approve a new path or duplicate a scan",async()=>{
  const first=Promise.withResolvers(),calls=[]
  const ui=panel(false,desktopApi(),uploadHost({
    rdp_upload_choose:({kind})=>kind==="folder"?{selectionId,names:["new"]}:
      kind==="drop"?{selectionId:sourceId,names:["drop"]}:first.promise,
    rdp_upload_collect(args){calls.push(args);return {selectionId,items:[{sourceId,name:"x",size:3,relativePath:"new/x"}]}},
  }))
  const pending=ui.pickNative(false)
  assert.equal(ui.reserveDrop()(),true)
  await ui.offerLocal(["/drop"])
  const stale=ui.confirmLocal(ui.pending.value)
  ui.cancelAll()
  await ui.pickNative(true)
  first.resolve({selectionId:"d".repeat(32),names:["old"]})
  await pending
  stale()
  assert.deepEqual(ui.pending.value,["new"])
  assert.deepEqual(calls,[])
  const confirm=ui.confirmLocal(ui.pending.value)
  confirm()
  confirm()
  await turn()
  await ui.settled()
  assert.deepEqual(calls,[{sid:"s",controlToken:"test",selectionId}])
  assert.deepEqual(ui.jobs.value.map(j=>j.state),["placed"])
})

test("a retired scan cannot enqueue, report a late error or release the next scan",async()=>{
  for(const fail of [false,true]){
    const scans=[Promise.withResolvers(),Promise.withResolvers()]
    let index=0
    const ui=panel(false,desktopApi(),uploadHost({
      rdp_upload_choose:({paths})=>({selectionId:index?sourceId:selectionId,names:[paths[0].slice(1)]}),
      rdp_upload_collect:()=>scans[index++].promise,
    }))
    for(const path of ["/one","/two"]){
      await ui.offerLocal([path])
      ui.confirmLocal(ui.pending.value)()
      await turn()
      if(path==="/one") ui.cancelAll()
    }
    if(fail) scans[0].reject(Error("private"))
    else scans[0].resolve({selectionId,items:[{sourceId,name:"one",size:1,relativePath:"one"}]})
    await turn()
    assert.equal(ui.scanning.value,true)
    assert.equal(ui.error.value,"")
    assert.equal(ui.jobs.value.length,0)
    ui.cancelAll()
    scans[1].resolve([])
    await turn()
  }
})

function webPicker(){
  const ui=panel(true,api())
  const input=()=>({files:[],click(){this.clicked=true}})
  ui.remount=()=>{ui.pickFiles.value=input();ui.pickFolder.value=input()}
  ui.remount()
  ui.change=(target,...files)=>{target.files=files;ui.pick({target})}
  return ui
}

test("browser picker nodes retire with their grant and an old cancel cannot cancel a newer request",async()=>{
  for(const retire of Object.values(retireSelection)){
    const ui=webPicker()
    await ui.pickWeb(false)
    const old=ui.pickFiles.value
    retire(ui)
    ui.error.value="current"
    ui.change(old,new File(["x"],"old"))
    assert.equal(ui.error.value,"current")
    assert.equal(ui.jobs.value.length,0)
  }
  const ui=webPicker(),file=new File(["x"],"same")
  await ui.pickWeb(false)
  const old=ui.pickFiles.value
  ui.change(old,file,new File([],"empty"))
  ui.change(old,file)
  await ui.pickWeb(false)
  assert.notEqual(ui.pickFiles.value,old)
  ui.cancelPick({target:old})
  ui.change(old,new File(["x"],"late"))
  ui.change(ui.pickFiles.value,file)
  await ui.settled()
  assert.deepEqual(ui.jobs.value.map(j=>j.name),["same","empty","same"])
})

test("Web cancel and loss of parent authority invalidate a change before child props update",async()=>{
  const ui=webPicker()
  await ui.pickWeb(false)
  const canceled=ui.pickFiles.value
  ui.cancelPick({target:canceled})
  ui.change(canceled,nested())
  await ui.pickWeb(false)
  ui.update({selectionAccess:()=>false})
  ui.change(ui.pickFiles.value,nested())
  assert.equal(ui.jobs.value.length,0)
})

test("folder picker keeps distinct batches, rejects incomplete relative paths and ignores old nodes",async()=>{
  const ui=webPicker(),one=nested(),two=nested()
  await ui.pickWeb(true)
  const folder=ui.pickFolder.value
  ui.change(folder,one)
  ui.change(folder,one)
  ui.change(folder,two)
  await ui.settled()
  assert.deepEqual(ui.jobs.value.map(j=>j.name),[original,original])
  await ui.pickWeb(true)
  ui.change(folder,nested())
  ui.change(ui.pickFolder.value,nested(),new File([],"missing"))
  assert.equal(ui.jobs.value.length,2)
  assert.equal(ui.error.value,"rdp.useFolder")
})

test("directory drop scans every page atomically and reports an archive alternative for partial trees",async()=>{
  const entry=name=>({name,isFile:true,isDirectory:false,file:ok=>ok(new File(["a"],name))})
  const dir=pages=>({name:"folder",isDirectory:true,isFile:false,createReader:()=>({
    readEntries(ok,fail){const page=pages.shift();if(page instanceof Error)fail(page);else ok(page)},
  })})
  const ui=panel(true,api())
  await ui.dropEntries([dir([[entry("a")],[entry("b")],[]])])
  await ui.settled()
  assert.deepEqual(ui.jobs.value.map(j=>j.name),["folder/a","folder/b"])
  for(const bad of [dir([[]]),dir([[entry("partial")],Error("private")]),dir([[null]]),
    {...entry("broken"),file:(_,fail)=>fail(Error("private"))},{name:"unsupported",isDirectory:true}]){
    await ui.dropEntries([entry("not-sent"),bad])
    assert.equal(ui.jobs.value.length,2)
    assert.equal(ui.error.value,"rdp.useFolder")
  }
  assert.match(zh.useFolder,/压缩/)
  assert.match(en.useFolder,/archive/)
})

test("rendered cancel releases a pending or scanning desktop selection and fences late approval",async()=>{
  for(const locale of [zh,en]) for(const scanning of [false,true]){
    const wait=Promise.withResolvers(), host=uploadHost({rdp_upload_collect:()=>wait.promise})
    const backend=desktopApi()
    backend.start=()=>assert.fail("canceled selection reached POST")
    const ui=panel(false,backend,host)
    await ui.offerLocal(["/private/x"])
    const confirm=ui.confirmLocal(ui.pending.value)
    const pending=scanning?confirm():undefined
    await turn()
    assert.equal(ui.scanning.value,scanning)
    ui.rendered(locale).cancelScan()
    assert.equal(ui.scanning.value,false)
    assert.deepEqual(ui.pending.value,[])
    wait.resolve({selectionId,items:[{name:"x",relativePath:"x",size:3,sourceId}]})
    await pending
    await confirm()
    await ui.settled()
    await turn()
    assert.deepEqual(ui.jobs.value,[])
    assert.deepEqual(host.commands(),["rdp_upload_choose",...(scanning?["rdp_upload_collect"]:[]),"rdp_upload_release"])
  }
})

test("desktop selection does not inspect paths or start transfer until approval", async () => {
  const host=uploadHost(), backend=desktopApi(), posts=[],start=backend.start
  backend.start=(control,body)=>{posts.push(body);return start(control,body)}
  const ui=panel(false,backend,host)
  await ui.offerLocal(["/private/x"])
  assert.deepEqual(host.commands(),["rdp_upload_choose"])
  assert.deepEqual(posts,[])
  assert.deepEqual(ui.pending.value,["x"])
  for(const locale of [zh,en]) {
    const row=ui.rows(locale)[0]
    assert.deepEqual(row.names,["x"])
    assert.ok(row.text.includes(locale.reviewPaths))
    assert.doesNotMatch(row.text,/private/)
  }
  await ui.confirmLocal(ui.pending.value)()
  await ui.settled()
  assert.deepEqual(posts,[{direction:"upload",name:"x",relativePath:"x",size:3}])
  assert.deepEqual(host.commands(),["rdp_upload_choose","rdp_upload_collect","rdp_upload_send","rdp_upload_release"])
  assert.equal(ui.jobs.value[0].state,"placed")
  assert.equal(ui.sources.size,0)
})

test("browser queue ignores local paths, retries failures from scratch and drops completed references", async () => {
  const backend = api()
  const send = backend.upload
  backend.upload = async () => { throw Error("Network Error") }
  const ui = panel(true,backend)
  ui.offerLocal(["/local"])
  assert.equal(ui.pending.value.length,0)
  ui.addFiles([new File(["abc"],"x"),new File([],"y")])
  ui.cancel(ui.jobs.value[1])
  await ui.settled()
  assert.deepEqual(ui.jobs.value.map(j=>j.state),["interrupted","canceled"])
  backend.upload = send
  for (const job of [...ui.jobs.value]) ui.retry(job)
  await ui.settled()
  assert.deepEqual(ui.jobs.value.map(j=>[j.task,j.state,j.done]),[["2","placed",3],["3","placed",0]])
  assert.equal(ui.sources.size,0)
  ui.clear()
  assert.equal(ui.jobs.value.length,0)
})

test("cancel during creation reconciles the server task before reporting cancellation", async () => {
  const backend = api()
  const start = Promise.withResolvers()
  const calls = []
  backend.start = () => start.promise
  backend.cancel = async (_,id) => { calls.push(id); return {status:"canceled"} }
  const ui = panel(true,backend)
  ui.addFiles([new File(["x"],"x")])
  await Promise.resolve()
  const job = ui.jobs.value[0]
  ui.cancel(job)
  assert.equal(job.state,"canceling")
  start.resolve({transferId:"t",sid:"s",bytesTotal:1,direction:"upload"})
  await ui.settled()
  assert.deepEqual(calls,["t"])
  assert.equal(job.state,"canceled")
})

test("relinquishing ownership drains in-flight bytes without canceling, starting queued work or polling with stale control", async () => {
  const backend = api()
  const entered = Promise.withResolvers()
  const finish = Promise.withResolvers()
  const calls = []
  const start = backend.start, upload = backend.upload
  backend.start = (...args) => { calls.push("start"); return start(...args) }
  backend.upload = async (...args) => {
    calls.push("upload")
    entered.resolve()
    await finish.promise
    return upload(...args)
  }
  backend.cancel = async () => { calls.push("cancel") }
  backend.tasks = async () => { calls.push("poll"); return [] }
  const ui = panel(true,backend)
  ui.addFiles([new File(["abc"],"one"),new File(["def"],"two")])
  await entered.promise
  const drained = ui.relinquish()
  ui.cancelAll()
  ui.addFiles([new File(["ghi"],"three")])
  finish.resolve()
  await drained
  assert.deepEqual(calls,["start","upload"])
  assert.equal(ui.jobs.value[0].state,"placed")
  assert.equal(ui.sources.size,0)
})

const folder = {name:"取回目录",fileId:"dir",size:500,ready:true,directory:true}
const zipTask = {transferId:"zip",sid:"s",bytesTotal:32,direction:"download",status:"queued",stage:"download",bytesDone:0}
function nativeHost(overrides={}) {
  const calls=[]
  let next=0
  const handlers={
    rdp_save_choose:()=>({saveId:String(++next).padStart(32,"0")}),
    rdp_save_download:({transferId,bytesTotal})=>({status:"saved",transferId,bytesDone:bytesTotal}),
    rdp_save_cancel:()=>true,
    ...overrides,
  }
  return {calls,handlers,commands:()=>calls.map(c=>c.command),bridge:{
    Channel:class {},
    async invoke(command,args){
      calls.push({command,args})
      return handlers[command](args)
    },
  }}
}
function exchange() {
  const calls = []
  return {
    ...api(), calls,
    async files(){ return [folder] },
    async start(_,body){ calls.push(body); return zipTask },
    async download(_,id,signal,progress){
      assert.equal(id,"zip")
      signal.throwIfAborted()
      progress(32)
      return {data:new Blob([new Uint8Array(32)],{type:"application/octet-stream"}),
        headers:{"content-disposition":"attachment"}}
    },
  }
}

function localDownload(size=7,locale=zh){
  const host=nativeHost(),backend=exchange(),requests=[]
  const file={fileId:"file",name:"记录.txt",size,ready:true}
  const task={...zipTask,transferId:"one",bytesTotal:size}
  backend.files=async()=>[file]
  backend.start=async(control,body)=>{
    backend.calls.push(body)
    requests.push(["POST",control.controlToken,host.commands()])
    return task
  }
  backend.cancel=async(_,id)=>{requests.push(["DELETE",id])}
  backend.download=async()=>{requests.push(["GET content"]);throw Error("unexpected")}
  const ui=panel(false,backend,host,false,locale)
  ui.files.value=[file]
  return {ui,host,backend,requests,file,task,begin:()=>ui.requestDownload(file)}
}

test("desktop saves regular and empty files by ticket alone, in choose, POST, native stream order",async()=>{
  for(const [size,locale] of [[7,en],[0,zh]]){
    const {ui,host,backend,requests,file,begin}=localDownload(size,locale)
    begin()
    await ui.settled()
    assert.deepEqual(requests,[["POST","test",["rdp_save_choose"]]])
    assert.deepEqual(backend.calls,[{direction:"download",fileId:"file"}])
    assert.deepEqual(host.commands(),["rdp_save_choose","rdp_save_download"])
    assert.deepEqual(host.calls[0].args,{sid:"s",controlToken:"test",name:file.name,title:locale.saveAs})
    const {onProgress,...args}=host.calls[1].args
    assert.ok(onProgress instanceof host.bridge.Channel)
    assert.deepEqual(args,{sid:"s",controlToken:"test",saveId:"1".padStart(32,"0"),transferId:"one",bytesTotal:size})
    const [job]=ui.jobs.value
    assert.deepEqual([job.state,job.done,job.retry,ui.sources.size],["saved",size,false,0])
    assert.deepEqual(ui.downloads,[])
  }
  for(const path of ["../rdpDesktopFiles.ts","../rdpFiles.ts","../rdpNativeSave.ts","../../components/RdpFiles.vue"]){
    const source=readFileSync(new URL(path,import.meta.url),"utf8")
    assert.doesNotMatch(source,/plugin:dialog\|save|chooseDestination|renameLocalFs|removeLocalFs|createLocalFile|saveLocalFile|\bpublish\(/)
  }
})

test("inactive panels, old hosts, unsafe names and malformed tickets cannot start a download",async()=>{
  for(const mode of ["inactive","missing","unsafe","invalid","oversized"]){
    const {ui,host,requests,file,begin}=localDownload()
    if(mode==="inactive") ui.update({active:false})
    if(mode==="missing") host.handlers.rdp_save_choose=()=>Promise.reject("Command rdp_save_choose not found /private")
    if(mode==="invalid") host.handlers.rdp_save_choose=()=>({saveId:"bad"})
    if(mode==="unsafe") file.name="file.lnk"
    if(mode==="oversized") file.name="文".repeat(66)+"ab.zip"
    begin()
    await ui.settled()
    assert.deepEqual(requests,[])
    assert.deepEqual(host.commands(),["missing","invalid"].includes(mode)?["rdp_save_choose"]:[])
    if(mode==="missing"){
      assert.equal(ui.jobs.value[0].state,"saveUnavailable")
      assert.doesNotMatch(ui.rows()[0].text,/private/)
    }
  }
})

test("unclaimed choices are released once on POST failure, invalid metadata and length mismatch",async()=>{
  for(const patch of [null,{sid:"wrong"},{transferId:"../other"},{direction:"upload"},{status:"running"},
    {status:"completed"},{stage:"snapshot"},{bytesDone:1},{errorCode:"bad"},{placedPath:"x"},
    {bytesTotal:null},{bytesTotal:8}]){
    const {ui,host,backend,task,begin}=localDownload()
    if(patch) Object.assign(task,patch)
    else backend.start=async()=>{throw Error("RDP_FILE_NOT_READY")}
    begin()
    await ui.settled()
    assert.deepEqual(host.commands(),["rdp_save_choose","rdp_save_cancel"])
    assert.deepEqual(host.calls[1].args,{sid:"s",saveId:"1".padStart(32,"0")})
    assert.notEqual(ui.jobs.value[0].state,"saved")
    assert.deepEqual(ui.downloads,[])
  }
})

test("closing or rotating during a native choice or POST retires a late ticket without streaming",async()=>{
  for(const phase of ["choose","post"]) for(const action of ["close","inactive","cancel","unmount","move","revoke"]){
    const {ui,host,backend,requests,task,begin}=localDownload(),pending=Promise.withResolvers()
    if(phase==="choose") host.handlers.rdp_save_choose=()=>pending.promise
    else backend.start=()=>pending.promise
    begin()
    await turn()
    assert.equal(ui.jobs.value[0].state,phase==="choose"?"choosing":"startingTransfer")
    if(action==="close") {ui.update({open:false});ui.update({open:true})}
    if(action==="inactive") ui.update({active:false})
    if(action==="cancel") ui.cancelAll()
    if(action==="unmount") ui.unmount()
    if(action==="move") ui.relinquish()
    if(action==="revoke") ui.revoke()
    pending.resolve(phase==="choose"?{saveId:"a".repeat(32)}:task)
    await ui.settled()
    await turn()
    assert.deepEqual(host.commands(),["rdp_save_choose","rdp_save_cancel"])
    assert.deepEqual(requests,phase==="post" && !["move","unmount","revoke"].includes(action)?[["DELETE","one"]]:[])
  }
})

test("commit and exact success win over cancel, progress alone never proves success",async()=>{
  for(const cancelFirst of [true,false]){
    const {ui,host,requests,begin}=localDownload(),pending=Promise.withResolvers()
    host.handlers.rdp_save_download=()=>pending.promise
    begin()
    await turn()
    const [job]=ui.jobs.value,emit=host.calls[1].args.onProgress.onmessage
    for(const bytesDone of [3,1,8]) emit({stage:"saving",bytesDone})
    assert.deepEqual([job.state,job.done],["saving",3])
    if(cancelFirst) ui.cancel(job)
    emit({stage:"committing",bytesDone:7})
    ui.cancelAll()
    assert.deepEqual([job.state,job.done],["committing",7])
    pending.resolve({status:"saved",transferId:"one",bytesDone:7})
    await ui.settled()
    assert.equal(job.state,"saved")
    assert.equal(requests.length,1)
    assert.equal(host.calls.length,cancelFirst?3:2)
  }
})

test("handover leaves the claimed stream with Rust and the next panel sees only task history",async()=>{
  const {ui,host,backend,requests,task,begin}=localDownload(),pending=Promise.withResolvers()
  host.handlers.rdp_save_download=()=>pending.promise
  begin()
  begin()
  await turn()
  const drained=ui.relinquish()
  ui.unmount()
  const next=panel(false,backend,host,false,zh,"new")
  const polls=[]
  backend.files=async control=>{polls.push(control.controlToken);return []}
  backend.tasks=async control=>{polls.push(control.controlToken);return [{...task,status:"running",bytesDone:3}]}
  await next.refresh()
  assert.equal(next.unmatched.value[0].state,"running")
  pending.resolve({status:"saved",transferId:"one",bytesDone:7})
  await drained
  backend.tasks=async control=>{polls.push(control.controlToken);return [{...task,status:"completed",stage:"sentToBrowser",bytesDone:7}]}
  await next.refresh()
  assert.deepEqual(polls,["new","new","new","new"])
  assert.equal(next.unmatched.value[0].state,"saveCheck")
  assert.notEqual(ui.jobs.value[0].state,"saved")
  assert.deepEqual(host.commands(),["rdp_save_choose","rdp_save_download"])
  assert.equal(requests.length,1)
})

test("only complete desktop publication history reports saved and only browser handoff reports sent",async()=>{
  for(const web of [false,true])for(const bytes of [0,7]){
    const backend=api(), ui=panel(web,backend)
    const record={...zipTask,status:"completed",bytesTotal:bytes,bytesDone:bytes,stage:"savedLocally"}
    for(const patch of [{},{stage:"sentToBrowser"},{stage:"download"},{stage:undefined},
      {bytesTotal:bytes+1},{errorCode:"RDP_FILE_IO"},{placedPath:"x"}]){
      backend.tasks=async()=>[{...record,...patch}]
      await ui.refresh()
      const expected=web?(patch.stage==="sentToBrowser"?"sent":"check"):(Object.keys(patch).length?"saveCheck":"saved")
      assert.equal(ui.unmatched.value[0].state,expected)
    }
  }
})

test("missing receipts, late success and cancellation after committing stay unconfirmed across polls",async t=>{
  t.mock.timers.enable({apis:["setTimeout"]})
  for(const mode of ["timeout","short","lost","canceled","foreign"]){
    const {ui,host,backend,task,begin}=localDownload(),pending=Promise.withResolvers()
    host.handlers.rdp_save_download=()=>pending.promise
    begin()
    await turn()
    const [job]=ui.jobs.value,emit=host.calls[1].args.onProgress.onmessage
    emit({stage:"committing",bytesDone:7})
    const receipt={status:"saved",transferId:"one",bytesDone:7}
    if(mode==="timeout") t.mock.timers.tick(120_001)
    else if(mode==="short") pending.resolve({...receipt,bytesDone:6})
    else if(mode==="foreign") pending.resolve({...receipt,transferId:"other"})
    else pending.reject(mode==="lost"?"private details":"RDP_SAVE_CANCELED")
    await ui.settled()
    pending.resolve(receipt)
    backend.tasks=async()=>[{...task,status:"completed",stage:"sentToBrowser",bytesDone:7}]
    await turn()
    await ui.refresh()
    assert.equal(job.state,"saveCheck")
    backend.tasks=async()=>[{...task,status:"completed",stage:"savedLocally",bytesDone:7}]
    await ui.refresh()
    ui.retry(job)
    await ui.settled()
    assert.deepEqual([job.state,job.retry,ui.sources.size],["saveCheck",false,0])
    assert.equal(backend.calls.length,1)
    assert.deepEqual(host.commands(),["rdp_save_choose","rdp_save_download"])
    for(const locale of [zh,en]) assert.ok(ui.rows(locale)[0].text.includes(locale.saveCheck))
  }
})

const uncertainDownload = {...zipTask,transferId:"one",bytesTotal:7,bytesDone:0,
  status:"failed",errorCode:"RDP_SAVE_UNCONFIRMED"}

function assertCheckOnly(ui){
  for(const locale of [zh,en]){
    const [{text}]=ui.rows(locale)
    assert.ok(text.includes(locale.saveCheck))
    for(const key of ["saveIO","retryTransfer","saved","canceled"]) assert.ok(!text.includes(locale[key]))
    assert.doesNotMatch(text,/RDP_FILE_IO|RDP_SAVE_UNCONFIRMED/)
  }
}

test("desktop rejects uncertain publication without retry even when progress or cancellation races the receipt",async()=>{
  for(const [reason,commit,cancel] of [["RDP_SAVE_UNCONFIRMED",false,false],["RDP_SAVE_UNCONFIRMED",false,true],
    ["RDP_SAVE_UNCONFIRMED",true,false],["RDP_SAVE_IO",true,false]]){
    const {ui,host,backend,requests,begin}=localDownload(),pending=Promise.withResolvers()
    host.handlers.rdp_save_download=()=>pending.promise
    begin()
    await turn()
    const [job]=ui.jobs.value
    if(commit) host.calls[1].args.onProgress.onmessage({stage:"committing",bytesDone:7})
    if(cancel) ui.cancel(job)
    pending.reject(reason)
    await ui.settled()
    await turn()
    backend.tasks=async()=>[{...uncertainDownload,status:"canceled",errorCode:null}]
    await ui.refresh()
    assert.equal(job.state,"saveCheck")
    backend.tasks=async()=>[{...task,status:"completed",stage:"savedLocally",bytesDone:7}]
    await ui.refresh()
    ui.retry(job)
    await ui.settled()
    assert.deepEqual([job.state,job.retry,ui.sources.size],["saveCheck",false,0])
    assertCheckOnly(ui)
    assert.equal(requests.length,1)
    assert.equal(host.commands().filter(c=>c==="rdp_save_download").length,1)
  }
})

test("a matching GET fences late failures and progress but an exact saved receipt still wins",async()=>{
  for(const saved of [true,false]){
    const {ui,host,backend,begin}=localDownload(),pending=Promise.withResolvers()
    host.handlers.rdp_save_download=()=>pending.promise
    begin()
    await turn()
    backend.tasks=async()=>[uncertainDownload]
    await ui.refresh()
    host.calls[1].args.onProgress.onmessage({stage:"committing",bytesDone:7})
    assertCheckOnly(ui)
    if(saved) pending.resolve({status:"saved",transferId:"one",bytesDone:7})
    else pending.reject("RDP_SAVE_CANCELED")
    await ui.settled()
    await turn()
    await ui.refresh()
    assert.equal(ui.jobs.value[0].state,saved?"saved":"saveCheck")
    assert.equal(ui.jobs.value[0].retry,false)
  }
})

test("pre-commit IO keeps guidance until a valid matching desktop history result arrives",async()=>{
  const {ui,host,backend,begin}=localDownload(),stale=Promise.withResolvers()
  backend.tasks=()=>stale.promise
  const early=ui.refresh()
  host.handlers.rdp_save_download=()=>Promise.reject("RDP_SAVE_IO")
  begin()
  await ui.settled()
  stale.resolve([uncertainDownload])
  await early
  const [job]=ui.jobs.value
  for(const patch of [{sid:"other"},{transferId:"two"},{direction:"upload"},{status:"running"},{stage:"snapshot"},
    {placedPath:"x"},{bytesTotal:8},{bytesDone:8},{errorCode:"RDP_SAVE_UNCONFIRMED detail"},
    {errorCode:"RDP_FILE_IO",bytesDone:6},null]){
    backend.tasks=async()=>patch?[{...uncertainDownload,...patch}]:[uncertainDownload,uncertainDownload]
    await ui.refresh()
    assert.deepEqual([job.state,job.retry],["saveIO",true])
  }
  for(const locale of [zh,en]) assert.ok(ui.rows(locale)[0].text.includes(locale.saveIO))
  backend.tasks=async()=>[uncertainDownload]
  await ui.refresh()
  assertCheckOnly(ui)
  assert.equal(ui.sources.size,0)
})

test("retired panels ignore late GET and invoke errors, new owners see failed downloads without retry",async()=>{
  const {ui,host,backend,begin,requests}=localDownload(),pending=Promise.withResolvers(),poll=Promise.withResolvers()
  host.handlers.rdp_save_download=()=>pending.promise
  begin()
  await turn()
  backend.tasks=()=>poll.promise
  const refreshing=ui.refresh()
  const drained=ui.relinquish()
  const moved=panel(false,backend,host,false,en,"new")
  backend.tasks=async()=>[uncertainDownload]
  await moved.refresh()
  assertCheckOnly(moved)
  poll.resolve([uncertainDownload])
  pending.reject("RDP_SAVE_UNCONFIRMED")
  await Promise.all([drained,refreshing])
  assert.equal(ui.jobs.value[0].state,"saving")
  assert.equal(requests.length,1)
  assert.deepEqual(host.commands(),["rdp_save_choose","rdp_save_download"])
})

test("legacy full-length IO includes empty files, while partial IO, Web and uploads keep their classification",async()=>{
  for(const [patch,state] of [[{},"saveCheck"],[{errorCode:"RDP_FILE_IO",bytesDone:7},"saveCheck"],
    [{errorCode:"RDP_FILE_IO",bytesTotal:0,stage:undefined},"saveCheck"],
    [{errorCode:"RDP_FILE_IO",bytesDone:6},"fileError"],[{stage:"snapshot"},"fileError"],
    [{direction:"upload",stage:"upload"},"fileError"]]){
    const backend=exchange()
    backend.tasks=async()=>[{...uncertainDownload,...patch}]
    for(const web of [false,true]){
      const ui=panel(web,backend)
      await ui.refresh()
      assert.equal(ui.unmatched.value[0].state,web?"fileError":state)
      if(!web && state==="saveCheck") assertCheckOnly(ui)
    }
  }
})

test("conflict preserves the target and manual retry chooses a fresh ticket",async()=>{
  const {ui,host,begin,task}=localDownload()
  host.handlers.rdp_save_download=()=>Promise.reject("RDP_SAVE_CHANGED")
  begin()
  await ui.settled()
  await turn()
  assert.equal(ui.jobs.value[0].state,"saveChanged")
  assert.match(ui.rows(zh)[0].text,/保留.*刷新.*新名称/)
  assert.match(ui.rows(en)[0].text,/kept.*Refresh.*new name/)
  task.transferId="two"
  host.handlers.rdp_save_download=()=>({status:"saved",transferId:"two",bytesDone:7})
  ui.retry(ui.jobs.value[0])
  await ui.settled()
  assert.equal(ui.jobs.value[0].state,"saved")
  assert.deepEqual(host.commands(),["rdp_save_choose","rdp_save_download","rdp_save_choose","rdp_save_download"])
  assert.notEqual(host.calls[1].args.saveId,host.calls[3].args.saveId)
})

test("native ZIP adds its suffix after the 200-byte directory name and validates the archive size",async()=>{
  for(const size of [21,32,defaults.sessionBytes+1]){
    const backend=exchange(),host=nativeHost(),dir={...folder,name:"文".repeat(66)+"ab"}
    backend.files=async()=>[dir]
    backend.start=async(_,body)=>{backend.calls.push(body);return {...zipTask,bytesTotal:size}}
    const ui=panel(false,backend,host,true)
    await ui.refresh()
    ui.requestDownload(dir)
    assert.deepEqual(host.calls,[])
    assert.deepEqual(backend.calls,[])
    ui.confirmSnapshot()
    await ui.settled()
    assert.deepEqual(backend.calls,[{direction:"download",fileId:"dir",confirmSnapshot:true}])
    assert.equal(host.calls[0].args.name,dir.name+".zip")
    assert.deepEqual(host.commands(),["rdp_save_choose",size===32?"rdp_save_download":"rdp_save_cancel"])
    assert.equal(ui.jobs.value[0].state,size===32?"saved":size===21?"changedFile":"quota")
  }
})

test("folder snapshot requires capability, explicit approval and an unchanged ready listing",async()=>{
  for(const enabled of [false,undefined,true]){
    const backend=exchange()
    const ui=panel(true,backend,null,enabled)
    await ui.refresh()
    assert.equal(ui.files.value.length,enabled?1:0)
    ui.requestDownload(folder)
    assert.equal(!!ui.snapshot.value,!!enabled)
    assert.deepEqual(backend.calls,[])
    backend.files=async()=>[{...folder,size:501}]
    await ui.refresh()
    ui.confirmSnapshot()
    await ui.settled()
    assert.deepEqual(backend.calls,[])
    assert.deepEqual(ui.downloads,[])
  }
})

test("drive denial preserves retrieval and blocks queued uploads until manual retry",async()=>{
  const backend=api(),started=Promise.withResolvers(),release=Promise.withResolvers()
  const send=backend.upload
  backend.upload=async(...args)=>{started.resolve();await release.promise;return send(...args)}
  const ui=panel(true,backend)
  ui.addFiles([new File(["a"],"first"),new File(["b"],"queued")])
  await started.promise
  ui.block(true)
  release.resolve()
  await ui.settled()
  const queued=ui.jobs.value[1]
  ui.addFiles([new File(["x"],"drop")])
  ui.retry(queued)
  assert.deepEqual(ui.jobs.value.map(j=>j.state),["placed","canceled"])
  ui.block(false)
  ui.retry(queued)
  await ui.settled()
  assert.deepEqual(ui.jobs.value.map(j=>j.state),["placed","placed"])
  assert.deepEqual([0,1024,1536,268435456,1073741824].map(helpers.readableBytes),
    ["0 B","1 KiB","1.5 KiB","256 MiB","1 GiB"])
})

test("ZIP uses archive bytes and the same confirmed snapshot request on desktop and Web",async()=>{
  for(const web of [true,false]){
    const backend=exchange(),host=nativeHost()
    if(!web) backend.download=()=>assert.fail("desktop requested browser content")
    const ui=panel(web,backend,host,true)
    await ui.refresh()
    ui.requestDownload(folder)
    ui.block(true)
    ui.confirmSnapshot()
    await ui.settled()
    assert.deepEqual(backend.calls,[{direction:"download",fileId:"dir",confirmSnapshot:true}])
    const [job]=ui.jobs.value
    assert.deepEqual([job.done,job.total,job.state],[32,32,web?"browser":"saved"])
    assert.deepEqual(ui.downloads,web?["取回目录.zip"]:[])
    assert.deepEqual(host.commands(),web?[]:["rdp_save_choose","rdp_save_download"])
    if(!web){
      assert.equal(host.calls[0].args.name,"取回目录.zip")
      assert.equal(host.calls[1].args.bytesTotal,32)
    }
  }
})

test("a failed directory task requires fresh approval on retry, ordinary downloads omit confirmSnapshot",async()=>{
  const backend=exchange()
  const file={fileId:"file",name:"file.txt",size:32,ready:true}
  backend.files=async()=>[folder,file]
  const start=backend.start
  backend.start=async()=>({...zipTask,status:"failed",errorCode:"RDP_FILE_NOT_READY"})
  const ui=panel(true,backend,null,true)
  await ui.refresh()
  ui.requestDownload(folder)
  ui.confirmSnapshot()
  await ui.settled()
  assert.equal(ui.jobs.value[0].state,"notReady")
  ui.block(true)
  backend.start=start
  ui.retry(ui.jobs.value[0])
  assert.deepEqual(backend.calls,[])
  ui.confirmSnapshot()
  await ui.settled()
  ui.requestDownload(file)
  await ui.settled()
  assert.deepEqual(backend.calls[1],{direction:"download",fileId:"file"})
  assert.deepEqual(ui.downloads,["取回目录.zip","file.txt"])
})

test("cancel while preparing ZIP reconciles its task and never delivers bytes",async()=>{
  const backend=exchange(), start=Promise.withResolvers(), stopped=[]
  backend.start=()=>start.promise
  backend.cancel=async(_,id)=>{stopped.push(id);return {status:"canceled"}}
  const ui=panel(true,backend,null,true)
  await ui.refresh()
  ui.requestDownload(folder)
  ui.confirmSnapshot()
  await Promise.resolve()
  const [job]=ui.jobs.value
  assert.equal(job.state,"snapshotting")
  ui.cancel(job)
  start.resolve(zipTask)
  await ui.settled()
  assert.equal(job.state,"canceled")
  assert.deepEqual(stopped,["zip"])
  assert.deepEqual(ui.downloads,[])
})

test("ZIP attachment rejects unknown, oversized and truncated totals",async()=>{
  const limits={...defaults,fileBytes:100,sessionBytes:600}
  validateBatch([folder],limits)
  for(const bytesTotal of [undefined,0,21,32.5,601,NaN])
    assert.throws(()=>helpers.downloadTotal(folder,{...zipTask,bytesTotal},limits))
  const backend=exchange()
  backend.start=async()=>({...zipTask,bytesTotal:33})
  const ui=panel(true,backend,null,true)
  await ui.refresh()
  ui.requestDownload(folder)
  ui.confirmSnapshot()
  await ui.settled()
  assert.equal(ui.jobs.value[0].state,"changedFile")
  assert.deepEqual(ui.downloads,[])
})

test("rotation during snapshot creation prevents old owner from starting content or canceling",async()=>{
  const backend=exchange(), pending=Promise.withResolvers(), requests=[]
  backend.start=()=>pending.promise
  backend.download=async()=>requests.push("content")
  backend.cancel=async()=>requests.push("cancel")
  const ui=panel(true,backend,null,true)
  await ui.refresh()
  ui.requestDownload(folder)
  ui.confirmSnapshot()
  await Promise.resolve()
  const drained=ui.relinquish()
  pending.resolve(zipTask)
  await drained
  assert.deepEqual(requests,[])
  assert.deepEqual(ui.downloads,[])
})

test("canceling native ZIP destination selection never requests an archive",async()=>{
  const backend=exchange()
  const ui=panel(false,backend,nativeHost({rdp_save_choose:()=>null}),true)
  await ui.refresh()
  ui.requestDownload(folder)
  ui.confirmSnapshot()
  await ui.settled()
  assert.equal(ui.jobs.value[0].state,"canceled")
  assert.deepEqual(backend.calls,[])
})

async function submitNative(ui) {
  await ui.pickNative(false)
  await ui.confirmLocal(ui.pending.value)()
  await turn()
}

test("native queue holds the batch across sibling completion and explicitly confirmed retry only",async()=>{
  const host=uploadHost({
    rdp_upload_choose:()=>({selectionId,names:["x","x"]}),
    rdp_upload_collect:()=>({selectionId,items:[sourceId,"c".repeat(32)].map(id=>({
      sourceId:id,name:"x",relativePath:"x",size:3,
    }))}),
    rdp_upload_send:({transferId})=>transferId==="2"
      ? uploadFailure("RDP_UPLOAD_READ",{transferId})
      : {...completed,transferId,placedPath:transferId==="1"?"x":"new-x"},
  })
  const ui=panel(false,desktopApi(),host)
  await submitNative(ui)
  await ui.settled()
  assert.deepEqual(ui.jobs.value.map(j=>j.state),["placed","uploadReadFailed"])
  for(const locale of [zh,en]) {
    assert.ok(ui.rows(locale)[1].text.includes(locale.uploadReadFailed))
    assert.ok(!ui.rows(locale)[1].text.includes(locale.uploadWriteFailed))
  }
  assert.equal(host.commands().includes("rdp_upload_release"),false)
  const failed=ui.jobs.value[1]
  host.confirm=()=>false
  ui.retry(failed)
  assert.equal(ui.jobs.value[1],failed)
  host.confirm=()=>true
  ui.retry(failed)
  await ui.settled()
  assert.deepEqual(ui.jobs.value.map(j=>[j.task,j.state,j.location.path]),[["1","placed","x"],["3","placed","new-x"]])
  assert.deepEqual(host.calls.filter(c=>c.command==="rdp_upload_send").map(c=>c.args.sourceId),[sourceId,"c".repeat(32),"c".repeat(32)])
  assert.equal(host.commands().filter(c=>c==="rdp_upload_release").length,1)
  assert.equal(ui.sources.size,0)
})

test("lost native receipt consults history before cleanup, with no replay or guessed success",async()=>{
  for(const mode of ["placed","missing","foreign","running","old","unavailable"]){
    const backend=desktopApi(), requests=[]
    const queued={...completed,stage:"upload",status:"queued",placedPath:undefined,bytesDone:0}
    const host=uploadHost({rdp_upload_send:({onProgress})=>{
      onProgress.onmessage({bytesDone:3})
      return Promise.reject(mode==="unavailable"?"Command rdp_upload_send not found":"private /secret")
    }})
    backend.tasks=async()=>{
      requests.push("GET")
      return mode==="placed"?[completed]:mode==="missing"?[]:mode==="old"?[{...completed,placedPath:undefined}]:
        mode==="foreign"?[{...completed,sid:"other"}]:mode==="running"?[{...queued,status:"running"}]:[queued]
    }
    backend.cancel=async()=>{requests.push("DELETE");return {...queued,status:"canceled"}}
    const ui=panel(false,backend,host)
    await submitNative(ui)
    await ui.settled()
    const [job]=ui.jobs.value
    assert.equal(requests[0],"GET")
    assert.equal(requests.includes("DELETE"),mode==="unavailable")
    assert.equal(job.state,["placed","old"].includes(mode)?"placed":mode==="unavailable"?"uploadUnavailable":"check")
    assert.equal(job.location?.path,mode==="placed"?renamed:undefined)
    assert.equal(job.retry,false)
    assert.equal(host.commands().filter(c=>c==="rdp_upload_send").length,1)
    assert.doesNotMatch(ui.error.value,/secret/)
    ui.unmount()
  }
})

test("native cancellation DELETE wins over late progress and completion, handover and revocation send no DELETE",async()=>{
  for(const mode of ["cancel","handover","revoke"]){
    const pending=Promise.withResolvers(), backend=desktopApi(), calls=[]
    const host=uploadHost({rdp_upload_send:()=>pending.promise})
    backend.cancel=async(_,id)=>{calls.push(id);return {...uploadFailure(undefined),status:"canceled"}}
    const ui=panel(false,backend,host)
    await submitNative(ui)
    const [job]=ui.jobs.value
    const report=host.calls.at(-1).args.onProgress.onmessage
    report({bytesDone:1})
    if(mode==="cancel") {
      ui.cancel(job)
      await ui.settled()
      assert.equal(job.state,"canceled")
    } else if(mode==="handover") void ui.relinquish()
    else ui.revoke()
    report({bytesDone:3})
    pending.resolve(completed)
    await ui.settled()
    assert.equal(job.done,1)
    assert.deepEqual(calls,mode==="cancel"?["1"]:[])
    if(mode==="cancel") ui.clear()
    assert.equal(ui.sources.size,0)
    assert.equal(host.commands().at(-1),"rdp_upload_release")
    if(mode==="handover") {
      backend.tasks=async()=>[completed]
      const next=panel(false,backend,host,false,zh,"next")
      await next.refresh()
      assert.equal(next.unmatched.value[0].location.path,renamed)
      assert.equal(host.commands().filter(c=>c==="rdp_upload_send").length,1)
    }
  }
})

test("no native send for stale POST, retired controller or changed source",async()=>{
  for(const mode of ["handover","revoke","changed","malformed","cancel"]){
    const start=Promise.withResolvers(), backend=desktopApi(), calls=[]
    const host=uploadHost({rdp_upload_send:()=>uploadFailure("RDP_FILE_CHANGED")})
    backend.start=()=>start.promise
    backend.cancel=async(_,id)=>{calls.push(id);return {...uploadFailure(undefined),status:"canceled"}}
    const ui=panel(false,backend,host)
    await submitNative(ui)
    if(mode==="handover") void ui.relinquish()
    if(mode==="revoke") ui.revoke()
    if(mode==="cancel") ui.cancelAll()
    start.resolve({sid:"s",transferId:"1",direction:"upload",stage:"upload",status:"queued",bytesDone:0,bytesTotal:mode==="malformed"?4:3})
    await ui.settled()
    assert.equal(host.commands().includes("rdp_upload_send"),mode==="changed")
    assert.deepEqual(calls,mode==="cancel"?["1"]:[])
    if(mode==="changed")assert.equal(ui.jobs.value[0].state,"changedFile")
    if(mode!=="cancel")assert.equal(ui.sources.size,0)
  }
})

test("restoring permission never revives a stale choice, a submitted queue survives closing the panel",async()=>{
  for(const retire of Object.values(retireSelection)){
    const host=uploadHost(),ui=panel(false,desktopApi(),host)
    await ui.pickNative(false)
    const stale=ui.confirmLocal(ui.pending.value)
    retire(ui)
    await stale()
    assert.deepEqual(host.commands(),["rdp_upload_choose","rdp_upload_release"])
  }
  const host=uploadHost(), backend=desktopApi(), ui=panel(false,backend,host)
  const pending=Promise.withResolvers(),start=backend.start
  backend.start=()=>pending.promise
  await submitNative(ui)
  ui.update({open:false})
  pending.resolve(await start(null,{size:3}))
  await ui.settled()
  assert.equal(ui.jobs.value[0].state,"placed")
  assert.equal(host.commands().at(-1),"rdp_upload_release")
})
