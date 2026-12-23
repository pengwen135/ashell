import assert from "node:assert/strict"
import { test } from "node:test"
import { presentationStats, nativePerf, capabilityReason, nativeReason, presentationRate } from "../rdpDiagnostics.ts"
import { frameSnapshot, readFrameMode, saveFrameMode } from "../rdpDiagnostics.ts"
import { preferenceKey } from "../rdp.ts"
import zh from "../../locales/zh-CN/rdp.ts"
import en from "../../locales/en-US/rdp.ts"

test("frame preferences isolate accounts and hosts and tolerate unavailable storage",async t=>{
  const previous=Object.getOwnPropertyDescriptor(globalThis,"localStorage")
  const data=new Map()
  Object.defineProperty(globalThis,"localStorage",{configurable:true,value:{
    getItem:key=>data.get(key),setItem:(key,value)=>data.set(key,value),
  }})
  t.after(()=>{
    if(previous)Object.defineProperty(globalThis,"localStorage",previous)
    else delete globalThis.localStorage
  })
  const host={protocol:"rdp",id:1,addr:"example.test",port:"3389",username:"alice"}
  const key=await preferenceKey(host)
  assert.equal(saveFrameMode(key,"60"),true)
  assert.equal(readFrameMode(key),"60")
  assert.equal(data.has(key),false)
  for(const change of [{username:"bob"},{id:2},{rdp_profile:{domain:"office"}}])
    assert.equal(readFrameMode(await preferenceKey({...host,...change})),"auto")
  assert.equal(saveFrameMode(key,30),false)
  data.set(key+".frame.v1","120")
  assert.equal(readFrameMode(key),"auto")
  Object.defineProperty(globalThis,"localStorage",{configurable:true,get(){throw Error("blocked")}})
  assert.equal(readFrameMode(key),"auto")
  assert.equal(saveFrameMode(key,"30"),false)
})

test("frameState admits only measured graphics fields and localized fallback codes",()=>{
  const base={mode:"auto",targetFps:42}
  for(const fallbackReason of ["sdk","server","device","adapter","transport","overlay"]){
    const state={...base,codec:"avc444",decoder:"hardware",sharedTexture:false,rttMs:0,fallbackReason}
    assert.deepEqual(frameSnapshot({...state,handle:"private"}),state)
    const key="graphicsFallback_"+fallbackReason
    assert.ok(en[key] && zh[key] && en[key]!==zh[key])
  }
  for(const change of [{mode:30},{mode:"30"},{targetFps:0},{targetFps:61},{targetFps:NaN}])
    assert.equal(frameSnapshot({...base,...change}),undefined)
  const invalid=frameSnapshot({...base,codec:"private",decoder:true,sharedTexture:1,rttMs:-1,fallbackReason:"__proto__"})
  assert.deepEqual(JSON.parse(JSON.stringify(invalid)),base)
})

test("presentation interval and per-stage P95 exclude interruptions and absent measurements",()=>{
  let time=0
  const meter=presentationStats(()=>time)
  assert.equal(meter.snapshot().timing.interval.p95Ms,undefined)
  meter.presented("native")
  for(let i=1;i<=20;i++){
    time+=i
    meter.native({queueMs:i*2,drawMs:i*3})
    meter.presented("native")
  }
  meter.interrupt()
  time+=30000
  meter.canvasDraw(5)
  meter.presented("canvas")
  const {timing,local}=meter.snapshot()
  assert.deepEqual(timing.interval,{count:20,samples:20,p95Ms:19})
  assert.equal(timing.nativeQueue.p95Ms,38)
  assert.equal(timing.nativeDraw.p95Ms,57)
  assert.equal(timing.canvasDraw.p95Ms,5)
  assert.deepEqual(local.native,{})
})

test("FPS is presentations per elapsed second, including idle windows and partial timer ticks",()=>{
  let now=1000
  const meter=presentationRate(()=>now)
  assert.equal(meter.sample(),undefined)
  meter.frame()
  now=1400
  meter.frame()
  now=1900
  assert.equal(meter.sample(),undefined)
  now=2600
  assert.equal(meter.sample(),1.3)
  now=3600
  assert.equal(meter.sample(),0)
  now=3700
  meter.frame()
  now=4900
  assert.equal(meter.sample(),0.8)
})

