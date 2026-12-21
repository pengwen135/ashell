// Real two-window WSS only. The proxy holds client bytes, never server output.
import assert from "node:assert/strict"
import {parseFrame} from "../../src/utils/rdpFrame.ts"
import {trace,rgba,composite} from "./cursor-ui.mjs"

const events=(session,type,start=0)=>trace.slice(start).filter(e=>e.session===session && e.type===type)
const last=(session,type)=>events(session,type).at(-1)
const traffic=()=>trace.filter(e=>["frame","ack","refresh"].includes(e.type)).length

// Check order separately on each CDP target. Delivery between targets is asynchronous.
function audit(session,label){
  const stream=trace.filter(e=>e.session===session)
  assert.equal(new Set(stream.map(e=>e.socket)).size,1)
  assert.equal(events(session,"attach").length,1)
  assert.equal(stream[0].type,"attach")
  let cursor={epoch:0,seq:0,synced:false}, pending=0, preview=false
  let active=label==="home",generation=1
  for(const e of stream){
    if(e.type==="preview"){
      assert.ok(!active && !preview && e.generation===generation)
      preview=true
    }
    if(e.type==="ownership"){
      assert.equal(e.generation,++generation)
      assert.equal(e.active,!active)
      if(e.active) assert.ok(preview && cursor.synced && !pending)
      active=e.active
      preview=false
    }
    if(e.type==="refresh"){
      assert.ok(active && !pending)
      cursor.synced=false
    }
    if(e.type==="mouse") assert.ok(active && !preview && e.generation===generation)
    if(e.type==="frame"){
      assert.ok(!pending && (preview || active))
      const frame=parseFrame(e.data,256,240,cursor)
      assert.ok(frame)
      if(frame.full) assert.ok(frame.epoch>cursor.epoch)
      cursor={epoch:frame.epoch,seq:frame.seq,synced:false}
      pending=frame.seq
      console.log(label,"frame",frame.epoch,frame.seq,frame.full?"full":"delta",preview?"preview":"owner")
    }
    if(e.type==="ack"){
      assert.ok(pending && pending===e.seq && e.generation===generation)
      cursor.synced=true
      pending=0
    }
    if(e.type==="cursor"){
      assert.ok(active && !preview && cursor.synced && !e.sent)
      assert.equal(e.version,1)
      assert.equal(e.generation,generation)
      assert.equal(e.payload.epoch,cursor.epoch)
    }
  }
  assert.equal(pending,0)
  console.log(label,"frames/ACKs",events(session,"frame").length,events(session,"ack").length)
}

