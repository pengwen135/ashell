// Real peer, real router, actual browser File objects. Only byte delivery
// is gated. Never keep HTTP headers, tickets or control tokens in the trace.
import assert from "node:assert/strict"
import {parseFrame} from "../../src/utils/rdpFrame.ts"

const size=8388731
const stops=[1,2,3].map(i=>Math.floor(size*i/4))

export function observeFiles(peer){
  const windows=new Map(), streams=[], counts={NLA:0,CONNECTED:0,EXIT:0}
  // Count raw notifications before the peer's Set deduplicates them.
  const add=peer.events.add
  peer.events.add=function(name){
    if(Object.hasOwn(counts,name)) counts[name]++
    return add.call(this,name)
  }
  let creates=0, invalid=false, released=false
  const probe={
    windows,streams,
    deferUpgrade(open){
      if(released) open()
      else probe.pendingUpgrade=open
    },
    stream(index,socket,upstream){
      streams.push({socket,hold:()=>upstream.once("data",()=>{if(!released) socket.pause()})})
      if(index===2) streams[1].hold()
    },
    release(){
      released=true
      probe.pendingUpgrade?.()
      probe.pendingUpgrade=undefined
      for(const {socket} of streams) socket.resume()
    },
    observe(msg){
      const view=windows.get(msg.sessionId)
      if(msg.method==="Network.requestWillBeSent"){
        const {method,url}=msg.params.request
        const path=new URL(url).pathname
        if(method==="POST" && path==="/api/rdp/sessions") creates++
        if(/^\/api\/rdp\/sessions\/[^/]+\/(files|transfers)(\/|$)/.test(path)){
          if(!view?.active) invalid=true
          else if(method==="GET" && path.endsWith("/transfers")) view.gets++
        }
        return
      }
      const sent=msg.method==="Network.webSocketFrameSent"
      if(!sent && msg.method!=="Network.webSocketFrameReceived") return
      const {opcode,payloadData}=msg.params.response
      if(opcode===2 && !sent && view?.preview){
        try{
          const frame=parseFrame(Uint8Array.from(Buffer.from(payloadData,"base64")).buffer,
            view.width,view.height,{epoch:0,seq:0,synced:false})
          if(!frame?.full || view.seq) invalid=true
          else view.seq=frame.seq
        }catch{ invalid=true }
        return
      }
      if(opcode!==1 || !payloadData.startsWith("{")) return
      const {type,generation,payload}=JSON.parse(payloadData)
      if(sent && type==="attach"){
        if(view || windows.size>=2) invalid=true
        windows.set(msg.sessionId,{active:windows.size===0,generation:1,gets:0,changes:[],acks:0})
        return
      }
      if(!view) return
      if(sent && generation!==view.generation) invalid=true
      if(!sent && type==="ready" && payload.preview===true){
        if(view.active || view.preview || generation!==view.generation || "controlToken" in payload ||
          ![256,320].includes(payload.width) || payload.height!==240) invalid=true
        view.width=payload.width
        view.height=payload.height
        view.preview=generation
      }
      if(sent && !view.active){
        if(type==="ack" && view.preview===generation && view.seq && payload.seq===view.seq) view.acks++
        else if(type==="reclaim" && generation===2 && !view.preview) view.reclaim=(view.reclaim??0)+1
        else invalid=true
      }
      if(!sent && type==="ownership"){
        const active=payload.active
        if(active===view.active || (active && (view.preview!==generation-1 || view.acks!==1 ||
          typeof payload.controlToken!=="string" || !payload.controlToken || payload.drive!==true)) ||
          (!active && "controlToken" in payload)) invalid=true
        view.changes.push([generation,active])
        view.active=active
        view.preview=undefined
        view.generation=generation
      }
    },
    check(){
      assert.ok(!invalid,"unexpected preview, ownership, file request or inactive input")
      assert.equal(creates,1)
      assert.equal(counts.NLA,1)
      assert.equal(counts.CONNECTED,1)
    },
    verify(state){
      probe.check()
      assert.equal(counts.EXIT,1)
      assert.equal(state.streams,2)
      assert.equal(windows.size,2)
      const [home,guest]=windows.values()
      assert.equal(home.reclaim,1)
      assert.deepEqual(home.changes,[[2,false],[3,true]])
      assert.deepEqual(guest.changes,[[2,true],[3,false]])
      assert.deepEqual(state.owners,[2,2,3,3])
      assert.deepEqual(state.resizes,[{width:320,height:240}])
      assert.equal(state.starts,7)
      assert.equal(state.puts.length,5)
      assert.equal(state.gets.length,2)
      assert.equal(state.cancels.length,0)
      const final=state.history.at(-1)
      assert.equal(final.generation,3)
      assert.equal(final.data.length,7)
      assert.equal(new Set(final.data.map(t=>t.transferId)).size,7)
      assert.ok(final.data.every(t=>t.sid===state.tasks.get(state.puts[0]).sid &&
        t.status==="completed" && t.bytesDone===t.bytesTotal &&
        (state.puts.includes(t.transferId)?t.stage==="placed":
          state.gets.includes(t.transferId) && t.stage==="sentToBrowser")))
      console.log("AT-06 one session, one NLA, two streams, two preview ACKs, exclusive control 1→2→3")
    },
  }
  return probe
}

