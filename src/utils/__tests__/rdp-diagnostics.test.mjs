import assert from "node:assert/strict"
import { test } from "node:test"
import { capabilityReason, nativeReason, presentationRate } from "../rdpDiagnostics.ts"
import zh from "../../locales/zh-CN/rdp.ts"
import en from "../../locales/en-US/rdp.ts"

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