export async function desktop({peer,wait,shot,evaluate,call,state,sleep,bar,en,stage,observed,home,select,click,find}){
  const image=rgba(), hint={x:171,y:93}, local={x:51,y:62}
  let epoch=1, generation=1, owner=home
  const snapshot=(shape,position)=>({epoch,shape,position})
  const box=async()=>evaluate(find(".picture")+".getBoundingClientRect().toJSON()")
  async function picture(name,point,kind="rgba",move=true){
    const {x,y,width,height}=await box()
    assert.deepEqual([width,height],[256,240])
    const index=trace.length
    if(move){
      await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:x+point.x+.5,y:y+point.y+.5})
      await wait(()=>events(owner,"mouse",index).some(e=>e.x===point.x && e.y===point.y),"local mouse WSS")
    }
    await wait(()=>evaluate(`(()=>{
      const p=${find(".picture")}, c=p.querySelector(".remote-cursor")
      return (getComputedStyle(p).cursor==="none")===${kind!=="default"} &&
        !!c?.getClientRects().length===${kind==="rgba"}
    })()`),"overlay "+name)
    composite(await shot(name),x,y,point,kind==="rgba",name)
    console.log("Verified",name,kind,point,"61440 pixels")
  }
  async function signal(name,shape,position){
    stage(name)
    const index=trace.length, count=traffic()
    peer.trigger(name)
    await observed("cursor-"+name)
    await wait(()=>events(owner,"cursor",index).length,"owner cursor "+name)
    await sleep(150)
    const updates=trace.slice(index).filter(e=>e.type==="cursor")
    assert.equal(updates.length,1)
    assert.equal(updates[0].session,owner)
    assert.deepEqual(updates[0].payload,snapshot(shape,position))
    assert.equal(traffic(),count)
    console.log(name,"owner generation",generation,"cursor-only frames/ACKs 0/0")
  }
  function batch(session,start){
    const frames=events(session,"frame",start)
    assert.equal(frames.length,1)
    const frame=parseFrame(frames[0].data,256,240,{epoch:0,seq:0,synced:false})
    assert.ok(frame.full && frame.epoch===epoch)
    assert.deepEqual(events(session,"ack",start).map(e=>e.seq),[frame.seq])
    return frame.seq
  }
  async function transfer(target,start,socket,position){
    await wait(()=>events(target,"ack",start).length && events(owner,"ack",start).length,"both full ACKs")
    ++epoch
    assert.equal(batch(target,start),batch(owner,start))
    assert.equal(events(target,"preview",start).length,1)
    await wait(()=>last(owner,"cursor")?.payload.epoch===epoch,"owner replay")
    assert.deepEqual(last(owner,"cursor").payload,snapshot(image,position))
    if(!position) await signal("position",image,hint)
    await sleep(250)
    assert.ok(socket.isPaused())
    const preview=await call("Runtime.evaluate",{expression:`(()=>{
      const p=document.querySelector(".picture")
      return !!p?.querySelector("canvas:not(.remote-cursor)") && !p.querySelector(".remote-cursor") &&
        !p.hasAttribute("data-remote-pointer") && !!document.querySelector(".rdp-view .bar [role=status]")
    })()`},target)
    assert.equal(preview.result.value,true)
    assert.equal(events(target,"cursor",start).length,0)
    assert.equal(events(target,"ownership",start).length,0)
    console.log("Preview epoch",epoch,"no WSS cursor or Vue overlay before activation")
    socket.resume()
    ++generation
    await wait(()=>last(target,"ownership")?.generation===generation &&
      last(owner,"ownership")?.generation===generation && events(target,"cursor",start).length,"ownership + replay")
    assert.equal(last(owner,"ownership").active,false)
    assert.equal(last(target,"ownership").active,true)
    assert.deepEqual(events(target,"cursor",start).map(e=>e.payload),[snapshot(image,hint)])
    owner=target
    console.log("Activated",generation,"latest RGBA hotspot 3,5 + position 171,93")
  }

  await sleep(350)
  const initial=events(home,"frame").length
  assert.ok(initial>0 && initial===events(home,"ack").length)
  await signal("new",image,null)
  await picture("home-new",local)
  stage("move")
  const out=trace.length
  await bar(en?"Move to window":"移到独立窗口")
  const popup=await wait(async()=>(await call("Target.getTargets")).targetInfos.find(t=>t.url.includes("kind=rdp")),"popup")
  const guest=(await call("Target.attachToTarget",{targetId:popup.targetId,flatten:true})).sessionId
  await call("Network.enable",{maxPostDataSize:0},guest)
  await wait(()=>state.openGuest,"second upgrade")
  state.openGuest()
  await wait(()=>state.guestSocket,"preview gate")
  await transfer(guest,out,state.guestSocket,null)
  await wait(()=>evaluate("![...document.querySelectorAll('.picture')].some(p=>p.getClientRects().length || p.hasAttribute('data-remote-pointer'))"),"retired home")
  await select(guest)
  await picture("guest-active",local)
  await signal("hidden",{kind:"hidden"},hint)
  await picture("guest-hidden",local,"hidden",false)
  await signal("default",{kind:"default"},hint)
  await picture("guest-default",local,"default",false)
  await signal("cached",image,hint)
  await picture("guest-hint",hint,"rgba",false)
  await picture("guest-move",{x:67,y:81})
  const retired=await call("Runtime.evaluate",{expression:
    '!document.querySelector(".picture .remote-cursor, .picture[data-remote-pointer]")'},home)
  assert.equal(retired.result.value,true)
  stage("return")
  const back=trace.length
  state.homeSocket.pause()
  await bar(en?"Return to tab":"收回到标签页")
  await transfer(home,back,state.homeSocket,hint)
  await select(home)
  await wait(async()=>!(await call("Target.getTargets")).targetInfos.some(t=>t.targetId===popup.targetId),"guest closed")
  await picture("home-return",local)
  stage("tab-refresh")
  const refresh=trace.length
  await click(".tab-item.active","",0,"right")
  await click(".n-dropdown-option",en?"Duplicate connection":"复制连接")
  await wait(()=>evaluate("!!("+find(".rdp-view form")+")"),"inactive home")
  await click(".tab-item","UI-RDP")
  ++epoch
  await wait(()=>events(home,"cursor",refresh).some(e=>e.payload.epoch===epoch && e.payload.shape.kind==="rgba"),"refresh replay")
  batch(home,refresh)
  assert.deepEqual(last(home,"cursor").payload,snapshot(image,hint))
  await picture("home-refresh",{x:87,y:109})
  stage("disconnect")
  await sleep(350)
  state.confirm=true
  await bar(en?"Disconnect":"断开")
  await wait(()=>state.closed===1,"disconnect")
  await observed("EXIT")
  assert.equal((await peer.done)[0],0)
  assert.ok(!peer.events.has("FAILED"))
  assert.equal(state.streams,2)
  assert.equal(state.certs.length,1)
  assert.equal(state.decisions.length,1)
  audit(home,"home")
  audit(guest,"guest")
  assert.ok(trace.every(e=>e.session===home || e.session===guest))
  assert.notEqual(home,guest)
  assert.equal(events(home,"ownership").length,2)
  assert.equal(events(guest,"ownership").length,2)
  assert.equal(events(home,"refresh").length,1)
  assert.equal(events(guest,"refresh").length,0)
  assert.equal(events(home,"frame").length,initial+3)
  assert.equal(events(guest,"frame").length,2)
  console.log("PASS single NLA, two WSS, generations 1/2/3, epochs 1/2/3/4, no extra frames or ACKs")
}