// Retain the original File instances and their webkitRelativePath. Feed the
// production change handler two batches, irrespective of directory order.
function splitPicker(){
  const field=document.querySelector(".exchange input[webkitdirectory]")
  field.addEventListener("change",event=>{
    event.stopImmediatePropagation()
    const all=Array.from(field.files)
    const large=all.filter(f=>f.size===8388731 && f.webkitRelativePath==="项目/乙/深层/大文件.bin")
    const submit=files=>{
      Object.defineProperty(field,"files",{value:files,configurable:true})
      try{ field.dispatchEvent(new Event("change",{bubbles:true})) }
      finally{ delete field.files }
    }
    if(all.length!==4 || large.length!==1) throw Error("unexpected directory selection")
    window.submitLarge=()=>{delete window.submitLarge;submit(large)}
    submit(all.filter(f=>f!==large[0]))
  },{capture:true,once:true})
}

export async function handover({en,stage,wait,visible,click,shot,evaluate,call,state,home,select,paths,choose,complete}){
  const probe=state.fileProbe
  const bar=label=>click(".rdp-view .bar button",label)
  const files=en?"Files":"文件传输"
  const dismiss=()=>click(".rdp-view aside .dismiss")
  const refresh=()=>click(".retrieval button",en?"Refresh":"刷新")
  const targets=async()=> (await call("Target.getTargets")).targetInfos.filter(t=>t.url.includes("kind=rdp"))
  stage("AT-06 four publications")
  await evaluate("("+splitPicker.toString()+")()")
  await choose(en?"Choose folder":"选择文件夹","项目")
  await complete(4)
  assert.equal(state.puts.length,4)
  assert.deepEqual([...state.tasks.values()].map(t=>t.placedPath).sort(),paths.slice(0,4).sort())
  const sid=state.tasks.get(state.puts[0]).sid
  assert.ok(sid)
  const gate=state.nextUpload={size,stops}
  let last=0
  async function checkpoint(target,generation,done){
    stage("AT-06 running generation "+generation+" at "+done)
    await wait(()=>gate.paused===done,"partial PUT "+done,12000)
    const view=probe.windows.get(target)
    assert.ok(view.active)
    const first=state.history.length, gets=view.gets
    await refresh()
    const {data}=await wait(()=>view.gets>gets && state.history.slice(first).find(h=>h.generation===generation &&
      h.data.some(t=>t.transferId===gate.id && t.status==="running" && t.bytesDone===done)),
      "fresh Rust task snapshot "+done,10000)
    assert.equal(data.length,5)
    assert.equal(new Set(data.map(t=>t.transferId)).size,5)
    assert.ok(data.every(t=>t.sid===sid && t.direction==="upload" && state.puts.includes(t.transferId)))
    const task=data.find(t=>t.transferId===gate.id)
    assert.ok(task && task.stage==="upload" && task.status==="running" &&
      task.bytesTotal===size && task.bytesDone===done && !task.placedPath && !task.errorCode)
    assert.equal(data.filter(t=>t.stage==="placed" && t.status==="completed").length,4)
    assert.deepEqual(data.filter(t=>t!==task).map(t=>t.placedPath).sort(),paths.slice(0,4).sort())
    assert.equal(state.starts,5)
    assert.equal(state.puts.length,5)
    assert.equal(state.puts[4],gate.id)
    assert.equal(state.cancels.length,0)
    assert.ok(!gate.status && done>=last && done<size)
    last=done
    // The initiating window reports XHR progress, not Rust's received count.
    // Recovered rows use the exact GET count and have no local File source.
    const label=generation===1?(en?"Uploading to exchange":"正在上传到交换区"):(en?"Transferring":"传输中")
    await wait(()=>evaluate(`(()=>{
      const rows=[...document.querySelectorAll(".exchange > section")]
      const bars=rows.flatMap(r=>[...r.querySelectorAll("progress")])
      if(rows.length!==5 || bars.length!==1) return false
      const names=rows.filter(r=>!r.querySelector("progress")).map(r=>r.querySelector("bdi")?.textContent)
      const expected=${JSON.stringify(paths.slice(0,4).sort())}
      if(names.sort().some((name,i)=>name!==expected[i])) return false
      const p=bars[0], row=p.closest("section")
      if(p.max!==${size} || !row.querySelector("[role=status]").innerText.includes(${JSON.stringify(label)})) return false
      if(${generation===1} ? row.querySelector("bdi")?.innerText!==${JSON.stringify(paths[4])} :
        p.value!==${done} || !row.innerText.includes("${done} / ${size} B")) return false
      p.scrollIntoView({block:"center"})
      const r=p.getBoundingClientRect()
      return r.width>0 && document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)===p
    })()`),"visible running upload")
    probe.check()
    await shot("files-running-"+generation+"-"+done)
    console.log("AT-06 Rust GET and running UI",generation,done,"of",size)
  }

  async function activate(target,old,generation){
    const next=probe.windows
    const socket=probe.streams[target===home?0:1].socket
    await wait(()=>socket.isPaused() && next.get(target)?.acks===1,"held preview ACK")
    const preview=next.get(target)
    assert.ok(preview.preview===generation-1 && !preview.active && next.get(old).active)
    const {result}=await call("Runtime.evaluate",{expression:`(()=>{
      const root=document.querySelector(".rdp-view")
      return !!root.querySelector(".bar [role=status]") && !!root.querySelector(".picture canvas") &&
        !root.querySelector(".exchange") && ![...root.querySelectorAll(".bar button")].some(b=>!b.disabled)
    })()`},target)
    assert.equal(result.value,true)
    probe.check()
    socket.resume()
    await wait(()=>preview.generation===generation && next.get(old).generation===generation,
      "both ownership events "+generation,12000)
    assert.ok(preview.active && !next.get(old).active)
    probe.check()
  }

  try{
    await evaluate("window.submitLarge()")
    await checkpoint(home,1,stops[0])
    await dismiss()
    stage("AT-06 move during PUT")
    await bar(en?"Move to window":"移到独立窗口")
    const popup=await wait(async()=> (await targets())[0],"file popup")
    assert.equal((await targets()).length,1)
    const guest=(await call("Target.attachToTarget",{targetId:popup.targetId,flatten:true})).sessionId
    await call("Network.enable",{maxPostDataSize:0},guest)
    await wait(()=>probe.pendingUpgrade,"guest upgrade")
    const guard=await call("Runtime.evaluate",{expression:`(()=>{
      Object.defineProperty(navigator,"clipboard",{value:undefined})
      document.execCommand=()=>false
      return navigator.clipboard===undefined && Object.hasOwn(document,"execCommand")
    })()`},guest)
    assert.equal(guard.result.value,true)
    probe.pendingUpgrade()
    probe.pendingUpgrade=undefined
    await wait(()=>probe.streams.length===2,"two real streams")
    await activate(guest,home,2)
    await wait(()=>evaluate("!document.querySelector('.rdp-view .exchange') && !document.querySelector('.rdp-view .picture').getClientRects().length"),"home retired")
    await select(guest)
    await visible(".rdp-view .tools",en?"Connected":"已连接")
    await bar(files)
    await checkpoint(guest,2,stops[0])
    gate.resume()
    await checkpoint(guest,2,stops[1])
    await dismiss()
    stage("AT-06 explicit home reclaim during PUT")
    await select(home)
    probe.streams[0].hold()
    await bar(en?"Return to tab":"收回到标签页")
    await activate(home,guest,3)
    await wait(async()=>!(await targets()).length,"retired guest closed")
    await visible(".rdp-view .tools",en?"Connected":"已连接")
    await bar(files)
    await checkpoint(home,3,stops[1])
    gate.resume()
    await checkpoint(home,3,stops[2])
    gate.resume()
    await wait(()=>gate.status===200,"original PUT completed",15000)
    await refresh()
    await complete(5)
    const snapshots=state.history.flatMap(h=>h.data.filter(t=>t.transferId===gate.id))
    let previous=0
    for(const t of snapshots){
      assert.ok(t.sid===sid && t.bytesTotal===size && t.direction==="upload" &&
        ["queued","running","completed"].includes(t.status) &&
        Number.isSafeInteger(t.bytesDone) && t.bytesDone>=previous && t.bytesDone<=size)
      previous=t.bytesDone
    }
    const final=snapshots.at(-1)
    assert.ok(final.status==="completed" && final.stage==="placed" && final.bytesDone===size &&
      final.placedPath===paths[4])
  }finally{
    if(state.nextUpload===gate) state.nextUpload=undefined
    gate.released=true
    gate.resume?.()
    probe.release()
  }
}
