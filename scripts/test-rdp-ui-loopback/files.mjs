import assert from "node:assert/strict"
import {existsSync,statSync} from "node:fs"
import {join} from "node:path"

export async function roundTrip({peer,en,stage,wait,visible,find,click,shot,evaluate,call,state,downloads,home,select}){
  const paths=["from-client.bin","项目/甲/空文件.bin","项目/甲/同名.bin","项目/乙/同名.bin","项目/乙/深层/大文件.bin"]
  const placed=en?"Placed in shared folder":"已放入共享目录"
  const browser=en?"Handed to browser":"已交给浏览器"
  const statuses=()=>evaluate(`[...document.querySelectorAll(".exchange > section")].map(el=>({
    name:el.querySelector("bdi")?.textContent,
    status:el.querySelector('[role=status]')?.innerText
  }))`)
  async function complete(count){
    await wait(async()=>{
      const rows=await statuses()
      // After reclaim, new local downloads precede the five recovered uploads.
      return rows.length===count && rows.every((r,i)=>r.status?.includes(
        state.fileProbe ? (i<count-5?browser:placed) : (i<5?placed:browser)))
        && state.tasks.size===count && [...state.tasks.values()].every(t=>t.status==="completed")
    },"published UI and server tasks "+count,24000)
    assert.equal(state.starts,count)
    for(const t of state.tasks.values()){
      assert.equal(t.stage,t.direction==="upload"?"placed":"sentToBrowser")
      assert.equal(t.bytesDone,t.bytesTotal)
    }
  }
  async function choose(label,path){
    state.chooser=undefined
    await call("Page.setInterceptFileChooserDialog",{enabled:true})
    try{
      await click(".exchange button",label)
      const backendNodeId=await wait(()=>state.chooser,"file chooser")
      await call("DOM.setFileInputFiles",{backendNodeId,files:[join(peer.source,path)]})
    }finally{
      await call("Page.setInterceptFileChooserDialog",{enabled:false})
    }
  }
  stage("AT-07 file picker")
  await choose(en?"Select or drop":"选择或拖入",paths[0])
  await complete(1)
  stage("AT-07 directory picker")
  if(state.fileProbe){
    const {handover}=await import("./file-handover.mjs")
    await handover({en,stage,wait,visible,find,click,shot,evaluate,call,state,home,select,paths,choose,complete})
  }else await choose(en?"Choose folder":"选择文件夹","项目")
  await complete(5)
  assert.deepEqual((await statuses()).map(r=>r.name).sort(),[...paths].sort())
  assert.equal(state.puts.length,5)
  assert.equal(new Set(state.puts).size,5)
  assert.deepEqual(state.puts.map(id=>state.tasks.get(id).bytesDone).sort((a,b)=>a-b),[0,20,257,4099,8388731])
  assert.equal(peer.reports.length,0)
  assert.ok(!peer.events.has("FILE_IN") && !peer.events.has("FILE_OUT"))
  await shot("files-published")
  stage("AT-07 RDPDR after 5 publications")
  peer.uploaded()
  await wait(()=>{
    assert.ok(!peer.events.has("FAILED"))
    return peer.events.has("FILE_IN") && peer.events.has("FILE_OUT")
  },"RDPDR transfers",36000)
  assert.equal(peer.reports.length,10)
  stage("AT-07 refresh")
  await click(".retrieval button",en?"Refresh":"刷新")
  await visible(".retrieval bdi","from-server.bin")
  await visible(".retrieval bdi","项目")
  await shot("files-returned")
  stage("AT-07 browser download")
  await click(".retrieval button",en?"Download":"下载")
  const normal=join(downloads,"from-server.bin")
  await wait(()=>existsSync(normal) && statSync(normal).size===20,"ordinary download")
  await complete(6)
  stage("AT-07 directory confirmation")
  await click(".retrieval button",en?"Retrieve folder as ZIP":"取回文件夹 ZIP")
  await visible(".snapshot bdi","项目")
  await shot("files-confirm")
  assert.equal(state.starts,6)
  assert.equal(state.gets.length,1)
  assert.ok(!existsSync(join(downloads,"项目.zip")))
  await click(".snapshot button",en?"Create ZIP":"生成 ZIP")
  stage("AT-07 ZIP on disk")
  await complete(7)
  const zip=join(downloads,"项目.zip")
  await wait(()=>existsSync(zip) && statSync(zip).size===state.tasks.get(state.gets[1])?.bytesTotal,
    "archive download",20000)
  assert.equal(state.gets.length,2)
  assert.equal(state.puts.length,5)
  assert.equal(new Set([...state.puts,...state.gets]).size,7)
  for(const id of state.puts) assert.equal(state.tasks.get(id).direction,"upload")
  for(const id of state.gets) assert.equal(state.tasks.get(id).direction,"download")
  assert.equal(state.cancels.length,0)
  assert.equal(state.streams,state.fileProbe?2:1)
  assert.equal(state.certs.length,1)
  assert.equal(state.decisions.length,1)
  const rows=await statuses()
  if(state.fileProbe) assert.deepEqual(rows.slice(2).map(r=>r.name).sort(),[...paths].sort())
  assert.deepEqual((state.fileProbe?rows.slice(0,2):rows.slice(5)).map(r=>r.name),["from-server.bin","项目.zip"])
  peer.verify(downloads)
  console.log("7 unique completed tasks, 5 PUT, 2 GET, 0 cancellations, 10 RDPDR files")
  await shot("loopback-files")
}