test("bounded local samples and optional native telemetry export only statistics",()=>{
  for(const bad of [null,undefined,[],true,{drawMs:"2",merged:NaN,queueMs:Infinity,rttMs:-1}])
    assert.deepEqual(nativePerf(bad),{})
  const stats=presentationStats()
  for(let i=0;i<1024;i++)stats.input(i)
  stats.canvas(4)
  stats.canvas(NaN)
  stats.native({queueMs:2,drawMs:0,merged:4,rttMs:9,host:"private",input:"private",clipboard:"private"})
  stats.cover("overlay")
  stats.cover("clear")
  stats.presented("native")
  stats.presented("native")
  const report=stats.snapshot(59.5)
  assert.deepEqual(report.local,{userDispatch:{count:0,samples:0,p95Ms:undefined},input:{count:1024,samples:512,p95Ms:998},canvas:{count:1,samples:1,p95Ms:4},
    moveWait:{count:0,samples:0,p95Ms:undefined},moveDispatch:{count:0,samples:0,p95Ms:undefined},
    native:{queueMs:2,drawMs:0,merged:4},fps:59.5})
  assert.deepEqual(report.remote,{rttMs:9})
  assert.deepEqual(report.visibility,{cover:"clear",lastCover:"overlay",recoveries:1,recoveredFrom:"overlay",recoveredBy:"native"})
  assert.doesNotMatch(JSON.stringify(report),/private/)
  stats.native(undefined)
  assert.deepEqual(JSON.parse(JSON.stringify(stats.snapshot())).remote,{})
})

test("reset, delayed timer, first post-sleep frame and clock discontinuity discard earlier windows",()=>{
  for(const event of ["reset","sleep","frameFirst","clock"]){
    let now=100
    const meter=presentationRate(()=>now)
    meter.frame()
    now+=1000
    assert.equal(meter.sample(),1)
    for(let i=0;i<60;i++)meter.frame()
    if(event==="reset")meter.reset()
    else {
      now=event==="clock"?0:now+9000
      assert.equal(meter.stale(),true)
    }
    if(event==="frameFirst")assert.equal(meter.frame(),undefined)
    assert.equal(meter.sample(),undefined)
    if(event!=="frameFirst")meter.frame()
    now+=1000
    assert.equal(meter.sample(),1)
  }
})

test("native fallback reasons are exact fixed keys and normal ownership changes are silent",()=>{
  const reasons={
    shared_mapping:"sharedMapping",shared_transport:"sharedTransport",shared_metadata:"sharedInvalid",
    shared_invalid:"sharedInvalid",shared_epoch:"sharedSequence",shared_base:"sharedSequence",shared_sequence:"sharedSequence",
    native_busy:"nativeBusy",device_unavailable:"nativeDevice",device_lost:"nativeLost",composition:"nativePresent",
    present:"nativePresent",cursor_present:"nativeCursorFailed",window_hidden:"nativeHidden",unix_surface:"nativePresent",
    unix_geometry:"nativeWindowFailed",unix_detach:"nativeDetached",events:"nativeWindowFailed",timeout:"nativeTimeout",
  }
  for(const [code,key] of Object.entries(reasons)){
    assert.equal(nativeReason(code),key)
    for(const locale of [en,zh])assert.ok(locale[key] && locale[key]!==code)
  }
  assert.equal(nativeReason("handover"),undefined)
  for(const bad of ["device_lost ","token-ABC","0123456789abcdef".repeat(2),"__proto__","constructor",
    "RDP_RUNTIME_UNAVAILABLE /private","C:/Users/private",null,undefined,{},["timeout"]]){
    assert.equal(nativeReason(bad),"nativeFailed")
    assert.equal(capabilityReason(bad),"unavailable")
  }
})

test("current and legacy helper messages stay actionable without forwarding backend strings",()=>{
  for(const code of ["RDP_DISABLED","forbidden: RDP_DISABLED"])assert.equal(capabilityReason(code),"serviceDisabled")
  for(const code of ["RDP_HELPER_UNAVAILABLE","RDP_HELPER_UNAVAILABLE: ashell-rdp is not installed or executable"])
    assert.equal(capabilityReason(code),"helperMissing")
  assert.equal(capabilityReason("RDP_RUNTIME_UNAVAILABLE"),"runtimeUnavailable")
  for(const key of ["runtimeUnavailable","serviceDisabled","helperMissing","renderer","lastRenderer","frameRate","lastRate",
    "socketConnecting","socketOpen","socketClosed","relayWaiting","relayReceived","relayClosed","linkScope","firstFrame",
    "picturePaused","nativePaused","pictureRecovering","pictureReady","nativeUnknown","nativeFailed"]){
    assert.ok(zh[key] && en[key])
    assert.notEqual(zh[key],en[key])
  }
  for(const locale of [en,zh]){
    assert.ok(locale.socketConnected.includes(locale.online))
    assert.ok(locale.relayConnected.includes(locale.online))
    assert.match(locale.linkScope,/0 FPS/)
  }
})

test("clipping alone is not recovery and trusted dispatch retains slow events",()=>{
  const stats=presentationStats()
  stats.cover("clipped")
  stats.presented("canvas")
  stats.cover("clear")
  stats.presented("native")
  assert.equal(stats.snapshot().visibility.recoveries,0)
  stats.cover("overlay")
  stats.cover("clipped")
  stats.presented("canvas")
  stats.presented("canvas")
  const visibility=stats.snapshot().visibility
  assert.equal(visibility.recoveries,1)
  assert.equal(visibility.recoveredFrom,"overlay")
  stats.input(50)
  stats.input(32,true)
  assert.equal(stats.snapshot().local.input.p95Ms,50)
  assert.equal(stats.snapshot().local.userDispatch.p95Ms,32)
})
