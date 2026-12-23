import assert from "node:assert/strict"
import { test } from "node:test"
import { readFileSync } from "node:fs"
import { stripTypeScriptTypes } from "node:module"
import * as diagnosticsHelpers from "../rdpDiagnostics.ts"
import * as protocol from "../rdp.ts"
import * as channels from "../rdpChannels.ts"
import * as fileClipboard from "../rdpFileClipboard.ts"
import * as mapping from "../rdpDirectoryMapping.ts"
import zh from "../../locales/zh-CN/rdp.ts"
import en from "../../locales/en-US/rdp.ts"
import { createRdpIme } from "../rdpIme.ts"
import { computed, reactive, ref as vueRef, shallowRef, watch } from "vue"

const script = readFileSync(new URL("../../components/RdpView.vue", import.meta.url), "utf8")
  .split("</script>")[0].split('<script setup lang="ts">')[1].replace(/^import .*$/gm,"")
const code = stripTypeScriptTypes(script)
const size = { width:1280, height:720 }
const grant = { active:true, controlToken:"new", drive:true, textClipboard:true }
const ready = { ...size, preview:true }

const rendezvousId="d2fdfc01-788a-4633-88e5-91c460acf567"
const search="?newwin=1&kind=rdp&rendezvous="+rendezvousId
function setup(standalone = false, handover = true, clipboardDirections, desktop=false, clipboard, options={}) {
  const calls = [], sockets = [], messages = []
  const initial = { hostId:1, active:true, selected:true, visible:true, standalone, restored:options.restored }
  const props = clipboard ? reactive(initial) : initial
  const events = new EventTarget()
  const doc = Object.assign(new EventTarget(), {hidden:false,hasFocus:()=>true,execCommand:()=>false})
  const ref = value => ({value})
  const port = { postMessage(data) { messages.push(data) }, close() { this.closed = true } }
  let target, mounted, unmount, open
  class Socket {
    static OPEN = 1
    readyState = 1
    sent = []
    constructor(url) { assert.equal(url,"wss://app/api/rdp/stream"); sockets.push(this) }
    send(data) { this.sent.push(JSON.parse(data)) }
    close() { this.readyState = 3 }
    event(type,payload,generation = 1) {
      this.onmessage({data:protocol.rdpEnvelope("sid",this.sent[0].viewId,1,type,payload,generation)})
    }
  }
  const bindings = {
    ...diagnosticsHelpers,...protocol,...channels, defineProps:()=>props,defineEmits:()=>()=>{},useI18n:()=>({t:k=>k}),
    ...fileClipboard,
    readDisplay:()=>options.display,
    readFrameMode:()=>options.frames?.mode ?? "auto",
    saveFrameMode:(key,mode)=>{options.frames?.writes.push({key,mode});return true},
    saveDisplay:(_key,_profile,value)=>{options.writes?.push(value);return true},
    desktopPreferences:()=>options.desktop ?? {automatic:protocol.sharingDefaults(false),audible:100,muted:false,decided:false},
    saveDesktopPreference:(_,field,value)=>{
      if(!options.desktop)return false
      if(field==="audio")Object.assign(options.desktop,value)
      else Object.assign(options.desktop,{automatic:value,decided:true})
      return true
    },
    clipboardActivity:(binding,action,current)=>fileClipboard.clipboardActivity(binding,action,current,
      {invoke(command,args){return clipboard?.activity?.(command,args) ?? true}}),
    clipboardBoundary:(binding,action,current)=>fileClipboard.clipboardBoundary(binding,action,current,
      clipboard?.boundary ?? {invoke(){throw Error("No native calls in this fixture")}}),
    readPreferences:()=>options.preferences ?? protocol.sharingDefaults(false),
    savePreferences:(_,changes)=>{options.saved?.push(changes);return true},
    ...mapping,
    createDirectoryMapping:render=>mapping.createDirectoryMapping(render,clipboard?.mapping ??
      (async()=>{throw Error("No native calls in this fixture")})),
    createFileClipboard:(access,render)=>fileClipboard.createFileClipboard(access,render,
      clipboard?.files ?? {invoke(){throw Error("No native calls in this fixture")}}),
    useHostStore:()=>({}),ref,shallowRef:ref,computed:f=>({ get value(){ return f() } }),
    watch(){},onMounted(fn){ mounted=fn },onBeforeUnmount(fn){ unmount=fn },defineExpose(){},
    window:{ confirm:()=>true,close:()=>calls.push("window.close"),setTimeout:options.setTimeout ?? (()=>0),setInterval:()=>0,
      addEventListener:events.addEventListener.bind(events),removeEventListener:events.removeEventListener.bind(events) },
    document:doc, navigator:{clipboard:undefined},nextTick:fn=>fn?Promise.resolve().then(fn):Promise.resolve(),takeOsDrop:event=>event.paths,
    pasteText:()=>clipboard?.read() ?? Promise.reject(Error("disabled")),
    copyText:value=>clipboard?.write(value) ?? Promise.reject(Error("disabled")),
    isWeb:!desktop,location:{protocol:"https:",search},WebSocket:Socket,
    rdpRendezvous:new Function(pairingCode)().rdpRendezvous,
    getHost:async()=>({id:1,protocol:"rdp",name:"test",addr:"example.test",port:"3389",username:"user",rdp_profile:{dynamic_resolution:false},...options.host}),streamUrl:async()=>"wss://app/api/rdp/stream",
    openRdpWindow(_,approve,failed,desktopDirect){open={approve,failed,desktopDirect}; return ()=>{}},
    pairRdpWindow:async (id,desktopDirect)=>{target=id; port.desktopDirect=desktopDirect; return port},
    rdp:{
      capabilities:async()=>({available:true,renderers:["canvas2d"],fileTransfer:true,handover,clipboardDirections}),
      create:async body=>{options.creates?.push(body);calls.push(body.sharing,"login");return {sid:"sid",controlToken:"old",ticket:"first"}},
      close:async c=>{calls.push(["delete",c]);return {closed:true}},
      ticket:async (c,id,generation,purpose)=>{
        calls.push(["ticket",c.controlToken,id,generation,purpose])
        return {ticket:"once",expiresIn:15,generation}
      },
    },
  }
  if (options.now) bindings.performance={now:options.now}
  if (clipboard) Object.assign(bindings, {
    ref:vueRef, shallowRef, computed, watch, useHostStore:()=>options.store ?? ({findHost:()=>undefined}),
  })
  const view = new Function(...Object.keys(bindings),code+
    ";const directory={mappingCaps,mappingMode,mappingStage,chooseMapping,resetMapping,boundMode,mappingPeer,mappingRevoker,mappingController,mappingBound,mappingHint};"+
    "const audioControls={endRemoteCopy,remoteMenu,relayIme,changeRelayIme,pictureDrag,pictureDragging,root,toolbarPointer,holdExit,hideExitSoon,fullscreen,fullscreenChange,freezeSize,canTransfer,transferWindow,changeScale,actionsEnabled,floatingTools,copyPrompt,frameMode,frameState,pendingMode,changeFrameMode,canPace,original,viewportChanged,audioSupported,audioAvailable,audioEnabled,audioWaiting,volume,setVolume,toggleMute,pinHint,automaticChoice,pictureBoundary,deferPaste,automaticKeys,chooseTool,toolRail,toolsTarget,quickAction,canAct,milliseconds};"+
    ";return {audioControls,toolbar,toolbarKey,full,revealed,panel,copyOffer,manualPaste,confirmCopy,beginCopy,pasteGesture,changeOptions,needPassword,password,canResume,reopen,canClose,reconnectSharing,link,size,directory,nativeCopyConfirmation,fileStageLabel,fileAction,fileState,fileGrants,filePeer,fileAllowed,fileCanOperate,fileSupportV1,hasFileClip,fileClipHint,sharingState,drop,nativeDrop,fileRevoker,reconnect,clip,toggle,notice,sendText,caps,profile,remote,resizeEnabled,rdp,detail,canRemember,filesRevision,pathAccess,driveStatus,driveBlocked,revokeText,inbound,outbound,login,decision,move,screen,files,control,preview,send,onSynced,phase,moved,interactive,requestReturn,drive,toRemote,fromRemote,pairing,resume,disconnect,pagehide}")(...Object.values(bindings))
  view.screen.value = {
    pasteFocused:()=>true,focusInput(){},release(){},snapshot(){},reset(...args){calls.push(["reset",...args])},
    bindNative:async()=>calls.push("detach"),activate:()=>calls.push("activate"),detachNative:async()=>{},
    accept:()=>calls.push("draw"),
  }
  return {
    ...view, ...view.directory, ...view.audioControls, calls, sockets, port, messages, props, mounted, unmount, events, doc, win:bindings.window,
    confirm(fn){bindings.window.confirm=fn},
    get ws(){return sockets.at(-1)},get target(){return target},get open(){return open},
    async start(receive=false){
      await mounted()
      view.fromRemote.value=receive
      view.drive.value = view.toRemote.value = true
      await view.login()
      this.ws.onopen()
      this.ws.event("ready",options.ready ?? size)
      view.onSynced(true)
    },
    ack(seq=1){ view.send("ack",{seq});view.onSynced(true) },
  }
}

async function displaySession(display,dynamic=true) {
  const writes=[], creates=[], timers=[], restores=[], calibrations=[]
  const ui=setup(false,true,true,false,{},{
    writes,creates,display,host:{rdp_profile:{...protocol.defaultProfile(),dynamic_resolution:dynamic}},
    ready:display ? {width:display.width,height:display.height} : size,
    setTimeout(fn,ms){if(ms===650) timers.push(fn);if(ms===450) restores.push(fn);return 0},
  })
  Object.assign(ui.win,{innerWidth:1500,innerHeight:900})
  ui.screen.value.calibrate=(w,h)=>calibrations.push([w,h])
  await ui.start()
  ui.ws.event("capabilities",{dynamicResolution:true})
  ui.viewportChanged(1400,800)
  return {...ui,writes,creates,calibrations,settle(){for(const fn of timers.splice(0)) fn()},
    restore(){restores.at(-1)()},
    resize(width){ui.win.innerWidth=width;ui.events.dispatchEvent(new Event("resize"))}}
}

test("a stable first frame supplies the next connection's create size",async()=>{
  const first=await displaySession()
  first.settle()
  assert.deepEqual(first.writes,[{...size,scale:"fit"}])
  first.unmount()
  const next=await displaySession(first.writes[0])
  assert.equal(next.creates[0].width,size.width)
  assert.equal(next.creates[0].height,size.height)
  assert.equal(next.resizeEnabled.value,false)
  next.unmount()
})

test("the first create restores display then stable layout unlocks calibration and later window resizing",async()=>{
  const display={width:1600,height:900,scale:"original"}
  const ui=await displaySession(display)
  assert.equal(ui.creates[0].width,1600)
  assert.equal(ui.creates[0].height,900)
  assert.equal(ui.original.value,true)
  ui.resize(1510)
  ui.viewportChanged(1300,700)
  ui.resize(1510)
  ui.send("resize",size)
  assert.equal(ui.resizeEnabled.value,false)
  assert.equal(ui.ws.sent.some(m=>m.type==="resize"),false)
  ui.settle()
  assert.equal(ui.resizeEnabled.value,true)
  assert.deepEqual(ui.calibrations,[[1300,700]])
  assert.deepEqual(ui.writes,[])
  ui.resize(1700)
  assert.equal(ui.resizeEnabled.value,true)
  const target={width:1550,height:820}
  ui.viewportChanged(target.width,target.height)
  ui.send("resize",target)
  ui.settle()
  ui.ws.event("resize",target)
  ui.settle()
  assert.deepEqual(ui.writes,[])
  ui.onSynced(true)
  ui.settle()
  assert.deepEqual(ui.writes,[{...target,scale:"original"}])
  assert.deepEqual(ui.calibrations,[[1300,700]])
  ui.original.value=false
  ui.settle()
  assert.deepEqual(ui.writes.at(-1),{...target,scale:"fit"})
  ui.unmount()
})

test("pinned hosts allow calibration and window drag without replacing usual display memory",async()=>{
  const app=readFileSync(new URL("../../App.vue",import.meta.url),"utf8")
  assert.match(app,/:pinned-layout="hostsOpen && rdpHostsPinned"/)
  assert.match(app,/:temporary-layout="[^"]*\(hostsOpen && !rdpHostsPinned\)/)
  const ui=await displaySession({width:1600,height:900,scale:"fit"})
  ui.props.pinnedLayout=true
  ui.viewportChanged(1040,680)
  ui.settle()
  assert.deepEqual(ui.calibrations,[[1040,680]])
  assert.equal(ui.resizeEnabled.value,true)
  for(const width of [1040,1160]){
    if(width===1160){
      ui.resize(1620)
      ui.viewportChanged(width,680)
    }
    const target={width,height:680}
    ui.send("resize",target)
    ui.ws.event("resize",target)
    ui.onSynced(true)
    ui.settle()
  }
  ui.props.temporaryLayout=true
  ui.send("resize",{width:700,height:680})
  ui.props.temporaryLayout=false
  ui.settle()
  assert.deepEqual(ui.ws.sent.filter(m=>m.type==="resize").map(m=>m.payload.width),[1040,1160])
  assert.deepEqual(ui.calibrations,[[1040,680]])
  assert.deepEqual(ui.writes,[])
  ui.unmount()
})

test("first regular layout calibrates once after DPI and temporary layout changes, fixed mode stays fixed",async()=>{
  const display={width:1600,height:900,scale:"fit"}
  for(const field of ["temporaryLayout","obstructed","panel","full","pairing"]){
    const ui=await displaySession(display)
    ui.win.devicePixelRatio=1.5
    ui.settle()
    assert.deepEqual(ui.calibrations,[])
    const change=value=>{
      if(field==="panel")ui.panel.value=value?"display":""
      else if(field in ui)ui[field].value=value
      else ui.props[field]=value
    }
    change(true)
    ui.viewportChanged(800,600)
    ui.settle()
    assert.deepEqual(ui.calibrations,[],field)
    change(false)
    ui.viewportChanged(1420,810)
    ui.settle()
    assert.deepEqual(ui.calibrations,[[1420,810]],field)
    assert.deepEqual(ui.writes,[])
    ui.send("resize",{width:1420,height:810})
    ui.ws.event("resize",{width:1420,height:810})
    ui.onSynced(true)
    ui.settle()
    assert.deepEqual(ui.writes,[{width:1420,height:810,scale:"fit"}])
    assert.deepEqual(ui.calibrations,[[1420,810]])
    ui.unmount()
  }
  const fixed=await displaySession(display,false)
  fixed.settle()
  fixed.resize(1900)
  fixed.settle()
  assert.deepEqual(fixed.calibrations,[])
  assert.equal(fixed.resizeEnabled.value,false)
  assert.deepEqual(fixed.writes,[])
  fixed.unmount()
})

test("first calibration canceled before dispatch waits for a new regular layout",async()=>{
  const ui=await displaySession({width:1600,height:900,scale:"fit"})
  ui.settle()
  assert.deepEqual(ui.calibrations,[[1400,800]])
  ui.panel.value="display"
  ui.viewportChanged(780,600)
  ui.settle()
  assert.deepEqual(ui.calibrations,[[1400,800]])
  ui.panel.value=""
  ui.viewportChanged(1500,830)
  ui.settle()
  assert.deepEqual(ui.calibrations,[[1400,800],[1500,830]])
  assert.deepEqual(ui.writes,[])
  ui.unmount()
})

test("temporary layouts, invalidation and teardown discard pending display writes",async()=>{
  const destroy=ui=>ui.unmount()
  for(const interrupt of [
    ui=>{ui.props.temporaryLayout=true;ui.props.temporaryLayout=false},
    ui=>{ui.panel.value="display";ui.panel.value=""},
    ui=>{ui.full.value=true;ui.full.value=false},
    ui=>{ui.props.visible=false;ui.props.visible=true},
    ui=>{ui.pairing.value=true;ui.pairing.value=false},
    ui=>{ui.doc.hasFocus=()=>false;ui.events.dispatchEvent(new Event("blur"))},
    ui=>ui.resize(0),ui=>ui.onSynced(false),ui=>ui.pagehide(),destroy,
  ]){
    const ui=await displaySession()
    interrupt(ui)
    ui.settle()
    assert.deepEqual(ui.writes,[])
    if(interrupt!==destroy) ui.unmount()
  }
})

async function clipPanel(directional=true,receive=false) {
  const reads=[], writes=[]
  const pending=list=>{
    const operation=Promise.withResolvers()
    list.push(operation)
    return operation.promise
  }
  const ui=setup(false,true,directional,false,{read:()=>pending(reads),write:()=>pending(writes)})
  await ui.start(receive)
  ui.toggle("clipboard")
  return {...ui,reads,writes}
}

test("only the newest explicit clipboard read may fill the edit field, including legacy home",async()=>{
  for(const directional of [true,false]){
    const ui=await clipPanel(directional)
    const first=ui.clip(true), second=ui.clip(true), last=ui.clip(true)
    ui.reads[0].resolve("older")
    await first
    assert.equal(ui.outbound.value,"")
    ui.reads[2].resolve("latest")
    await last
    ui.reads[1].reject(Error("private"))
    await second
    assert.equal(ui.outbound.value,"latest")
    assert.equal(ui.notice.value,"")
    assert.equal(ui.ws.sent.length,1)
    const late=ui.clip(true)
    ui.sendText()
    ui.sendText()
    ui.reads.at(-1).resolve("discard")
    await late
    assert.equal(ui.outbound.value,"")
    assert.deepEqual(ui.ws.sent.slice(1).map(m=>[m.type,m.payload]),[["clipboard",{text:"latest"}]])
    ui.unmount()
  }
})

test("clipboard read and rejection expire even if panel or authority is restored in one tick",async()=>{
  for(const change of [
    ui=>{ui.outbound.value="edit";ui.outbound.value=""}, ui=>{ui.outbound.value="manual"},
    ui=>{ui.toggle("");ui.toggle("clipboard")},ui=>{ui.toggle("display");ui.toggle("clipboard")},
    ui=>{ui.props.active=false;ui.props.active=true},ui=>{ui.props.visible=false;ui.props.visible=true},
    ui=>{ui.props.obstructed=true;ui.props.obstructed=false},
    ui=>{ui.onSynced(false);ui.onSynced(true)},ui=>ui.events.dispatchEvent(new Event("blur")),
    ui=>ui.doc.dispatchEvent(new Event("visibilitychange")),ui=>ui.pagehide(),
    ui=>{ui.ws.event("capabilities",{textClipboard:false});ui.ws.event("capabilities",{textClipboard:true})},
    ui=>{ui.move();ui.ws.event("handoverFailed",{})},
    ui=>ui.ws.event("ownership",{active:false},2),
    ui=>ui.ws.onclose(),ui=>ui.disconnect(),ui=>{ui.doc.hasFocus=()=>false},
    async ui=>{
      ui.rdp.share=async(_,request)=>({...request,requiresReconnect:false,disconnected:false})
      await ui.revokeText("to")
    },
  ]) for(const reject of [false,true]){
    const ui=await clipPanel()
    const read=ui.clip(true)
    await change(ui)
    const before=[ui.outbound.value,ui.notice.value]
    if(reject) ui.reads[0].reject(Error("private"))
    else ui.reads[0].resolve("expired")
    await read
    assert.deepEqual([ui.outbound.value,ui.notice.value],before)
    assert.ok(!ui.ws.sent.some(m=>m.type==="clipboard"))
    ui.unmount()
  }
})

test("manual text remains available after permission denial and inactive views cannot copy or send",async()=>{
  const ui=await clipPanel(true,true)
  ui.outbound.value="manual"
  ui.ws.event("clipboard",{text:"received"})
  ui.props.active=false
  await ui.clip(true)
  await ui.clip(false)
  ui.sendText()
  assert.deepEqual([ui.reads.length,ui.writes.length,ui.ws.sent.length],[0,0,1])
  ui.props.active=true
  for(const read of [true,false]){
    ui.notice.value=""
    const result=ui.clip(read)
    const operations=read?ui.reads:ui.writes
    operations.at(-1).reject(Error("private"))
    await result
    assert.equal(ui.notice.value,"rdp.manual")
    assert.deepEqual([ui.outbound.value,ui.inbound.value],["manual","received"])
  }
  const stale=ui.clip(false)
  ui.toggle("")
  ui.notice.value="other"
  ui.writes.at(-1).reject(Error("private"))
  await stale
  assert.equal(ui.notice.value,"other")
  assert.equal(ui.ws.sent.length,1)
  ui.disconnect()
  assert.deepEqual([ui.outbound.value,ui.inbound.value],["",""])
  ui.unmount()
})

test("partial legacy capabilities, release and resume cannot grant local permissions", async () => {
  const ui=setup()
  await ui.start()
  ui.caps.value.dynamicResolution=true
  ui.profile.value.dynamic_resolution=true
  const resize=()=>ui.send("resize",size)
  resize()
  ui.ws.event("capabilities",{dynamicResolution:false,dynamicResolutionState:"negotiating",fileTransfer:false})
  resize()
  assert.equal(ui.ws.sent.length,1)
  ui.ws.event("capabilities",{dynamicResolution:true})
  ui.ws.event("capabilities",{textClipboard:true})
  assert.equal(ui.fromRemote.value,false)
  ui.ws.event("clipboard",{text:"not authorized"})
  assert.equal(ui.inbound.value,"")
  assert.equal(ui.remote.value.fileTransfer,"denied")
  resize()
  assert.equal(ui.ws.sent.at(-1).type,"resize")
  ui.outbound.value="discard"
  ui.ws.event("capabilities",{textClipboard:false,fileTransfer:null})
  assert.equal(ui.outbound.value,"")
  assert.equal(ui.remote.value.textClipboard,"denied")
  ui.ws.event("capabilities",{textClipboard:null,dynamicResolution:false})
  assert.deepEqual(ui.remote.value,channels.initialChannels())
  resize()
  assert.equal(ui.ws.sent.length,2)
  ui.ws.event("capabilities",{dynamicResolutionState:"allowed",fileTransferState:"denied"})
  ui.profile.value.dynamic_resolution=false
  resize()
  assert.equal(ui.ws.sent.length,2)
  ui.ws.onclose()
  await ui.resume()
  assert.deepEqual(ui.remote.value,channels.initialChannels())
  assert.equal(ui.caps.value.dynamicResolution,true)
})

test("missing private runtime stops before login and shows repair guidance", async () => {
  const home=setup()
  home.rdp.capabilities=async()=>({available:false,reason:"RDP_RUNTIME_UNAVAILABLE"})
  await home.mounted()
  assert.equal(home.phase.value,"error")
  assert.equal(home.detail.value,"rdp.runtimeUnavailable")
  assert.equal(home.sockets.length,0)
})

test("manual pin needs explicit eligibility, identity and a current canonical UTC interval",async()=>{
  const certificate={host:"rdp.invalid",port:3389,fingerprint:"AB".repeat(32),subject:"CN=test",issuer:"test CA",
    pinEligible:true,remembered:true,validFrom:"2020-01-02T03:04:05Z",validTo:"2099-01-02T03:04:05Z"}
  const {canRemember}=setup()
  const start=Date.parse(certificate.validFrom),end=Date.parse(certificate.validTo)
  assert.equal(canRemember(certificate,start-1),false)
  assert.equal(canRemember(certificate,start),true)
  assert.equal(canRemember(certificate,end-1),true)
  assert.equal(canRemember(certificate,end),false)
  for(const patch of [{pinEligible:false},{pinEligible:undefined},{pinEligible:"true"},{issuer:" "},{subject:"a\nb"},
    {validFrom:null},{validTo:undefined},{validTo:"2099-02-30T00:00:00Z"},{validFrom:"2020-01-02T03:04:05.000Z"},
    {validFrom:"2098-01-02T03:04:05Z"},{validTo:"2021-01-02T03:04:05Z"}]){
    const home=setup()
    const value={...certificate,...patch}
    assert.equal(canRemember(value,Date.now()),false)
    await home.mounted()
    await home.login()
    home.ws.onopen()
    home.ws.event("certificate",value)
    home.decision(true,true)
    assert.equal(home.phase.value,"certificate")
    assert.deepEqual(home.ws.sent.map(m=>m.type),["attach"])
    home.decision(true)
    assert.deepEqual(home.ws.sent[1].payload,{accept:true,remember:false})
  }
})

test("IP name mismatches require explicit fingerprint confirmation for the same target and port",async()=>{
  const cert={host:"192.0.2.8",port:3389,fingerprint:"A1".repeat(32),subject:"CN=host",issuer:"CA",
    changed:true,ipPinEligible:true,pinEligible:false,pinReason:"name",
    validFrom:"2020-01-01T00:00:00Z",validTo:"2099-01-01T00:00:00Z"}
  for(const addr of [cert.host,"2001:db8::8"]){
    const ui=setup(false,true,true,false,{}, {host:{addr}})
    await ui.mounted()
    await ui.login()
    ui.ws.onopen()
    const prompt={...cert,host:addr}
    ui.ws.event("certificate",prompt)
    assert.equal(ui.phase.value,"certificate")
    assert.deepEqual(ui.ws.sent.map(m=>m.type),["attach"])
    assert.equal(ui.canRemember(prompt,Date.now()),true)
    ui.decision(true,true)
    assert.equal(ui.ws.sent[1].type,"certificateDecision")
    assert.deepEqual(ui.ws.sent[1].payload,{accept:true,remember:true})
    ui.unmount()
  }
  for(const patch of [{ipPinEligible:undefined},{ipPinEligible:"true"},{ipPinEligible:false},
    {pinEligible:true},{pinEligible:undefined},{changed:undefined},{pinReason:undefined},{pinReason:"issuer"},{pinReason:"invalid"},
    {pinReason:"time"},{validTo:"2021-01-01T00:00:00Z"},{issuer:" "},{subject:""},
    {port:3390},{port:"3389"},{host:"192.0.2.9"},{fingerprint:"Z".repeat(64)},{fingerprint:"AB"}]){
    const ui=setup(false,true,true,false,{}, {host:{addr:cert.host}})
    await ui.mounted()
    await ui.login()
    ui.ws.onopen()
    ui.ws.event("certificate",{...cert,...patch})
    ui.decision(true,true)
    assert.deepEqual(ui.ws.sent.map(m=>m.type),["attach"])
    ui.decision(true)
    assert.deepEqual(ui.ws.sent[1].payload,{accept:true,remember:false})
    ui.unmount()
  }
  for(const addr of ["rdp.invalid","127.1","012.0.0.1","256.0.0.1","2001:::1","::1%eth0"]){
    const ui=setup(false,true,true,false,{}, {host:{addr}})
    await ui.mounted()
    assert.equal(ui.canRemember({...cert,host:addr},Date.now()),false)
    ui.unmount()
  }
  for(const locale of [zh,en]){
    assert.match(locale.ipPinWarning,/SHA-256/)
    assert.match(locale.rememberIp,/IP/)
    assert.ok(locale.pinName && locale.once && locale.reject)
  }
})

test("a certificate prompt always needs a manual decision, even with remembered and pinEligible", async () => {
  for(const dates of [{}, {validFrom:"2020-01-02T03:04:05Z",validTo:"2099-01-02T03:04:05Z"}]){
    const home=setup()
    await home.mounted()
    await home.login()
    home.ws.onopen()
    home.ws.event("certificate",{host:"rdp.invalid",port:3389,fingerprint:"AB".repeat(32),
      remembered:true,changed:false,pinEligible:true,...dates})
    assert.equal(home.phase.value,"certificate")
    assert.deepEqual(home.ws.sent.map(m=>m.type),["attach"])
    home.decision(false)
    home.decision(true,true)
    assert.deepEqual(home.ws.sent.map(m=>m.type),["attach","certificateDecision"])
    assert.deepEqual(home.ws.sent[1].payload,{accept:false,remember:false})
    home.ws.event("closed",{})
    assert.equal(home.phase.value,"closed")
    assert.ok(!home.calls.some(c=>c[0]==="delete"))
  }
})

test("direct two-phase handover and reclaim rotate owner without relaying bytes, input or credentials", async () => {
  const home=setup(), guest=setup(true)
  await home.start()
  home.move()
  await guest.mounted()
  await home.open.approve(home.port,guest.target)
  assert.deepEqual(home.calls.slice(-2),["detach",["ticket","old",guest.target,1,"handover"]])
  assert.deepEqual(home.messages,[{sid:"sid",viewId:guest.target,generation:1,ticket:"once",original:false,dynamic:false}])
  guest.port.onmessage({data:home.messages[0]})
  guest.ws.onopen()
  assert.deepEqual(guest.ws.sent,[{type:"attach",ticket:"once",viewId:guest.target}])
  assert.ok(home.interactive.value)
  home.ws.onmessage({data:new ArrayBuffer(16)})
  home.send("key",{down:true})
  assert.equal(home.ws.sent.at(-1).type,"key")
  assert.equal(home.calls.at(-1),"draw")
  guest.ws.event("ready",ready)
  guest.ws.event("capabilities",{fileTransferState:"denied",dynamicResolution:true,textClipboard:true})
  guest.ws.event("ready",ready)
  assert.equal(guest.remote.value.fileTransfer,"denied")
  assert.equal(guest.resizeEnabled.value,false)
  guest.ws.onmessage({data:new ArrayBuffer(16)})
  assert.equal(guest.calls.at(-1),"draw")
  guest.send("key",{})
  guest.send("releaseAll",{})
  guest.send("refresh",{})
  guest.ws.event("ownership",grant,2)
  assert.equal(guest.control.value,undefined)
  assert.equal(guest.ws.sent.length,1)
  guest.ack()
  assert.equal(guest.ws.sent.at(-1).generation,1)
  assert.equal(guest.interactive.value,false)
  guest.ws.event("ownership",grant,3)
  assert.equal(guest.control.value,undefined)
  guest.ws.event("ownership",grant,2)
  home.ws.event("ownership",{active:false},2)
  assert.equal(home.control.value,undefined)
  assert.equal(home.moved.value,true)
  assert.equal(home.ws.readyState,1)
  assert.equal(guest.control.value.controlToken,"new")
  assert.equal(guest.drive.value,true)
  assert.equal(guest.remote.value.fileTransfer,"denied")
  assert.deepEqual(home.remote.value,channels.initialChannels())
  assert.equal(guest.toRemote.value || guest.fromRemote.value,false)
  assert.ok(guest.interactive.value)
  const count = guest.ws.sent.length
  guest.send("clipboard",{text:"must not forward"})
  assert.equal(guest.ws.sent.length,count)
  guest.send("mouse",{x:1,y:2,flags:2048})
  assert.equal(guest.ws.sent.at(-1).generation,2)
  guest.ws.event("closed",{},1)
  assert.ok(guest.interactive.value)
  home.send("key",{})
  home.send("ack",{seq:4})
  home.ws.onmessage({data:new ArrayBuffer(16)})
  assert.equal(home.ws.sent.at(-1).type,"key")
  home.move()
  assert.equal(home.ws.sent.at(-1).type,"reclaim")
  assert.equal(home.ws.sent.at(-1).generation,2)
  home.props.visible=false
  home.ws.event("ready",ready,2)
  home.ws.event("capabilities",{fileTransfer:true,textClipboard:true},2)
  assert.deepEqual(home.calls.at(-1),["reset",1280,720,true,undefined,true])
  home.ack(3)
  assert.equal(home.ws.sent.at(-1).generation,2)
  home.ws.event("ownership",{...grant,controlToken:"rotated"},3)
  home.ws.event("capabilities",{fileTransfer:false},2)
  assert.equal(home.remote.value.fileTransfer,"allowed")
  guest.ws.event("ownership",{active:false},3)
  assert.equal(home.control.value.controlToken,"rotated")
  assert.equal(home.moved.value,false)
  assert.ok(home.toRemote.value && !home.fromRemote.value)
  assert.ok(guest.calls.includes("window.close"))
  assert.equal(guest.messages.length,0)
  assert.equal(home.messages.length,1)
  guest.unmount()
  assert.equal(guest.calls.some(c=>c[0]==="delete"),false)
  home.ws.onclose()
  await home.resume()
  assert.deepEqual(home.calls.at(-1),["ticket","rotated",home.sockets[0].sent[0].viewId,3,undefined])
  assert.equal(home.calls.filter(c=>c==="login").length,1)
  assert.equal(guest.calls.includes("login"),false)
})

test("blocked popup and timeout preserve owner, closing dormant home does not DELETE or cancel tasks", async () => {
  const home=setup()
  await home.start()
  home.move()
  home.open.failed()
  assert.equal(home.pairing.value,false)
  assert.ok(home.interactive.value)
  home.move()
  await home.open.approve(home.port,crypto.randomUUID())
  home.ws.event("handoverFailed",{})
  assert.equal(home.control.value.controlToken,"old")
  assert.equal(home.pairing.value,false)
  assert.equal(home.moved.value,false)
  home.move()
  await home.open.approve(home.port,crypto.randomUUID())
  let relinquished=0
  home.files.value={relinquish(){relinquished++},cancelAll(){assert.fail()}}
  home.ws.event("ownership",{active:false},2)
  assert.equal(relinquished,1)
  home.unmount()
  assert.equal(home.calls.some(c=>c[0]==="delete"),false)
})

test("return requests use the guest WS, and guest offline cannot delete the session", async () => {
  const guest=setup(true)
  await guest.mounted()
  guest.port.onmessage({data:{sid:"sid",viewId:guest.target,generation:3,ticket:"once"}})
  guest.ws.onopen()
  guest.ws.event("ready",ready,3)
  guest.ack()
  guest.ws.event("ownership",grant,4)
  guest.requestReturn()
  assert.equal(guest.ws.sent.at(-1).type,"return")
  assert.equal(guest.ws.sent.at(-1).generation,4)
  guest.ws.event("handoverFailed",{},4)
  assert.ok(guest.interactive.value)
  guest.pagehide()
  guest.unmount()
  assert.equal(guest.calls.some(c=>c[0]==="delete"),false)
})

test("legacy capability fallback keeps one socket and forwards only on the legacy channel", async () => {
  const home=setup(false,false)
  await home.start()
  home.move()
  await home.open.approve(home.port,crypto.randomUUID())
  assert.deepEqual(home.messages[0],{type:"size",...size})
  const frame=new ArrayBuffer(64)
  home.ws.onmessage({data:frame})
  assert.equal(home.messages[1],frame)
  home.port.onmessage({data:{type:"ack",payload:{seq:1}}})
  assert.equal(home.moved.value,true)
  home.port.onmessage({data:{type:"mouse",payload:{flags:2048,x:1,y:1}}})
  assert.equal(home.ws.sent.at(-1).type,"mouse")
  assert.equal(home.calls.some(c=>c[0]==="ticket"),false)
  home.move()
  assert.equal(home.moved.value,false)
  home.unmount()
})

const pairingSource = readFileSync(new URL("../newWindow.ts",import.meta.url),"utf8")
  .split("// Only a rendezvous ID")[1].split("\n").slice(1).join("\n")
  .replace(/^export /gm,"").replaceAll('import("@tauri-apps/api/webviewWindow")',"Promise.resolve(platform)")
const pairingCode = stripTypeScriptTypes(pairingSource) + ";return {openRdpWindow,pairRdpWindow,rdpRendezvous}"

test("native pairing rejects ambiguous URLs, noncanonical IDs, foreign labels and targets before hello",async()=>{
  const create=new Function("window","location","isTauri","platform",pairingCode)
  const pair=(search,label="ashell-rdp-"+rendezvousId,id=rendezvousId)=>create({setTimeout},{search},true,{
    getCurrentWebviewWindow:()=>({label,listen(){assert.fail("unexpected listener")}}),
  }).pairRdpWindow(id,true)
  for(const invalid of [search+"&newwin=1",search+"&kind=rdp",search+"&%72endezvous="+rendezvousId,
    search+"&extra=1",search.replace("rdp","ssh"),search.replace("newwin=1","newwin=0"),
    search.replace(rendezvousId,rendezvousId.toUpperCase()),search.replace(rendezvousId,"-".repeat(36)),
    search.replace(rendezvousId,"a".repeat(36)),search.replace("&kind=rdp","")]){
    await assert.rejects(pair(invalid),error=>error.constructor===Error)
  }
  for(const label of ["main","ashell-rdp-"+crypto.randomUUID(),"ashell-win-"+rendezvousId])
    await assert.rejects(pair(search,label),error=>error.constructor===Error)
  await assert.rejects(pair(search,undefined,crypto.randomUUID()),error=>error.constructor===Error)
})

test("native opener refuses a private reply for another target before issuing a ticket",async()=>{
  const ports=[]
  class Port {
    constructor(){ports.push(this)}
    close(){this.closed=true}
  }
  const home=new Function("window","location","isTauri","platform","BroadcastChannel",pairingCode)(
    {setTimeout},new URL("https://app.example"),true,{},Port)
  let rejected=0
  home.openRdpWindow("RDP",()=>assert.fail(),()=>rejected++,true)
  ports[1].onmessage({data:{viewId:crypto.randomUUID()}})
  assert.equal(rejected,1)
  assert.ok(ports.every(port=>port.closed))
})

const nativeCaps={available:true,handover:true,nativeWindow:true,renderers:["canvas2d","native-wgpu"]}
test("frame pacing gates creation and live controls and remembers only a confirmed choice",async()=>{
  for(const enabled of [undefined,false,true]){
    const frames={mode:"30",writes:[]}, creates=[], timers=[]
    const ui=setup(false,true,true,true,{}, {frames,creates,setTimeout(fn,ms){
      if(ms===5000)timers.push(fn)
      return 0
    }})
    ui.rdp.capabilities=async()=>({...nativeCaps,framePacingV1:enabled})
    await ui.start()
    assert.equal(Object.hasOwn(creates[0],"frameMode"),!!enabled)
    assert.equal(ui.canPace.value,!!enabled)
    ui.changeFrameMode(60)
    ui.props.obstructed=true
    ui.changeFrameMode("60")
    ui.props.obstructed=false
    assert.equal(ui.ws.sent.some(m=>m.type==="frameMode"),false)
    ui.changeFrameMode("60")
    assert.deepEqual(ui.ws.sent.filter(m=>m.type==="frameMode").map(m=>m.payload),enabled?[{mode:"60"}]:[])
    if(enabled){
      assert.equal(creates[0].frameMode,"30")
      ui.ws.event("frameState",{mode:"30",targetFps:24,codec:"avc420",rttMs:4})
      assert.equal(ui.frameState.value.codec,"avc420")
      assert.equal(ui.pendingMode.value,"60")
      assert.deepEqual(frames.writes,[])
      ui.ws.event("frameState",{mode:"60",targetFps:45})
      assert.equal(ui.frameState.value.targetFps,45)
      assert.equal(ui.frameState.value.codec,undefined)
      assert.equal(ui.frameState.value.rttMs,undefined)
      assert.equal(ui.pendingMode.value,undefined)
      assert.equal(frames.writes[0].mode,"60")
      assert.match(frames.writes[0].key,/^ashell\.rdp\.sharing\.v1\.[a-f0-9]{64}$/)
      ui.changeFrameMode("auto")
      timers.at(-1)()
      assert.equal(ui.notice.value,"rdp.frameUnconfirmed")
      ui.ws.event("frameState",{mode:"auto",targetFps:30})
      assert.equal(frames.writes.length,1)
    }
    ui.unmount()
  }
})

test("frame pacing follows the controller across handover without replaying commands",async()=>{
  const frames={mode:"30",writes:[]}
  const home=setup(false,true,true,true,undefined,{frames}),guest=setup(true,true,true,true,undefined,{frames})
  home.rdp.capabilities=guest.rdp.capabilities=async()=>({...nativeCaps,framePacingV1:true})
  await home.start()
  home.ws.event("frameState",{mode:"60",targetFps:50})
  home.move()
  await guest.mounted()
  await home.open.approve(home.port,guest.target)
  guest.port.onmessage({data:home.messages[0]})
  guest.ws.onopen()
  guest.ws.event("ready",ready)
  assert.equal(guest.frameMode.value,"60")
  guest.changeFrameMode("30")
  guest.ws.event("frameState",{mode:"30",targetFps:30})
  assert.equal(guest.frameState.value,undefined)
  guest.ack()
  guest.ws.event("ownership",grant,2)
  guest.ws.event("frameState",{mode:"30",targetFps:30},1)
  assert.equal(guest.frameState.value,undefined)
  guest.ws.event("frameState",{mode:"60",targetFps:48},2)
  assert.equal(guest.frameState.value.targetFps,48)
  assert.deepEqual(guest.ws.sent.map(m=>m.type),["attach","ack"])
  guest.changeFrameMode("auto")
  guest.ws.event("frameState",{mode:"auto",targetFps:60},2)
  assert.deepEqual(frames.writes,[{key:home.messages[0].preferenceId,mode:"auto"}])
  guest.ws.event("ownership",{active:false},3)
  assert.equal(guest.frameState.value,undefined)
})
async function previewGuest(patch={},desktop=true,clipboard) {
  const guest=setup(true,true,undefined,desktop,clipboard)
  guest.rdp.capabilities=async()=>({...nativeCaps,...patch})
  guest.activations=[]
  guest.screen.value.activate=binding=>guest.activations.push(binding)
  await guest.mounted()
  guest.port.onmessage({data:{sid:"sid",viewId:guest.target,generation:1,ticket:"once"}})
  guest.ws.onopen()
  guest.ws.event("ready",ready)
  return guest
}

test("initial volume is applied on create and waiting permits changes while device errors do not",async()=>{
  const desktop={muted:true,audible:31,automatic:protocol.sharingDefaults(false)}
  for(const initial of [0,42]){
    const ui=setup(false,true,true,true,{}, {desktop})
    ui.rdp.capabilities=async()=>({...nativeCaps,audioPlaybackV1:true,audioInitV1:true})
    const create=ui.rdp.create
    let body
    ui.rdp.create=args=>{body=args;return create(args)}
    await ui.start()
    assert.equal(body.audioVolume,initial)
    ui.ws.event("audioState",{available:false,waiting:true,volume:initial})
    assert.equal(ui.audioWaiting.value,true)
    assert.equal(ui.audioEnabled.value,true)
    if(!initial){
      ui.toggleMute()
      assert.equal(ui.volume.value,31)
      ui.setVolume(42)
    }
    ui.ws.event("audioState",{available:false,waiting:false,volume:42})
    ui.setVolume(5)
    assert.equal(ui.audioEnabled.value,false)
    assert.equal(desktop.audible,42)
    assert.equal(desktop.muted,false)
    ui.unmount()
  }
})

test("certificate pin failures explain the reason without enabling trust",()=>{
  const ui=setup()
  for(const [pinReason,key] of Object.entries({name:"pinName",time:"pinTime",issuer:"pinIssuer",invalid:"pinInvalid"})){
    const cert={pinReason,pinEligible:true,subject:"a",issuer:"b",validFrom:"2025-01-01T00:00:00Z",validTo:"2027-01-01T00:00:00Z"}
    assert.equal(ui.canRemember(cert,Date.parse("2026-01-01")),false)
    assert.equal(ui.pinHint(cert),"rdp."+key)
    assert.ok(zh[key]&&en[key])
  }
  assert.equal(ui.pinHint({}),"rdp.onceOnly")
})

test("audio controls require a desktop capability, current authority and valid device state",async()=>{
  for(const [desktop,capability] of [[false,true],[true,undefined],[true,1],[true,true]]){
    const ui=setup(false,true,true,desktop)
    ui.rdp.capabilities=async()=>({...nativeCaps,audioPlaybackV1:capability})
    await ui.start()
    const supported=desktop && capability===true
    assert.equal(ui.audioSupported.value,supported)
    assert.equal(ui.volume.value,100)
    ui.toggleMute()
    for(const volume of [-1,101,0.5,null,"42",false]){
      ui.ws.event("audioState",{available:true,volume})
      ui.setVolume(volume)
    }
    ui.ws.event("audioState",{volume:7,available:1})
    ui.ws.event("audioState",{volume:7,available:true,extra:true})
    assert.equal(ui.audioEnabled.value,false)
    ui.ws.event("audioState",{volume:37,available:true})
    assert.equal(ui.audioEnabled.value,supported)
    ui.send("audioVolume",{volume:-1})
    ui.send("audioVolume",{volume:3,extra:true})
    for(const invalid of [-1,101,12.5,NaN,Infinity,"42"])ui.setVolume(invalid)
    ui.toggleMute()
    ui.ws.event("audioState",{volume:0,available:true})
    ui.toggleMute()
    ui.setVolume(100)
    ui.ws.event("audioState",{volume:100,available:false})
    ui.setVolume(1)
    assert.deepEqual(ui.ws.sent.slice(1).map(m=>[m.type,m.payload]),
      supported?[0,37,100].map(volume=>["audioVolume",{volume}]):[])
    if(supported){
      ui.ws.event("audioState",{volume:100,available:true})
      ui.ws.event("error",{code:"RDP_AUDIO_UNAVAILABLE"})
      assert.equal(ui.audioEnabled.value,false)
    }
    assert.equal(ui.phase.value,"online")
    ui.unmount()
  }
  for(const key of ["sessionVolume","mute","unmute","audioWaiting","audioUnavailable"])
    assert.ok(en[key] && zh[key] && en[key]!==zh[key])
})

test("a muted session carries the prior audible level to its new desktop controller",async()=>{
  const home=setup(false,true,true,true),guest=setup(true,true,true,true)
  home.rdp.capabilities=guest.rdp.capabilities=async()=>({...nativeCaps,audioPlaybackV1:true})
  await home.start()
  home.ws.event("audioState",{volume:28,available:true})
  home.toggleMute()
  home.move()
  await guest.mounted()
  await home.open.approve(home.port,guest.target)
  guest.port.onmessage({data:home.messages[0]})
  guest.ws.onopen()
  guest.ws.event("ready",ready)
  guest.ack()
  guest.ws.event("ownership",grant,2)
  guest.ws.event("audioState",{volume:0,available:true},2)
  assert.equal(guest.volume.value,0)
  guest.toggleMute()
  assert.deepEqual(guest.ws.sent.slice(2).map(m=>[m.type,m.payload]),[["audioVolume",{volume:28}]])
})

test("audio handover ignores preview and stale generation, with no automatic volume command",async()=>{
  const guest=await previewGuest({audioPlaybackV1:true})
  const state=(volume,generation)=>guest.ws.event("audioState",{volume,available:true},generation)
  state(15,1)
  guest.ack()
  guest.ws.event("ownership",grant,2)
  state(25,1)
  guest.toggleMute()
  assert.equal(guest.audioEnabled.value,false)
  state(42,2)
  assert.equal(guest.volume.value,42)
  assert.deepEqual(guest.ws.sent.map(m=>m.type),["attach","ack"])
  guest.toggleMute()
  guest.toggleMute()
  guest.pairing.value=true
  guest.setVolume(50)
  guest.ws.event("ownership",{active:false},3)
  state(77,3)
  guest.setVolume(70)
  assert.deepEqual(guest.ws.sent.slice(2).map(m=>[m.generation,m.payload.volume]),[[2,0],[2,42]])
  assert.equal(guest.audioEnabled.value,false)
})

const mappingV1={directoryMappingVersion:1,directoryMappingReadOnly:true,directoryMappingWrite:true,
  directoryMappingWriteScope:"createFiles",fileTransfer:true}
const mapped={remoteName:"AShellDir",mode:"readOnly"}
const selection={...mapped,mappingId:"1".repeat(32)}
async function mappingHome({desktop=true,features=mappingV1,choose,bind}={}){
  const commands=[],requests=[]
  const ui=setup(false,true,true,desktop,{mapping:async(command,args)=>{
    commands.push([command,args])
    if(command==="rdp_mapping_choose") return choose?choose(args):{...selection,mode:args.mode}
    if(command==="rdp_mapping_bind") return bind?bind(args):{...mapped,status:"bound"}
    return true
  }})
  const featuresBefore=ui.rdp.capabilities, create=ui.rdp.create
  ui.rdp.capabilities=async()=>({...await featuresBefore(),...features})
  ui.rdp.create=body=>{requests.push(body);return create(body)}
  await ui.mounted()
  return Object.assign(ui,{commands,requests,deletes:()=>ui.calls.filter(c=>c[0]==="delete")})
}
async function mappedHome(){
  const ui=await mappingHome()
  await ui.chooseMapping()
  await ui.login()
  ui.ws.onopen()
  ui.ws.event("ready",size)
  ui.onSynced(true)
  ui.toggle("files")
  return ui
}

test("mapping never changes HTTP create or enables exchange or clipboard, including on legacy hosts",async()=>{
  for(const options of [{desktop:false},{features:{}},{features:{...mappingV1,handover:false}},
    {features:{...mappingV1,directoryMappingReadOnly:false}},{}]){
    const ui=await mappingHome(options)
    const supported=!Object.keys(options).length
    assert.equal(ui.mappingCaps.value.readOnly,supported)
    assert.equal(ui.mappingHint(),supported?"rdp.mappingNames":"")
    assert.equal(ui.mappingMode.value,"readOnly")
    await ui.chooseMapping()
    await ui.login()
    assert.equal(ui.requests.length,1)
    assert.deepEqual(Object.keys(ui.requests[0]).sort(),["height","hostId","password","sharing","width"])
    assert.deepEqual(ui.requests[0].sharing,protocol.sharingRequest(true,false,false,false))
    assert.deepEqual(ui.commands.map(c=>c[0]),supported?["rdp_mapping_choose","rdp_mapping_bind"]:[])
    ui.ws.onopen()
    assert.ok(!JSON.stringify([ui.requests,ui.messages,ui.ws.sent]).includes(selection.mappingId))
    ui.unmount()
  }
  const plain=await mappingHome()
  await plain.login()
  assert.equal(plain.commands.length,0)
  plain.ws.onopen()
  plain.ws.event("ready",size)
  plain.onSynced(true)
  plain.toggle("files")
  plain.ws.event("capabilities",{directoryMapping:"allowed"})
  assert.equal(plain.mappingHint(),"")
  plain.unmount()
  for(const locale of [zh,en]){
    for(const key of ["mapping","mappingChoose","mappingReplace","mappingWrite","mapping_readOnly","mapping_readWrite",
      "mapping_unverified","mapping_selected","mapping_choosing","mapping_error","mappingFailed","mappingUnknown",
      "mappingReconnect","mappingWarning","mappingRevoke","mappingRevoked"]) assert.ok(locale[key])
    assert.match(locale.mapping_readWrite,/原件|originals/)
    assert.match(locale.mappingWrite,/本机系统窗口二次确认|second confirmation in the system dialog/)
    assert.match(locale.mapping_readWrite,/已有子目录.*普通文件|regular files.*existing subfolders/)
    assert.match(locale.mapping_readWrite,/重名.*拒绝.*不自动改名|conflicts.*rejected.*without automatic renaming/)
    assert.match(locale.mapping_readWrite,/不能.*新建目录.*覆盖.*截断.*删除.*属性|cannot.*create folders.*overwrite.*truncate.*delete.*attributes/)
    assert.match(locale.mappingCreateRisk,/本机.*空间.*断开.*保留|space on this computer.*remain after disconnecting/)
    assert.match(locale.mappingCreateRisk,/不可信主机.*敏感目录|untrusted hosts.*sensitive folders/)
    assert.match(locale.mappingWarning,/已创建.*保留|created there will remain/)
    assert.match(locale.mappingBound,/本机|locally/)
    assert.match(locale.mappingNames,/可能|may/)
    assert.match(locale.mappingLocation,/此电脑|This PC/)
    assert.match(locale.mappingExchangeOff,/不依赖交换区|independently/)
    for(const hint of [locale.mappingNames,locale.mappingLocation]){
      assert.match(hint,/AShellDir.*ASHDIR/)
      assert.ok(!hint.includes("\\"))
    }
    assert.match(locale.mappingWarning,/交换区|exchange/)
  }
})

test("missing or malformed create scope keeps v1 read-only and never starts a write picker",async()=>{
  const {directoryMappingWriteScope,...legacy}=mappingV1
  for(const features of [legacy,{...mappingV1,directoryMappingWrite:1},
    {...mappingV1,directoryMappingWriteScope:"readWrite"},{...mappingV1,directoryMappingWriteScope:["createFiles"]}]){
    const ui=await mappingHome({features})
    assert.deepEqual(ui.mappingCaps.value,{readOnly:true,readWrite:false})
    ui.mappingMode.value="readWrite"
    await ui.chooseMapping()
    assert.deepEqual(ui.commands,[])
    ui.mappingMode.value="readOnly"
    await ui.chooseMapping()
    await ui.login()
    assert.equal(ui.boundMode.value,"readOnly")
    assert.deepEqual(ui.commands[0],["rdp_mapping_choose",{hostId:1,mode:"readOnly"}])
    ui.unmount()
  }
})

test("changing create scope retires late or selected tickets and interrupts a pending write bind",async()=>{
  for(const stage of ["choosing","selected","binding"]){
    const reply=Promise.withResolvers(),started=Promise.withResolvers()
    const write={...selection,mode:"readWrite"}
    const ui=await mappingHome({choose:()=>stage==="choosing"?reply.promise:write,
      bind:()=>{started.resolve();return reply.promise}})
    ui.mappingMode.value="readWrite"
    const choosing=ui.chooseMapping()
    if(stage!=="choosing")await choosing
    const login=stage==="binding"?ui.login():undefined
    if(login)await started.promise
    assert.equal(ui.mappingStage.value,stage)
    ui.caps.value.directoryMappingWriteScope="other"
    ui.caps.value.directoryMappingWriteScope="createFiles"
    reply.resolve(login?{...mapped,mode:"readWrite",status:"bound"}:write)
    await choosing
    await login
    assert.equal(ui.mappingStage.value,"idle")
    assert.equal(ui.mappingMode.value,"readOnly")
    assert.equal(ui.boundMode.value,undefined)
    assert.deepEqual(ui.commands.map(c=>c[0]),["rdp_mapping_choose",...(login?["rdp_mapping_bind"]:[]),"rdp_mapping_discard"])
    assert.deepEqual(ui.commands.at(-1)[1],{mappingId:selection.mappingId})
    assert.equal(ui.sockets.length,0)
    assert.equal(ui.deletes().length,login?1:0)
    ui.unmount()
  }
})

test("downgraded write bind cannot attach and an unconfirmed close remains revocable",async()=>{
  const ui=await mappingHome()
  const close=ui.rdp.close
  ui.rdp.close=async()=>{throw Error("private")}
  ui.mappingMode.value="readWrite"
  await ui.chooseMapping()
  await ui.login()
  assert.equal(ui.boundMode.value,"unverified")
  assert.equal(ui.phase.value,"revokeUnknown")
  assert.equal(ui.detail.value,"rdp.mappingUnknown")
  assert.equal(ui.sockets.length,0)
  assert.deepEqual(ui.commands.map(c=>c[0]),["rdp_mapping_choose","rdp_mapping_bind","rdp_mapping_discard"])
  assert.deepEqual(ui.commands[0][1],{hostId:1,mode:"readWrite"})
  await ui.reconnect()
  assert.equal(ui.requests.length,1)
  ui.rdp.close=close
  await ui.disconnect()
  assert.equal(ui.deletes().length,1)
  assert.equal(ui.detail.value,"rdp.mappingFailed")
  assert.equal(ui.boundMode.value,undefined)
  ui.unmount()
})

test("bound create scope loss is sticky and revocable independently of remote permission",async()=>{
  const ui=await mappingHome({bind:()=>({...mapped,mode:"readWrite",status:"bound"})})
  ui.mappingMode.value="readWrite"
  await ui.chooseMapping()
  await ui.login()
  ui.ws.onopen()
  ui.ws.event("ready",size)
  ui.onSynced(true)
  ui.toggle("files")
  ui.ws.event("capabilities",{directoryMapping:"denied"})
  assert.equal(ui.boundMode.value,"readWrite")
  assert.equal(ui.mappingPeer.value,"denied")
  ui.ws.event("capabilities",{directoryMapping:"allowed"})
  assert.equal(ui.mappingHint(),"rdp.mappingLocation")
  ui.caps.value.directoryMappingWrite=false
  assert.equal(ui.boundMode.value,"unverified")
  assert.equal(ui.mappingPeer.value,"unknown")
  ui.caps.value.directoryMappingWrite=true
  ui.ws.event("capabilities",{directoryMapping:"allowed",directoryMappingWriteScope:"createFiles"})
  assert.equal(ui.mappingBound(),false)
  assert.equal(ui.mappingHint(),"")
  assert.equal(ui.mappingPeer.value,"unknown")
  await ui.mappingRevoker.value()
  assert.equal(ui.deletes().length,1)
  ui.unmount()
})

test("ownership cannot supply missing HTTP write scope or enable a browser mapping",async()=>{
  for(const features of [{...mappingV1,directoryMappingWriteScope:undefined},
    {...mappingV1,directoryMappingWriteScope:"all"},{...mappingV1,directoryMappingWrite:false}]){
    const guest=await previewGuest(features)
    guest.ack()
    guest.ws.event("ownership",{...grant,directoryMappingMode:"readWrite",directoryMappingWriteScope:"createFiles"},2)
    guest.toggle("files")
    guest.ws.event("capabilities",{directoryMapping:"allowed"},2)
    assert.equal(guest.boundMode.value,"unverified")
    assert.equal(guest.mappingPeer.value,"unknown")
    assert.equal(guest.mappingHint(),"")
    await guest.mappingRevoker.value()
    assert.equal(guest.detail.value,"rdp.mappingRevoked")
    guest.unmount()
  }
  const web=await previewGuest(mappingV1,false)
  web.ack()
  web.ws.event("ownership",{...grant,directoryMappingMode:"readWrite"},2)
  web.toggle("files")
  assert.equal(web.boundMode.value,undefined)
  assert.equal(web.mappingRevoker.value,undefined)
  web.unmount()
})

test("short display name cannot replace the canonical choose or bind receipt",async()=>{
  const picker=await mappingHome({choose:()=>({...selection,remoteName:"ASHDIR"})})
  await picker.chooseMapping()
  assert.equal(picker.mappingStage.value,"error")
  assert.deepEqual(picker.commands.at(-1),["rdp_mapping_discard",{mappingId:selection.mappingId}])
  picker.unmount()
  const ui=await mappingHome({bind:()=>({...mapped,remoteName:"ASHDIR",status:"bound"})})
  await ui.chooseMapping()
  await ui.login()
  assert.equal(ui.sockets.length,0)
  assert.equal(ui.detail.value,"rdp.mappingFailed")
  assert.equal(ui.boundMode.value,undefined)
  assert.equal(ui.deletes().length,1)
  ui.unmount()
})

test("local mapping without exchange only gives directions after independent permission",async()=>{
  const ui=await mappedHome()
  assert.equal(ui.drive.value,false)
  assert.equal(ui.mappingBound(),true)
  ui.ws.event("capabilities",{fileTransfer:true})
  assert.equal(ui.mappingHint(),"rdp.mappingNames")
  for(const state of ["negotiating","denied","allowed","unknown"]){
    ui.ws.event("capabilities",{directoryMapping:state,fileTransfer:false})
    assert.equal(ui.mappingHint(),state==="allowed"?"rdp.mappingLocation":"rdp.mappingNames")
    assert.equal(typeof ui.mappingRevoker.value,"function")
    assert.equal(ui.drive.value,false)
  }
  ui.toggle("clipboard")
  assert.equal(ui.mappingHint(),"")
  assert.equal(ui.commands.length,2)
  ui.unmount()
})

test("picker blur preserves selection, mode changes require a fresh choice and cancellation releases late tickets",async()=>{
  const picker=Promise.withResolvers(), ui=await mappingHome({choose:()=>picker.promise})
  const choosing=ui.chooseMapping()
  await ui.chooseMapping()
  await ui.login()
  assert.equal(ui.requests.length,0)
  ui.doc.hasFocus=()=>false
  ui.events.dispatchEvent(new Event("blur"))
  picker.resolve(selection)
  await choosing
  assert.equal(ui.mappingStage.value,"selected")
  await ui.login()
  assert.equal(ui.requests.length,0)
  ui.mappingMode.value="readWrite"
  assert.equal(ui.mappingStage.value,"idle")
  assert.deepEqual(ui.commands.map(c=>c[0]),["rdp_mapping_choose","rdp_mapping_discard"])
  ui.unmount()
  for(const invalidate of [v=>v.resetMapping(),v=>v.pagehide(),v=>v.unmount(),v=>{v.props.hostId=2},
    v=>{v.props.active=false;v.props.active=true}]){
    const pending=Promise.withResolvers(), home=await mappingHome({choose:()=>pending.promise})
    const wait=home.chooseMapping()
    invalidate(home)
    pending.resolve(selection)
    await wait
    assert.equal(home.mappingStage.value,"idle")
    assert.deepEqual(home.commands.at(-1),["rdp_mapping_discard",{mappingId:selection.mappingId}])
    assert.equal(home.requests.length,0)
  }
  const writable=await mappingHome({bind:()=>({...mapped,mode:"readWrite",status:"bound"})})
  writable.mappingMode.value="readWrite"
  await writable.chooseMapping()
  await writable.login()
  assert.equal(writable.boundMode.value,"readWrite")
  await writable.reconnect()
  assert.equal(writable.mappingMode.value,"readOnly")
  assert.equal(writable.boundMode.value,undefined)
  await writable.login()
  assert.equal(writable.commands.length,2)
  writable.unmount()
})

test("create precedes bind, no attach on stale identity, mismatched bind or canceled login",async()=>{
  for(const change of [ui=>{ui.props.hostId=2},ui=>ui.disconnect(),ui=>ui.unmount(),()=>{}]){
    const binding=Promise.withResolvers(),started=Promise.withResolvers()
    const ui=await mappingHome({bind:()=>{started.resolve();return binding.promise}})
    await ui.chooseMapping()
    const login=ui.login()
    await started.promise
    assert.equal(ui.requests.length,1)
    assert.equal(ui.sockets.length,0)
    change(ui)
    binding.resolve({...mapped,status:"bound",extra:true})
    await login
    assert.equal(ui.sockets.length,0)
    assert.equal(ui.deletes().length,1)
    assert.equal(ui.commands.filter(c=>c[0]==="rdp_mapping_discard").length,1)
  }
  const created=Promise.withResolvers(),ui=await mappingHome()
  const submitted=Promise.withResolvers()
  ui.rdp.create=()=>{submitted.resolve();return created.promise}
  await ui.chooseMapping()
  const login=ui.login()
  await submitted.promise
  ui.props.hostId=2
  ui.props.hostId=1
  created.resolve({sid:"sid",controlToken:"old",ticket:"never"})
  await login
  assert.equal(ui.sockets.length,0)
  assert.equal(ui.deletes().length,1)
  assert.equal(ui.detail.value,"rdp.mappingFailed")
  assert.deepEqual(ui.commands.map(c=>c[0]),["rdp_mapping_choose","rdp_mapping_discard"])
})

test("failed bind never attaches, even if closing fails and must be retried manually",async()=>{
  const ui=await mappingHome({bind:()=>({...mapped,mode:"readWrite",status:"bound"})})
  const close=ui.rdp.close
  ui.rdp.close=async()=>{throw Error("private")}
  await ui.chooseMapping()
  await ui.login()
  assert.equal(ui.sockets.length,0)
  assert.equal(ui.phase.value,"revokeUnknown")
  assert.equal(ui.detail.value,"rdp.mappingUnknown")
  await ui.reconnect()
  assert.equal(ui.requests.length,1)
  ui.rdp.close=close
  await ui.disconnect()
  assert.equal(ui.detail.value,"rdp.mappingFailed")
  assert.equal(ui.control.value,undefined)
  assert.equal(ui.sockets.length,0)
})

test("mapping scope survives resume but peer permission requires a fresh owner event",async()=>{
  const ui=await mappedHome()
  ui.ws.event("capabilities",{fileTransfer:true,directoryMapping:true})
  assert.equal(ui.mappingPeer.value,"unknown")
  ui.ws.event("capabilities",{directoryMapping:"allowed"})
  assert.equal(ui.mappingPeer.value,"allowed")
  ui.send("refresh")
  assert.equal(ui.mappingPeer.value,"unknown")
  ui.ws.event("capabilities",{directoryMapping:"allowed"})
  ui.ws.onclose()
  await ui.resume()
  ui.ws.onopen()
  ui.ws.event("ready",size)
  ui.onSynced(true)
  ui.toggle("files")
  assert.equal(ui.mappingPeer.value,"unknown")
  assert.equal(ui.boundMode.value,"readOnly")
  const stale=ui.mappingRevoker.value
  ui.ws.event("ownership",{active:false},2)
  ui.ws.event("ready",ready,2)
  ui.ws.event("capabilities",{directoryMapping:"allowed"},2)
  assert.equal(ui.mappingController(),false)
  assert.equal(ui.mappingHint(),"")
  ui.ack(2)
  ui.ws.event("ownership",{...grant,directoryMappingMode:"readOnly"},3)
  ui.toggle("files")
  await stale()
  assert.equal(ui.deletes().length,0)
  assert.equal(ui.mappingPeer.value,"unknown")
  ui.ws.event("capabilities",{directoryMapping:"allowed"},3)
  assert.equal(ui.mappingPeer.value,"allowed")
  assert.equal(ui.commands.length,2)
  ui.unmount()
})

test("guest cannot select or revoke in preview, active direct controller can disconnect even after denial",async()=>{
  for(const mode of [null,"bad","readOnly","readWrite"]){
    const guest=await previewGuest(mappingV1)
    assert.equal(guest.mappingHint(),"")
    await guest.chooseMapping()
    guest.ws.event("capabilities",{directoryMapping:"allowed"})
    assert.equal(guest.mappingRevoker.value,undefined)
    guest.ack()
    guest.ws.event("ownership",{...grant,directoryMappingMode:mode},2)
    guest.toggle("files")
    assert.equal(guest.mappingPeer.value,"unknown")
    if(mode==="readOnly"||mode==="readWrite"){
      guest.ws.event("capabilities",{directoryMapping:"denied"},2)
      assert.equal(guest.mappingPeer.value,"denied")
      await guest.mappingRevoker.value()
      assert.equal(guest.detail.value,"rdp.mappingRevoked")
      assert.deepEqual(guest.calls.filter(c=>c[0]==="delete"),[["delete",{sid:"sid",controlToken:"new"}]])
    }else assert.equal(guest.mappingRevoker.value,undefined)
    guest.unmount()
  }
})

test("return to the home window cannot silently downgrade an approved create scope",async()=>{
  for(const mode of ["readOnly",undefined,"readWrite"]){
    const ui=await mappingHome({bind:()=>({...mapped,mode:"readWrite",status:"bound"})})
    ui.mappingMode.value="readWrite"
    await ui.chooseMapping()
    await ui.login()
    ui.ws.onopen()
    ui.ws.event("ready",size)
    ui.onSynced(true)
    ui.ws.event("capabilities",{directoryMapping:"allowed"})
    ui.ws.event("ownership",{active:false},2)
    ui.ws.event("ready",ready,2)
    ui.ack(2)
    ui.ws.event("ownership",{...grant,directoryMappingMode:mode},3)
    ui.toggle("files")
    assert.equal(ui.mappingPeer.value,"unknown")
    ui.ws.event("capabilities",{directoryMapping:"allowed"},3)
    assert.equal(ui.boundMode.value,mode==="readWrite"?"readWrite":"unverified")
    assert.equal(ui.mappingPeer.value,mode==="readWrite"?"allowed":"unknown")
    assert.equal(ui.commands.length,2)
    await ui.mappingRevoker.value()
    assert.equal(ui.deletes().length,1)
    ui.unmount()
  }
})

test("contradictory home scope cannot silently upgrade a read-only selection",async()=>{
  const ui=await mappedHome()
  ui.ws.event("ownership",{active:false},2)
  ui.ws.event("ready",ready,2)
  ui.ack(2)
  ui.ws.event("ownership",{...grant,directoryMappingMode:"readWrite"},3)
  ui.toggle("files")
  ui.ws.event("capabilities",{directoryMapping:"allowed"},3)
  assert.equal(ui.boundMode.value,"unverified")
  assert.equal(ui.mappingHint(),"")
  assert.equal(ui.mappingPeer.value,"unknown")
  await ui.mappingRevoker.value()
  assert.equal(ui.deletes().length,1)
})

test("revocation needs focus, confirmation and successful close, not just a socket shutdown",async()=>{
  const ui=await mappedHome(), revoke=ui.mappingRevoker.value
  ui.ws.event("capabilities",{directoryMapping:"negotiating"})
  ui.confirm(()=>false)
  await revoke()
  ui.confirm(()=>true)
  ui.doc.hasFocus=()=>false
  await revoke()
  assert.equal(ui.deletes().length,0)
  ui.doc.hasFocus=()=>true
  const closing=Promise.withResolvers(), close=ui.rdp.close
  let n=0
  ui.rdp.close=()=>{n++;return closing.promise}
  const pending=revoke()
  await revoke()
  ui.disconnect()
  ui.ws.onclose()
  assert.equal(n,1)
  closing.reject(Error("private"))
  await pending
  assert.equal(ui.detail.value,"rdp.mappingUnknown")
  assert.equal(ui.phase.value,"revokeUnknown")
  ui.rdp.close=close
  await ui.disconnect()
  assert.equal(ui.detail.value,"rdp.mappingRevoked")
  assert.equal(ui.control.value,undefined)
  ui.unmount()
  assert.equal(ui.deletes().length,1)
})

const fileV1={fileClipboardVersion:1,fileClipboardToRemote:true,fileClipboardFromRemote:true}
const fileSignals={fileClipboardToRemote:"allowed",fileClipboardFromRemote:"allowed"}
const fileOffer={offerId:"f".repeat(32),count:1,bytesTotal:3,names:["报告.txt"]}
async function boundaryHome(consent=true,publish,options={}){
  const calls=[],files=[]
  const desktop={automatic:protocol.sharingDefaults(false),decided:false,muted:false,audible:50}
  if(options.automatic){
    Object.assign(desktop.automatic,options.automatic)
    desktop.decided=true
  }
  const local={sequence:1,kind:"text"}
  const ui=setup(false,true,true,true,{
    activity:options.activity,
    boundary:{async invoke(command,args){
      calls.push({command,...args})
      if(args.action==="snapshot")return local.snapshot ?? {sequence:local.sequence,kind:local.kind}
      if(args.sequence!==local.sequence)throw Error("changed")
      if(args.action==="read")return local.pending ?? {sequence:local.sequence,kind:local.kind,text:local.text??"local"}
      if(local.kind==="files" || (local.kind==="other" && !local.empty))throw Error("protected format")
      local.kind="own"
      local.sequence++
      return {sequence:local.sequence,kind:local.kind}
    }},
    files:{async invoke(command,args){
      files.push({command,...args})
      if(command==="rdp_file_clipboard_prepare")return options.prepare ? options.prepare(args) : fileOffer
      if(publish)return publish(args)
      return {offerId:args.offerId,direction:args.direction,
        status:args.direction==="toRemote"?"offered":"clipboardReady"}
    }},
  },{desktop,preferences:protocol.sharingDefaults(),host:{has_password:true},setTimeout:options.setTimeout,now:options.now})
  ui.rdp.capabilities=async()=>({...nativeCaps,...fileV1,clipboardBoundaryV1:true,textClipboard:true,clipboardDirections:true,
    textClipboardSyncV1:options.sync})
  await ui.mounted()
  if(options.automatic){
    assert.deepEqual([...ui.automaticKeys.value].sort(),Object.keys(options.automatic).sort())
  }else{
    assert.equal(ui.phase.value,"credentials")
    assert.equal(ui.automaticKeys.value.length,0)
    ui.automaticChoice.value=consent
    await ui.login()
  }
  ui.ws.onopen()
  ui.ws.event("ready",size)
  ui.onSynced(true)
  ui.ws.event("capabilities",{...fileSignals,textClipboard:true})
  await new Promise(resolve=>setImmediate(resolve))
  return {ui,local,calls,files,desktop}
}

async function syncedClipboard(options={}){
  const state=await boundaryHome(true,undefined,{sync:true,...options})
  const {ui,local,calls}=state
  let pastes=0
  return {...state,tick:()=>new Promise(resolve=>setImmediate(resolve)),
    hint:()=>ui.ws.event("localClipboardChanged",{}),
    copy(text){Object.assign(local,{kind:"text",sequence:local.sequence+1,text});this.hint()},
    paste(valid=()=>true){assert.equal(ui.deferPaste(()=>pastes++,valid),true)},
    count:()=>pastes,
    ack:(id,ok=true)=>ui.ws.event("textPublished",{id,ok}),
    sent:()=>ui.ws.sent.slice(1).map(m=>[m.type,m.payload]),
    reads:()=>calls.filter(c=>c.action==="read").map(c=>c.sequence),
    writes:()=>calls.filter(c=>c.action==="write").map(c=>[c.sequence,c.text])}
}

test("first online and keyboard tab return restore the active picture without stealing editors or dialogs",async()=>{
  const ui=setup(false,true,true,false,{})
  let focused=0
  ui.root.value={}
  ui.doc.activeElement=ui.doc.body={}
  ui.screen.value.focusInput=()=>focused++
  const tick=()=>new Promise(resolve=>setImmediate(resolve))
  await ui.start(true)
  await tick()
  assert.equal(focused,1)
  async function returnTab(){
    ui.props.active=ui.props.selected=false
    await tick()
    ui.props.active=ui.props.selected=true
    await tick()
  }
  await returnTab()
  assert.equal(focused,2)
  ui.doc.activeElement={tagName:"INPUT",getClientRects:()=>[{}]}
  await returnTab()
  assert.equal(focused,2)
  ui.doc.activeElement=ui.doc.body
  ui.props.obstructed=true
  await returnTab()
  assert.equal(focused,2)
  ui.doc.hasFocus=()=>false
  ui.props.obstructed=false
  await returnTab()
  assert.equal(focused,2)
  ui.unmount()
})

test("desktop text sync canceled menu keeps first explicit paste available with both grants",async()=>{
  const s=await syncedClipboard()
  s.ui.remoteMenu()
  s.paste()
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"local"}]])
  assert.equal(s.count(),0)
  s.ack(1)
  await s.tick()
  assert.equal(s.count(),1)
  s.ui.remoteMenu()
  s.ui.ws.event("clipboard",{text:"remote"})
  await s.tick()
  s.paste()
  await s.tick()
  assert.equal(s.count(),2)
  assert.deepEqual(s.reads(),[1])
  assert.deepEqual(s.writes(),[[1,"remote"]])
  s.ui.unmount()
})

test("desktop text sync automatic outbound preserves manual inbound panel and copy confirmation",async()=>{
  const s=await syncedClipboard({automatic:{toRemote:true}})
  s.ui.ws.event("clipboard",{text:"panel"})
  assert.equal(s.ui.inbound.value,"panel")
  s.ui.beginCopy()
  s.ui.ws.event("clipboard",{text:"shortcut"})
  assert.equal(s.ui.copyOffer.value.text,"shortcut")
  assert.equal(s.ui.inbound.value,"shortcut")
  assert.deepEqual(s.writes(),[])
  s.copy("out")
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"out"}]])
  s.ui.unmount()
})

test("desktop text sync manual outbound and shortcuts work with automatic inbound or no automatic directions",async()=>{
  for(const automatic of [{fromRemote:true},{fromRemote:true,fileToRemote:true},{}]){
    const s=await syncedClipboard({automatic})
    const {ui}=s
    Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:true})
    assert.equal(ui.deferPaste(()=>assert.fail("manual paste deferred")),false)
    ui.pasteGesture({types:["text/plain"],files:[],getData:()=>"keys"})
    ui.ws.event("textPasteReady",{id:1})
    ui.ws.event("textPasteResult",{id:1,ok:true})
    ui.panel.value="clipboard"
    ui.outbound.value="manual"
    ui.sendText()
    assert.deepEqual(s.sent(),[["textPaste",{id:1,text:"keys",confirm:true}],["textPasteCommit",{id:1}],["clipboard",{text:"manual"}]])
    ui.ws.event("clipboard",{text:"received"})
    await s.tick()
    if(automatic.fromRemote)assert.deepEqual(s.writes(),[[1,"received"]])
    else {
      assert.equal(ui.inbound.value,"received")
      ui.panel.value=""
      ui.beginCopy()
      ui.ws.event("clipboard",{text:"again"})
      assert.equal(ui.copyOffer.value.text,"again")
      assert.deepEqual(s.calls,[])
    }
    assert.deepEqual(s.reads(),[])
    ui.unmount()
  }
})

test("Windows source replay preserves one immediate paste across either activation order without restoring a body",async()=>{
  for(const order of ["early","after","late"]){
    const pending=Promise.withResolvers()
    let activations=0
    const s=await syncedClipboard({automatic:{toRemote:true},activity:(_,args)=>
      args.action==="activate" && ++activations===2 ? pending.promise : true})
    const {ui}=s
    ui.ws.event("remoteTextOffer",{sequence:1})
    ui.ws.event("clipboard",{text:"B"})
    assert.equal(ui.inbound.value,"B")
    ui.props.selected=false
    assert.equal(ui.inbound.value,"")
    ui.props.selected=true
    s.paste()
    await s.tick()
    assert.equal(s.count(),0)
    if(order==="early")ui.ws.event("remoteTextOffer",{sequence:1})
    const snapshot=Promise.withResolvers()
    if(order==="after")s.local.snapshot=snapshot.promise
    pending.resolve(true)
    await s.tick()
    if(order!=="early"){
      assert.equal(s.count(),order==="late"?1:0)
      delete s.local.snapshot
      ui.ws.event("remoteTextOffer",{sequence:1})
      await s.tick()
      assert.equal(s.count(),1)
      snapshot.resolve({sequence:1,kind:"text"})
    }
    await s.tick()
    assert.equal(s.count(),1,order)
    assert.deepEqual(s.reads(),[])
    assert.deepEqual(s.sent(),[])
    assert.equal(ui.inbound.value,"")
    assert.equal(ui.copyOffer.value,undefined)
    ui.panel.value="clipboard"
    await ui.clip(false)
    assert.equal(s.calls.some(c=>c.action==="manualWrite"),false)
    ui.panel.value=""
    s.copy("new local")
    await s.tick()
    ui.ws.event("remoteTextOffer",{sequence:1})
    s.paste()
    await s.tick()
    assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"new local"}]])
    assert.equal(s.count(),1)
    s.ack(1)
    await s.tick()
    assert.equal(s.count(),2)
    ui.unmount()
  }
})

test("Windows source replay keeps manual confirmation bound through DX12 redraw and checks before writing",async()=>{
  const actions=[]
  const s=await syncedClipboard({automatic:{toRemote:true},activity:(_,args)=>{actions.push(args.action);return true}})
  const {ui}=s
  ui.beginCopy()
  ui.ws.event("remoteTextOffer",{sequence:1})
  ui.ws.event("clipboard",{text:"B"})
  const serial=ui.copyOffer.value.serial
  ui.onSynced(false)
  await ui.confirmCopy(serial)
  await s.tick()
  assert.equal(ui.copyOffer.value.serial,serial)
  assert.equal(ui.inbound.value,"B")
  assert.deepEqual(actions,["activate"])
  assert.equal(s.calls.some(c=>c.action==="manualWrite"),false)
  ui.onSynced(true)
  await s.tick()
  await ui.confirmCopy(serial)
  await ui.confirmCopy(serial)
  assert.deepEqual(actions,["activate"])
  assert.deepEqual(s.calls.filter(c=>c.action==="manualWrite").map(c=>[c.sequence,c.text]),[[1,"B"]])
  assert.deepEqual(s.sent(),[])
  ui.unmount()
})

test("Windows source replay clears confirmation during redraw on focus loss, pane change, handoff or revocation",async()=>{
  for(const reason of ["blur","pane","handoff","revoke"]){
    const actions=[]
    const s=await syncedClipboard({automatic:{toRemote:true},activity:(_,args)=>{actions.push(args.action);return true}})
    const {ui}=s
    ui.beginCopy()
    ui.ws.event("remoteTextOffer",{sequence:1})
    ui.ws.event("clipboard",{text:"B"})
    const serial=ui.copyOffer.value.serial
    ui.onSynced(false)
    if(reason==="blur"){ui.doc.hasFocus=()=>false;ui.events.dispatchEvent(new Event("blur"))}
    if(reason==="pane")ui.props.selected=false
    if(reason==="handoff")ui.pairing.value=true
    if(reason==="revoke")ui.fromRemote.value=false
    assert.equal(ui.inbound.value,"",reason)
    assert.equal(ui.copyOffer.value,undefined,reason)
    await s.tick()
    assert.deepEqual(actions,["activate","deactivate"],reason)
    ui.onSynced(true)
    await ui.confirmCopy(serial)
    assert.equal(s.calls.some(c=>c.action==="manualWrite"),false)
    ui.unmount()
  }
})

test("Windows pending frame restores immediate V once with or without source before or after IPC",async()=>{
  for(const remote of [true,false])for(const early of [true,false]){
    const s=await syncedClipboard({automatic:{toRemote:true}})
    const {ui,local}=s
    ui.props.selected=false
    const response=Promise.withResolvers()
    local.snapshot=response.promise
    ui.props.selected=true
    s.paste()
    await s.tick()
    const ready=()=>ui.ws.event("textFrameReady",{generation:1})
    if(!early){
      response.resolve({pendingFrame:true})
      await s.tick()
    }
    const before=s.calls.length
    ui.ws.event("textFrameReady",{generation:2})
    ui.ws.event("textFrameReady",{generation:1,extra:1})
    ui.ws.event("textFrameReady",{generation:1},2)
    await s.tick()
    assert.equal(s.calls.length,before)
    assert.deepEqual(s.reads(),[])
    assert.equal(s.count(),0)
    if(remote)ui.ws.event("remoteTextOffer",{sequence:1})
    delete local.snapshot
    ready()
    ready()
    if(early)response.resolve({pendingFrame:true})
    await s.tick()
    assert.deepEqual(s.reads(),remote?[]:[1])
    assert.deepEqual(s.sent(),remote?[]:[["textPublish",{id:1,text:"local"}]])
    assert.equal(s.count(),remote?1:0)
    if(!remote)s.ack(1)
    await s.tick()
    const done=s.calls.length
    ready()
    await s.tick()
    assert.equal(s.calls.length,done)
    assert.equal(s.count(),1)
    assert.equal(ui.inbound.value,"")
    ui.unmount()
  }
})

test("Windows pending frame retains early readiness until V and discards a timed out IPC reply",async()=>{
  for(const timeout of [false,true]){
    const timers=[]
    const s=await syncedClipboard({automatic:{toRemote:true},setTimeout(fn,ms){if(ms===5000)timers.push(fn);return 0}})
    const response=Promise.withResolvers()
    s.local.snapshot=response.promise
    s.hint()
    await s.tick()
    s.ui.ws.event("textFrameReady",{generation:1})
    const before=s.calls.length
    s.paste()
    if(timeout)timers.at(-1)()
    delete s.local.snapshot
    response.resolve({pendingFrame:true})
    await s.tick()
    if(timeout)assert.equal(s.calls.length,before)
    assert.deepEqual(s.reads(),timeout?[]:[1])
    assert.equal(s.count(),0)
    s.ack(1)
    await s.tick()
    assert.equal(s.count(),timeout?0:1)
    s.ui.unmount()
  }
})

test("Windows pending frame cancels stale gestures and rejects malformed or repeated waits",async()=>{
  for(const mode of ["timeout","focus","pane","handoff","revoke","key","malformed","repeat"]){
    const timers=[]
    const s=await syncedClipboard({automatic:{toRemote:true},setTimeout(fn,ms){if(ms===5000)timers.push(fn);return 0}})
    const {ui,local}=s
    let valid=true
    local.snapshot=mode==="malformed"?{pendingFrame:true,sequence:1}:{pendingFrame:true}
    s.paste(()=>valid)
    await s.tick()
    const before=s.calls.length
    if(mode==="timeout")timers.at(-1)()
    if(mode==="focus"){ui.doc.hasFocus=()=>false;ui.events.dispatchEvent(new Event("blur"))}
    if(mode==="pane")ui.props.selected=false
    if(mode==="handoff")ui.pairing.value=true
    if(mode==="revoke")ui.toRemote.value=false
    if(mode==="key")valid=false
    if(mode!=="repeat")delete local.snapshot
    ui.ws.event("textFrameReady",{generation:1})
    await s.tick()
    ui.ws.event("textFrameReady",{generation:1})
    await s.tick()
    assert.equal(s.calls.length,before+(mode==="repeat"?1:0),mode)
    assert.deepEqual(s.reads(),[])
    assert.deepEqual(s.sent(),[])
    assert.equal(s.count(),0)
    ui.unmount()
  }
})

test("Windows clipboard lease isolates manual split panes and rejects late activation and old generation",async()=>{
  const events=[],pending=Promise.withResolvers()
  let delay=false
  const activity=(command,args)=>{
    events.push({command,...args})
    return delay && args.action==="activate" ? pending.promise : true
  }
  const a=await syncedClipboard({automatic:{},activity})
  a.ui.ws.event("clipboard",{text:"A"})
  assert.equal(a.ui.inbound.value,"A")
  a.ui.props.selected=false
  assert.equal(a.ui.inbound.value,"")
  const b=await syncedClipboard({automatic:{},activity})
  a.ui.ws.event("clipboard",{text:"background"})
  b.ui.ws.event("clipboard",{text:"wrong generation"},2)
  assert.equal(a.ui.inbound.value,"")
  assert.equal(b.ui.inbound.value,"")
  b.ui.ws.event("clipboard",{text:"B"})
  assert.equal(b.ui.inbound.value,"B")
  b.ui.props.active=false
  delay=true
  a.ui.props.selected=true
  await a.tick()
  a.ui.props.selected=false
  pending.resolve(true)
  await a.tick()
  a.ui.ws.event("clipboard",{text:"late"})
  assert.equal(a.ui.inbound.value,"")
  assert.equal(b.ui.inbound.value,"")
  assert.deepEqual(events.map(e=>e.action),["activate","deactivate","activate","deactivate","activate","deactivate"])
  assert.notEqual(events[0].viewId,events[2].viewId)
  for(let i=0;i<events.length;i+=2){
    assert.deepEqual(events[i+1],{...events[i],action:"deactivate"})
    assert.equal(events[i].command,"rdp_clipboard_boundary")
    assert.deepEqual(Object.keys(events[i]).sort(),["action","command","controlToken","generation","sid","viewId"])
  }
  assert.deepEqual([...a.calls,...b.calls],[])
  a.ui.unmount()
  b.ui.unmount()
})

test("Windows clipboard lease accepts early format before activation ACK and ignores retired body",async()=>{
  const pending=Promise.withResolvers()
  const s=await syncedClipboard({automatic:{toRemote:true},activity:(_,args)=>args.action==="activate"?pending.promise:true})
  s.ui.ws.event("remoteTextOffer",{sequence:1})
  s.ui.ws.event("clipboard",{text:"early"})
  assert.equal(s.ui.inbound.value,"")
  s.paste()
  pending.resolve(true)
  await s.tick()
  assert.equal(s.ui.inbound.value,"early")
  assert.equal(s.count(),1)
  assert.deepEqual(s.reads(),[])
  assert.deepEqual(s.sent(),[])
  s.copy("new")
  await s.tick()
  s.ui.ws.event("remoteTextOffer",{sequence:1})
  s.ui.ws.event("clipboard",{text:"late"})
  assert.equal(s.ui.inbound.value,"")
  s.paste()
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"new"}]])
  assert.equal(s.count(),1)
  s.ack(1)
  await s.tick()
  assert.equal(s.count(),2)
  assert.deepEqual(s.writes(),[])
  s.ui.unmount()
})

test("Windows clipboard lease distinguishes canceled menu from format before manual body and delayed ACK",async()=>{
  const first=await syncedClipboard({automatic:{toRemote:true}})
  first.ui.remoteMenu()
  first.ui.ws.event("remoteTextOffer",{sequence:1})
  first.paste()
  await first.tick()
  assert.equal(first.count(),1)
  assert.deepEqual(first.reads(),[])
  assert.deepEqual(first.sent(),[])
  assert.equal(first.ui.inbound.value,"")
  first.ui.ws.event("clipboard",{text:"B"})
  assert.equal(first.ui.inbound.value,"B")
  first.ui.unmount()
  const s=await syncedClipboard({automatic:{toRemote:true}})
  s.ui.remoteMenu()
  for(const payload of [{sequence:0},{sequence:"1"},{sequence:1,text:"bad"}])
    s.ui.ws.event("remoteTextOffer",payload)
  s.paste()
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"local"}]])
  s.ack(1)
  await s.tick()
  assert.equal(s.count(),1)
  s.copy("A")
  await s.tick()
  s.ui.remoteMenu()
  s.ui.ws.event("remoteTextOffer",{sequence:2})
  s.paste()
  s.ack(2)
  await s.tick()
  assert.equal(s.count(),2)
  assert.deepEqual(s.reads(),[1,2])
  assert.equal(s.ui.inbound.value,"")
  s.ui.ws.event("clipboard",{text:"B"})
  assert.equal(s.ui.inbound.value,"B")
  assert.deepEqual(s.writes(),[])
  assert.equal(s.sent().length,2)
  s.ui.unmount()
})

test("Windows clipboard lease marks both manual writes own and republishes user copies of identical text",async()=>{
  for(const panel of [true,false]){
    const s=await syncedClipboard({automatic:{toRemote:true}})
    if(!panel)s.ui.beginCopy()
    s.ui.ws.event("remoteTextOffer",{sequence:1})
    s.ui.ws.event("clipboard",{text:"same"})
    if(panel){
      s.ui.panel.value="clipboard"
      await s.ui.clip(false)
      s.ui.panel.value=""
    }else await s.ui.confirmCopy(s.ui.copyOffer.value.serial)
    s.hint()
    await s.tick()
    assert.deepEqual(s.calls.filter(c=>c.action==="manualWrite").map(c=>[c.sequence,c.text]),[[1,"same"]])
    assert.equal(s.local.kind,"own")
    assert.deepEqual(s.sent(),[])
    assert.deepEqual(s.writes(),[])
    assert.equal(s.desktop.automatic.fromRemote,false)
    s.copy("same")
    await s.tick()
    assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"same"}]])
    s.ui.unmount()
  }
})

test("desktop text sync publishes on change without mouse or V, reuses only the exact format ACK",async()=>{
  const s=await syncedClipboard()
  const text="中文\r\nsecond line"
  assert.deepEqual(s.reads(),[])
  assert.deepEqual(s.sent(),[])
  s.copy(text)
  s.hint()
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text}]])
  assert.deepEqual(s.reads(),[2])
  assert.equal(s.count(),0)
  s.ack(1)
  await s.tick()
  assert.equal(s.count(),0)
  s.paste()
  await s.tick()
  assert.equal(s.count(),1)
  s.copy(text)
  s.paste()
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text}],["textPublish",{id:2,text}]])
  s.ack(1)
  s.ui.ws.event("textPublished",{id:2,ok:true,extra:true})
  s.ui.ws.event("textPublished",{id:2,ok:true},2)
  await s.tick()
  assert.equal(s.count(),1)
  s.ack(2)
  s.ack(2)
  await s.tick()
  assert.equal(s.count(),2)
  assert.deepEqual(s.reads(),[2,3])
  assert.equal(s.sent().length,2)
  s.ui.unmount()
})

test("desktop text sync only publishes preconnection text on explicit V and retires stale gestures",async()=>{
  for(const mode of ["success","failure","key","timeout","blur","revoke","newer","handover","tab","remote"]){
    const timers=[]
    const s=await syncedClipboard({setTimeout(fn,ms){if(ms===5000)timers.push(fn);return 0}})
    const {ui}=s
    s.hint()
    await ui.pictureBoundary("enter")
    await ui.pictureBoundary("leave")
    await s.tick()
    assert.deepEqual(s.reads(),[])
    let valid=true
    s.paste(()=>valid)
    await s.tick()
    assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"local"}]],mode)
    if(mode==="failure")s.ack(1,false)
    if(mode==="key")valid=false
    if(mode==="timeout")timers.at(-1)()
    if(mode==="blur"){ui.doc.hasFocus=()=>false;ui.events.dispatchEvent(new Event("blur"))}
    if(mode==="revoke")s.desktop.automatic.toRemote=false
    if(mode==="newer")s.copy("replacement")
    if(mode==="handover")ui.pairing.value=true
    if(mode==="tab")ui.props.selected=false
    if(mode==="remote")ui.beginCopy()
    s.ack(1)
    await s.tick()
    s.ack(2)
    await s.tick()
    assert.equal(s.count(),mode==="success"?1:0,mode)
    assert.deepEqual(s.sent().map(([type])=>type),mode==="newer"?["textPublish","textPublish"]:["textPublish"])
    ui.unmount()
  }
})

test("desktop text sync defers to menu copies and rejects changed formats at ACK",async()=>{
  const s=await syncedClipboard()
  s.ui.fromRemote.value=false
  await s.tick()
  s.ui.remoteMenu()
  s.paste()
  await s.tick()
  assert.equal(s.count(),1)
  assert.deepEqual(s.reads(),[])
  s.copy("next")
  s.paste()
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"next"}]])
  s.local.kind="other"
  s.ack(1)
  await s.tick()
  assert.equal(s.count(),1)
  s.ui.unmount()
})

test("desktop text sync relies on native empty clipboard check and preserves non-text data",async()=>{
  const s=await syncedClipboard()
  Object.assign(s.local,{sequence:2,kind:"other",empty:true})
  s.hint()
  await s.tick()
  s.ui.ws.event("clipboard",{text:"first"})
  await s.tick()
  assert.equal(s.local.kind,"own")
  assert.equal(s.local.sequence,3)
  Object.assign(s.local,{sequence:4,kind:"other",empty:false})
  s.hint()
  await s.tick()
  s.ui.ws.event("clipboard",{text:"blocked"})
  await s.tick()
  assert.equal(s.local.kind,"other")
  assert.equal(s.local.sequence,4)
  assert.deepEqual(s.sent(),[])
  s.ui.unmount()
})

test("desktop text sync writes each remote copy, avoids loopback and protects newer non-text formats",async()=>{
  const s=await syncedClipboard()
  const {ui,local}=s
  for(const text of ["同文","同文","三\n四"])ui.ws.event("clipboard",{text})
  await s.tick()
  s.hint()
  await s.tick()
  assert.deepEqual(s.writes(),[[1,"同文"],[2,"同文"],[3,"三\n四"]])
  assert.deepEqual(s.reads(),[])
  assert.deepEqual(s.sent(),[])
  assert.equal(ui.copyOffer.value,undefined)
  s.paste()
  await s.tick()
  assert.equal(s.count(),1)
  for(const kind of ["files","other"]){
    local.sequence++
    local.kind=kind
    ui.ws.event("clipboard",{text:"must not overwrite"})
    await s.tick()
  }
  assert.equal(s.writes().length,3)
  s.copy("fresh")
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"fresh"}]])
  ui.unmount()
})

test("desktop text sync preserves remote priority without incoming grant and resumes on fresh local copy",async()=>{
  const s=await syncedClipboard()
  const {ui}=s
  ui.fromRemote.value=false
  await s.tick()
  ui.beginCopy()
  ui.ws.event("clipboard",{text:"B"})
  s.paste()
  await s.tick()
  assert.equal(s.count(),1)
  assert.deepEqual(s.writes(),[])
  assert.deepEqual(s.reads(),[])
  s.copy("new local")
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"new local"}]])
  ui.toRemote.value=false
  s.copy("denied")
  await s.tick()
  assert.deepEqual(s.reads(),[2])
  ui.unmount()
})

test("desktop text sync ignores background events and checks the focused clipboard on return",async()=>{
  const s=await syncedClipboard()
  const {ui,calls}=s
  ui.doc.hasFocus=()=>false
  ui.events.dispatchEvent(new Event("blur"))
  const before=calls.length
  s.copy("outside")
  ui.ws.event("clipboard",{text:"background"})
  await s.tick()
  assert.equal(calls.length,before)
  ui.doc.hasFocus=()=>true
  ui.events.dispatchEvent(new Event("focus"))
  await s.tick()
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"outside"}]])
  ui.props.selected=false
  s.copy("another session")
  ui.ws.event("clipboard",{text:"hidden"})
  ui.props.selected=true
  await s.tick()
  assert.deepEqual(s.reads(),[2])
  assert.deepEqual(s.writes(),[])
  ui.unmount()
})

test("desktop text sync retires delayed reads, stale snapshots and ACKs on control transfer",async()=>{
  const s=await syncedClipboard()
  const {ui:home,desktop}=s
  const pending=Promise.withResolvers()
  s.local.pending=pending.promise
  s.copy("retired")
  await s.tick()
  assert.deepEqual(s.reads(),[2])
  const seen=[]
  let sequence=2
  const guest=setup(true,true,true,true,{boundary:{async invoke(_,args){
    seen.push(args)
    return {kind:"text",sequence,...(args.action==="read"?{text:"guest"}:{})}
  }}},{desktop,preferences:protocol.sharingDefaults()})
  guest.rdp.capabilities=home.rdp.capabilities
  home.move()
  await guest.mounted()
  await home.open.approve(home.port,guest.target)
  guest.port.onmessage({data:home.messages[0]})
  guest.ws.onopen()
  guest.ws.event("ready",ready)
  guest.ack()
  guest.ws.event("localClipboardChanged",{})
  pending.resolve({kind:"text",sequence:2,text:"retired"})
  await s.tick()
  assert.deepEqual(seen,[])
  assert.equal(s.sent().some(([type])=>type==="textPublish"),false)
  guest.ws.event("ownership",{...grant,textToRemote:true,textFromRemote:true},2)
  guest.ws.event("capabilities",{textClipboard:true},2)
  await s.tick()
  assert.deepEqual(seen.map(a=>a.action),["snapshot"])
  sequence++
  guest.ws.event("localClipboardChanged",{},1)
  guest.ws.event("localClipboardChanged",{text:"not a hint"},2)
  await s.tick()
  assert.equal(seen.length,1)
  guest.ws.event("localClipboardChanged",{},2)
  await s.tick()
  assert.deepEqual(guest.ws.sent.filter(m=>m.type==="textPublish").map(m=>m.payload),[{id:65536,text:"guest"}])
  assert.ok(seen.every(a=>a.generation===2 && a.controlToken==="new"))
  let count=0
  guest.deferPaste(()=>count++)
  guest.ws.event("textPublished",{id:65536,ok:true},1)
  await s.tick()
  assert.equal(count,0)
  guest.ws.event("textPublished",{id:65536,ok:true},2)
  await s.tick()
  assert.equal(count,1)
  guest.unmount()
  home.unmount()
})

test("desktop text sync protects a newer local sequence while a remote snapshot is pending",async()=>{
  const s=await syncedClipboard()
  const snapshot=Promise.withResolvers()
  s.local.snapshot=snapshot.promise
  s.ui.ws.event("clipboard",{text:"older"})
  await s.tick()
  delete s.local.snapshot
  s.copy("newer")
  await s.tick()
  snapshot.resolve({kind:"text",sequence:1})
  await s.tick()
  assert.deepEqual(s.writes(),[])
  assert.deepEqual(s.sent(),[["textPublish",{id:1,text:"newer"}]])
  s.ui.unmount()
})

test("desktop text sync keeps files on their own offer path and requires both desktop capabilities",async()=>{
  const s=await syncedClipboard()
  Object.assign(s.local,{sequence:2,kind:"files"})
  s.hint()
  const enter=s.ui.pictureBoundary("enter")
  s.paste()
  await enter
  await s.tick()
  assert.equal(s.count(),1)
  assert.deepEqual(s.files.map(c=>c.command),["rdp_file_clipboard_prepare","rdp_file_clipboard_commit"])
  assert.deepEqual(s.sent(),[])
  assert.deepEqual(s.reads(),[])
  s.ui.unmount()
  const manual=await boundaryHome(false,undefined,{sync:true})
  manual.ui.ws.event("localClipboardChanged",{})
  await s.tick()
  assert.deepEqual(manual.calls,[])
  manual.ui.unmount()
  const partial=await syncedClipboard()
  partial.ui.caps.value.clipboardBoundaryV1=false
  const count=partial.calls.length
  partial.copy("not authorized")
  await partial.tick()
  assert.equal(partial.calls.length,count)
  assert.deepEqual(partial.sent(),[])
  partial.ui.unmount()
  for(const locale of [zh,en])assert.ok(locale.syncHint && locale.syncFailed)
})

test("legacy grants need consent, new local text crosses once, remote text waits for exit and own writes never loop",async()=>{
  const manual=await boundaryHome(false)
  await manual.ui.pictureBoundary("enter")
  assert.deepEqual(manual.calls,[])
  manual.ui.unmount()
  const {ui,local,calls}=await boundaryHome()
  assert.deepEqual(ui.automaticKeys.value,protocol.sharingKeys)
  await ui.pictureBoundary("enter")
  await ui.pictureBoundary("leave")
  local.sequence++
  await ui.pictureBoundary("enter")
  await ui.pictureBoundary("enter")
  assert.deepEqual(ui.ws.sent.filter(m=>m.type==="clipboard").map(m=>m.payload),[{text:"local"}])
  ui.ws.event("clipboard",{text:"local"})
  ui.beginCopy()
  ui.ws.event("clipboard",{text:"remote"})
  assert.equal(ui.copyOffer.value,undefined)
  assert.equal(calls.some(c=>c.action==="write"),false)
  await ui.pictureBoundary("leave")
  ui.ws.event("clipboard",{text:"late"})
  await ui.pictureBoundary("leave")
  await ui.pictureBoundary("enter")
  assert.deepEqual(calls.filter(c=>c.action==="write").map(c=>[c.text,c.sequence]),[["remote",2]])
  assert.equal(calls.filter(c=>c.action==="read").length,1)
  assert.ok(calls.every(c=>c.command==="rdp_clipboard_boundary"&&c.generation===1&&c.controlToken==="old"))
  ui.unmount()
})

test("the guest establishes a fresh baseline only after ownership and uses only granted directions",async()=>{
  const {ui:home,desktop}=await boundaryHome()
  const seen=[]
  const guest=setup(true,true,true,true,{boundary:{async invoke(_,args){
    seen.push(args)
    return {kind:"text",sequence:seen.length}
  }}},{desktop,preferences:protocol.sharingDefaults()})
  guest.rdp.capabilities=home.rdp.capabilities
  home.move()
  await guest.mounted()
  await home.open.approve(home.port,guest.target)
  guest.port.onmessage({data:home.messages[0]})
  guest.ws.onopen()
  guest.ws.event("ready",ready)
  guest.ack()
  await guest.pictureBoundary("enter")
  assert.deepEqual(seen,[])
  guest.ws.event("ownership",{...grant,textToRemote:false,textFromRemote:true},2)
  guest.ws.event("capabilities",{textClipboard:true},2)
  await new Promise(resolve=>setImmediate(resolve))
  await guest.pictureBoundary("enter")
  assert.deepEqual(guest.automaticKeys.value,["fromRemote"])
  assert.deepEqual(seen.map(a=>[a.action,a.generation,a.controlToken]),[["snapshot",2,"new"],["snapshot",2,"new"]])
  guest.unmount()
  home.unmount()
})

test("a local copy made during the visit wins over a remote update",async()=>{
  const {ui,local,calls}=await boundaryHome()
  await ui.pictureBoundary("enter")
  ui.ws.event("clipboard",{text:"new"})
  local.sequence++
  await ui.pictureBoundary("leave")
  assert.equal(calls.at(-1).sequence,1)
  assert.equal(local.kind,"text")
  assert.equal(ui.notice.value,"rdp.autoFailed")
  ui.unmount()
})

test("a retired read cannot send after a panel, loss of focus, revocation or handover",async()=>{
  for(const stop of [
    ({ui})=>{ui.toggle("clipboard");ui.toggle("")},
    ({ui})=>{ui.doc.hasFocus=()=>false;ui.events.dispatchEvent(new Event("blur"))},
    ({desktop})=>{desktop.automatic.toRemote=false},
    ({ui})=>{ui.pairing.value=true;ui.pairing.value=false},
    ({local})=>{local.sequence++},
  ]){
    const fixture=await boundaryHome()
    const {ui,local,calls}=fixture
    const late=Promise.withResolvers()
    local.sequence=2
    const run=ui.pictureBoundary("enter")
    local.pending=late.promise
    await new Promise(resolve=>setImmediate(resolve))
    assert.equal(calls.at(-1).action,"read")
    stop(fixture)
    late.resolve({sequence:2,kind:"text",text:"retired"})
    await run
    assert.equal(ui.ws.sent.some(m=>m.type==="clipboard"),false)
    ui.unmount()
  }
})

test("immediate Explorer paste waits for the exact current offer and never replays after interruption",async()=>{
  for(const mode of ["snapshot","commit","blur","changed","expired","bad","revoked","panel","handover"]){
    const pending=Promise.withResolvers()
    const {ui,local,files,desktop}=await boundaryHome(true,()=>pending.promise)
    Object.assign(local,{kind:"files",sequence:2})
    let count=0
    const operation=ui.pictureBoundary("enter")
    const press=()=>assert.equal(ui.deferPaste(()=>count++),true)
    if(mode==="snapshot")press()
    await new Promise(resolve=>setImmediate(resolve))
    assert.equal(ui.fileState.value.stage,"committing")
    if(mode!=="snapshot")press()
    assert.equal(count,0)
    if(mode==="blur"){ui.doc.hasFocus=()=>false;ui.events.dispatchEvent(new Event("blur"))}
    if(mode==="changed")local.sequence++
    if(mode==="expired")ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason:"expired"})
    if(mode==="revoked")desktop.automatic.fileToRemote=false
    if(mode==="panel")ui.toggle("files")
    if(mode==="handover")ui.pairing.value=true
    pending.resolve({offerId:mode==="bad"?"0".repeat(32):fileOffer.offerId,direction:"toRemote",status:"offered"})
    await operation
    assert.equal(count,mode==="snapshot"||mode==="commit"?1:0,mode)
    assert.equal(files.length,2)
    if(mode==="blur")assert.equal(ui.fileState.value.stage,"offered")
    if(mode==="expired")assert.equal(ui.fileState.value.stage,"expired")
    if(mode==="bad"){
      assert.equal(ui.notice.value,"rdp.filePublishFailed")
      press()
      assert.equal(count,0)
    }
    ui.unmount()
  }
})

test("same file sequence after failure, cancellation or stale publication cannot paste earlier A",async()=>{
  for(const mode of ["prepare","bad","canceled","expired","revoked","late","source","success"]){
    const pending=Promise.withResolvers()
    const a="a".repeat(32),b="b".repeat(32)
    const {ui,local,files,desktop}=await boundaryHome(true,args=>args.offerId===a?
      {offerId:a,direction:"toRemote",status:"offered"}:pending.promise,{
      prepare:args=>args.sequence===3 && mode==="prepare"?null:{...fileOffer,offerId:args.sequence===2?a:b},
    })
    Object.assign(local,{kind:"files",sequence:2})
    await ui.pictureBoundary("enter")
    assert.equal(ui.fileState.value.offer.offerId,a)
    assert.equal(ui.fileState.value.localSequence,2)
    await ui.pictureBoundary("leave")
    local.sequence=3
    const publishing=ui.pictureBoundary("enter")
    let count=0
    const press=()=>assert.equal(ui.deferPaste(()=>count++),true,mode)
    press()
    await new Promise(resolve=>setImmediate(resolve))
    if(mode==="late")await ui.pictureBoundary("cancel")
    if(mode==="canceled")ui.ws.event("fileClipboardEnded",{offerId:b,reason:"canceled"})
    pending.resolve({offerId:mode==="bad"?a:b,direction:"toRemote",status:"offered"})
    await publishing
    const initial=["expired","revoked","source","success"].includes(mode)?1:0
    assert.equal(count,initial,mode)
    await ui.pictureBoundary("cancel")
    if(mode==="expired")ui.ws.event("fileClipboardEnded",{offerId:b,reason:"expired"})
    if(mode==="revoked")desktop.automatic.fileToRemote=false
    if(mode==="source")local.kind="own"
    const again=ui.pictureBoundary("enter")
    press()
    await again
    press()
    await new Promise(resolve=>setImmediate(resolve))
    assert.equal(count,initial+(mode==="success"?2:0),mode)
    assert.equal(files.filter(c=>c.command==="rdp_file_clipboard_prepare").length,2)
    assert.equal(ui.ws.sent.some(m=>m.type==="key"),false)
    ui.unmount()
  }
})

test("dismissed or expired remote menu cannot bypass a failed file replacement on reentry",async()=>{
  for(const evidence of ["none","text","files"]){
    let now=100,raw=0
    const {ui,local,calls,files}=await boundaryHome(true,undefined,{
      now:()=>now,prepare:args=>args.sequence===2?fileOffer:null,
    })
    Object.assign(local,{sequence:2,kind:"files"})
    await ui.pictureBoundary("enter")
    assert.equal(ui.fileState.value.stage,"offered")
    await ui.pictureBoundary("leave")
    local.sequence=3
    await ui.pictureBoundary("enter")
    assert.equal(ui.fileState.value.stage,"empty")
    await ui.pictureBoundary("leave")
    await ui.pictureBoundary("enter")
    const press=()=>ui.deferPaste(()=>raw++)
    const before=calls.length
    ui.remoteMenu()
    ui.ws.event("capabilities",fileSignals)
    assert.equal(press(),true)
    now+=10000
    assert.equal(press(),true)
    ui.ws.event("capabilities",fileSignals)
    assert.equal(press(),true)
    ui.remoteMenu()
    if(evidence==="text")ui.ws.event("clipboard",{text:"remote B"})
    if(evidence==="files"){
      ui.ws.event("capabilities",{fileClipboardFromRemote:"unknown"})
      ui.ws.event("capabilities",fileSignals)
    }
    assert.equal(press(),evidence==="none")
    assert.equal(raw,0)
    assert.equal(calls.length,before)
    assert.equal(files.filter(c=>c.command==="rdp_file_clipboard_prepare").length,2)
    ui.unmount()
  }
})

test("file paste revalidates receipt and clipboard sequence after entering and before dispatch",async()=>{
  for(const mode of ["changed","ended","revoked","peer","replacement","focus","retired"]){
    const {ui,local,desktop}=await boundaryHome()
    Object.assign(local,{kind:"files",sequence:2})
    await ui.pictureBoundary("enter")
    const check=Promise.withResolvers()
    local.snapshot=check.promise
    let resumed=0
    assert.equal(ui.deferPaste(()=>resumed++),true)
    if(mode==="ended")ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason:"changed"})
    if(mode==="peer"){
      ui.ws.event("capabilities",{fileClipboardToRemote:"denied"})
      ui.ws.event("capabilities",fileSignals)
    }
    if(mode==="replacement")ui.fileState.value={...ui.fileState.value}
    if(mode==="revoked")desktop.automatic.fileToRemote=false
    if(mode==="focus")ui.screen.value.pasteFocused=()=>false
    if(mode==="retired")await ui.pictureBoundary("cancel")
    check.resolve({sequence:mode==="changed"?3:2,kind:"files"})
    await new Promise(resolve=>setImmediate(resolve))
    assert.equal(resumed,0,mode)
    assert.equal(ui.ws.sent.some(m=>m.type==="key"),false)
    ui.unmount()
  }
})

test("immediate mixed clipboard text uses one confirmed paste and no raw V or duplicate announcement",async()=>{
  for(const mode of ["ok","legacy","blur","timeout","failure","revoke","changed","late","gesture","leave"]){
    const timers=[]
    const {ui,local,desktop}=await boundaryHome(true,undefined,{setTimeout(fn,ms){
      if(ms>0 && ms<=5000)timers.push(fn)
      return 0
    }})
    Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:mode!=="legacy"})
    local.sequence=2
    let valid=true,raw=0
    const operation=ui.pictureBoundary("enter")
    assert.equal(ui.deferPaste(()=>raw++,()=>valid),true)
    await operation
    const messages=()=>ui.ws.sent.slice(1).map(m=>[m.type,m.payload])
    const sent=["textPaste",{id:1,text:"local",confirm:true}]
    assert.deepEqual(messages(),mode==="legacy"?[]:[sent],mode)
    if(mode==="timeout")timers.at(-1)()
    if(mode==="failure")ui.ws.event("textPasteResult",{id:1,ok:false})
    if(mode==="gesture")valid=false
    if(mode==="changed")local.sequence=3
    if(mode==="revoke")desktop.automatic.toRemote=false
    if(mode==="leave")await ui.pictureBoundary("leave")
    if(mode==="blur"){ui.doc.hasFocus=()=>false;ui.events.dispatchEvent(new Event("blur"))}
    const check=Promise.withResolvers()
    if(mode==="late")local.snapshot=check.promise
    for(const id of [2,1,1])ui.ws.event("textPasteReady",{id})
    if(mode==="late"){
      await ui.pictureBoundary("cancel")
      check.resolve({sequence:2,kind:"text"})
    }
    await new Promise(resolve=>setImmediate(resolve))
    ui.ws.event("textPasteResult",{id:1,ok:true})
    ui.ws.event("textPasteReady",{id:1})
    assert.equal(raw,0,mode)
    const expected=mode==="legacy"?[]:mode==="failure"?[sent]:
      [sent,[mode==="ok"?"textPasteCommit":"textPasteCancel",{id:1}]]
    assert.deepEqual(messages(),expected,mode)
    ui.unmount()
  }
})

test("delayed automatic text paste waits for confirmation on first visit and same-sequence reentry",async()=>{
  for(const mode of ["first","reenter","during-reentry","blur","revoked","changed","legacy","menu"]){
    const {ui,local,calls,desktop}=await boundaryHome()
    Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:mode!=="legacy"})
    local.sequence=2
    await ui.pictureBoundary("enter")
    const sent=()=>ui.ws.sent.slice(1).map(m=>[m.type,m.payload])
    const announcement=["clipboard",{text:"local"}]
    assert.deepEqual(sent(),mode==="legacy"?[announcement]:[],mode)
    assert.equal(calls.filter(c=>c.action==="read").length,mode==="legacy"?1:0)
    let raw=0
    const press=()=>ui.deferPaste(()=>raw++)
    if(mode==="legacy")assert.equal(press(),true)
    let entering
    if(["reenter","during-reentry","legacy"].includes(mode)){
      await ui.pictureBoundary("leave")
      entering=ui.pictureBoundary("enter")
      if(mode!=="during-reentry")await entering
    }
    if(mode==="menu")ui.remoteMenu()
    if(mode==="revoked")desktop.automatic.toRemote=false
    if(mode==="changed")local.sequence++
    assert.equal(press(),true,mode)
    await entering
    await new Promise(resolve=>setImmediate(resolve))
    const request=["textPaste",{id:1,text:"local",confirm:true}]
    const blocked=["revoked","changed","menu"].includes(mode)
    const expected=mode==="legacy"?[announcement]:blocked?[]:[request]
    assert.deepEqual(sent(),expected,mode)
    if(mode==="revoked"||mode==="menu")assert.equal(calls.some(c=>c.action==="read"),false)
    if(mode==="blur"){ui.doc.hasFocus=()=>false;ui.events.dispatchEvent(new Event("blur"))}
    ui.ws.event("textPasteReady",{id:1})
    ui.ws.event("textPasteReady",{id:1})
    await new Promise(resolve=>setImmediate(resolve))
    if(!blocked && mode!=="legacy")expected.push([mode==="blur"?"textPasteCancel":"textPasteCommit",{id:1}])
    assert.deepEqual(sent(),expected,mode)
    assert.equal(raw,0)
    if(["first","reenter","during-reentry"].includes(mode)){
      ui.ws.event("textPasteResult",{id:1,ok:true})
      assert.equal(press(),false)
    }
    ui.unmount()
  }
})

test("explicit remote copy supersedes deferred local text beyond 10001ms and same-sequence reentry",async()=>{
  for(const restore of ["new sequence","end remote copy"]){
    let now=100
    const {ui,local,calls}=await boundaryHome(true,undefined,{now:()=>now})
    Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:true})
    if(restore==="end remote copy")ui.fromRemote.value=false
    local.sequence=2
    await ui.pictureBoundary("enter")
    // Ctrl+C, Ctrl+X and Ctrl+Insert share this event. No inbound notification.
    ui.beginCopy()
    const reads=()=>calls.filter(c=>c.action==="read").map(c=>c.sequence)
    const messages=()=>ui.ws.sent.slice(1).map(m=>m.type)
    let resumed=0
    const press=()=>ui.deferPaste(()=>resumed++)
    now+=10001
    assert.equal(press(),false)
    ui.remoteMenu()
    now+=10001
    assert.equal(press(),false)
    await ui.pictureBoundary("leave")
    const entering=ui.pictureBoundary("enter")
    assert.equal(press(),true)
    await entering
    assert.equal(resumed,1)
    assert.equal(press(),false)
    await new Promise(resolve=>setImmediate(resolve))
    assert.deepEqual(reads(),[])
    assert.deepEqual(messages(),[])
    assert.equal(ui.manualPaste.value,true)
    if(restore==="new sequence"){
      await ui.pictureBoundary("leave")
      local.sequence++
    }else{
      ui.toggle("clipboard")
      ui.endRemoteCopy()
      assert.equal(ui.manualPaste.value,false)
    }
    await ui.pictureBoundary("enter")
    assert.equal(press(),true)
    await new Promise(resolve=>setImmediate(resolve))
    assert.deepEqual(reads(),[local.sequence])
    assert.deepEqual(messages(),["textPaste"])
    ui.ws.event("textPasteReady",{id:1})
    await new Promise(resolve=>setImmediate(resolve))
    assert.deepEqual(messages(),["textPaste","textPasteCommit"])
    assert.equal(resumed,1)
    ui.unmount()
  }
})

test("explicit remote copy cancels a pending local text request and ignores late ready",async()=>{
  let now=0
  const {ui,local,calls}=await boundaryHome(true,undefined,{now:()=>now})
  Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:true})
  local.sequence=2
  await ui.pictureBoundary("enter")
  assert.equal(ui.deferPaste(()=>assert.fail("unexpected V")),true)
  await new Promise(resolve=>setImmediate(resolve))
  ui.beginCopy()
  assert.deepEqual(ui.ws.sent.slice(1).map(m=>[m.type,m.payload.id]),[["textPaste",1],["textPasteCancel",1]])
  now+=10001
  ui.ws.event("textPasteReady",{id:1})
  assert.equal(ui.deferPaste(()=>assert.fail("unexpected replay")),false)
  await new Promise(resolve=>setImmediate(resolve))
  assert.equal(calls.filter(c=>c.action==="read").length,1)
  assert.equal(ui.ws.sent.length,3)
  ui.unmount()
})

test("canceled automatic text cannot grant raw V on reentry or commit a retired request",async()=>{
  for(const stage of ["read","ready","result"]){
    const {ui,local}=await boundaryHome()
    Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:true})
    local.sequence=2
    await ui.pictureBoundary("enter")
    const read=Promise.withResolvers()
    if(stage==="read")local.pending=read.promise
    let raw=0
    const press=()=>assert.equal(ui.deferPaste(()=>raw++),true)
    const tick=()=>new Promise(resolve=>setImmediate(resolve))
    const types=()=>ui.ws.sent.slice(1).map(m=>[m.type,m.payload.id])
    press()
    await tick()
    const expected=stage==="read"?[]:[["textPaste",1]]
    assert.deepEqual(types(),expected)
    if(stage==="result"){
      ui.ws.event("textPasteReady",{id:1})
      await tick()
      expected.push(["textPasteCommit",1])
    }
    await ui.pictureBoundary("cancel")
    if(stage!=="read")expected.push(["textPasteCancel",1])
    delete local.pending
    await ui.pictureBoundary("enter")
    read.resolve({kind:"text",sequence:2,text:"retired"})
    await tick()
    assert.deepEqual(types(),expected)
    press()
    await tick()
    const id=stage==="read"?1:2
    expected.push(["textPaste",id])
    if(id===2){
      ui.ws.event("textPasteReady",{id:1})
      ui.ws.event("textPasteResult",{id:1,ok:true})
    }
    assert.deepEqual(types(),expected)
    assert.equal(ui.ws.sent.at(-1).payload.text,"local")
    ui.ws.event("textPasteReady",{id})
    await tick()
    assert.deepEqual(types(),[...expected,["textPasteCommit",id]])
    assert.equal(raw,0)
    ui.unmount()
  }
})

test("remote input, mapping denial and file clipboard stages have separate bilingual guidance",()=>{
  for(const locale of [zh,en]){
    for(const key of ["remoteImeHint","localImeHint","mappingDenied","driveAccessHint",
      "filePasteFailed","filePrepareFailed","filePublishFailed"])assert.ok(locale[key],key)
    assert.match(locale.remoteImeHint,/Windows/)
    assert.match(locale.mappingDenied,/AShellDir/)
    assert.notEqual(locale.filePrepareFailed,locale.filePublishFailed)
  }
})

test("automatic file offers bind the local version, survive blur and need new remote evidence",async()=>{
  for(const direction of ["toRemote","fromRemote"]){
    const {ui,local,files}=await boundaryHome()
    if(direction==="toRemote")Object.assign(local,{kind:"files",sequence:2})
    await ui.pictureBoundary("enter")
    if(direction==="fromRemote"){
      ui.ws.event("capabilities",fileSignals)
      await ui.pictureBoundary("leave")
      assert.deepEqual(files,[])
      await ui.pictureBoundary("enter")
      ui.beginCopy()
      ui.ws.event("capabilities",fileSignals)
      await ui.pictureBoundary("leave")
    }
    ui.doc.hasFocus=()=>false
    ui.events.dispatchEvent(new Event("blur"))
    assert.deepEqual(files.map(c=>[c.command,c.direction,c.sequence]),[
      ["rdp_file_clipboard_prepare",direction,local.sequence],["rdp_file_clipboard_commit",direction,undefined]])
    assert.equal(ui.fileState.value.stage,direction==="toRemote"?"offered":"clipboardReady")
    ui.unmount()
  }
})
async function clipboardHome({desktop=true,features=fileV1,from=true,to=true,drive=false,text=false,
  direct=true,prepare=()=>fileOffer,commit,cancel,folder=false}={}){
  const commands=[]
  const reads=[]
  const writes=[]
  const ui=setup(false,direct,true,desktop,{
    mapping:folder?async command=>command==="rdp_mapping_choose"?selection:{...mapped,status:"bound"}:undefined,
    read:async()=>{reads.push("text");return ""},write:async value=>{writes.push(value)},files:{async invoke(command,args){
    commands.push([command,args])
    if(command==="rdp_file_clipboard_prepare")return prepare()
    if(command==="rdp_file_clipboard_commit"&&commit)return commit(args)
    if(command==="rdp_file_clipboard_cancel")return cancel?cancel(args):true
    return {offerId:args.offerId,direction:args.direction,status:args.direction==="toRemote"?"offered":"clipboardReady"}
  }}})
  const capabilities=ui.rdp.capabilities
  ui.rdp.capabilities=async()=>({...await capabilities(),...features,...(folder?mappingV1:{})})
  await ui.mounted()
  if(folder)await ui.chooseMapping()
  // Simulate this client having previously turned both directions off.
  assert.deepEqual({...ui.fileGrants.value},{toRemote:false,fromRemote:false})
  ui.loginHint=ui.fileClipHint.value
  ui.writes=writes
  ui.fileGrants.value={toRemote:to,fromRemote:from}
  ui.drive.value=drive
  ui.toRemote.value=text
  await ui.login()
  ui.ws.onopen()
  ui.ws.event("ready",size)
  ui.onSynced(true)
  ui.toggle("clipboard")
  ui.commands=commands
  ui.reads=reads
  ui.sharing=ui.calls.find(c=>typeof c?.fileClipboard==="boolean")
  return ui
}

test("Web, older hosts, invalid versions and unchecked grants keep the old request even with WS permissions",async()=>{
  for(const options of [{desktop:false},{features:{}},{features:{...fileV1,fileClipboardVersion:"1"}},
    {features:{...fileV1,fileClipboardVersion:true}},{to:false,from:false}]){
    const ui=await clipboardHome(options)
    assert.deepEqual(ui.sharing,protocol.sharingRequest(true,false,false,false))
    ui.ws.event("capabilities",fileSignals)
    for(const d of fileClipboard.fileDirections)await ui.fileAction("prepare",d)()
    assert.deepEqual(ui.commands,[])
    ui.unmount()
  }
})

test("saved password connects once, restored tabs stay idle and authentication errors prompt only",async()=>{
  for(const restored of [true,false]){
    const ui=setup(false,true,true,true,undefined,{
      restored,host:{has_password:true},preferences:protocol.sharingDefaults(),
    })
    ui.rdp.capabilities=async()=>({available:true,handover:true,clipboardDirections:true,textClipboard:true,
      renderers:["canvas2d"],fileTransfer:true,...fileV1})
    await ui.mounted()
    assert.equal(ui.sockets.length,restored?0:1)
    if(restored)await ui.reopen()
    assert.deepEqual(ui.calls.find(c=>c?.fileClipboard),protocol.sharingRequest(true,false,true,true,{toRemote:true,fromRemote:true}))
    assert.equal(ui.profile.value.dynamic_resolution,false)
    ui.ws.onopen()
    ui.ws.event("error",{code:"RDP_AUTHENTICATION_FAILED"})
    assert.equal(ui.phase.value,"credentials")
    assert.equal(ui.needPassword.value,true)
    assert.equal(ui.changeOptions.value,false)
    assert.equal(ui.password.value,"")
    assert.equal(ui.sockets.length,1)
    ui.unmount()
  }
  const prompt=setup(false,true,true,false,undefined,{host:{has_password:false}})
  await prompt.mounted()
  assert.equal(prompt.phase.value,"credentials")
  assert.equal(prompt.needPassword.value,true)
  assert.equal(prompt.changeOptions.value,false)
  assert.equal(prompt.sockets.length,0)
  prompt.unmount()
})

test("changing sharing on a saved host waits for confirmation and remembers supported directions only",async()=>{
  const saved=[]
  const ui=setup(false,true,true,true,undefined,{host:{has_password:true},preferences:protocol.sharingDefaults(),saved})
  ui.rdp.capabilities=async()=>({available:true,handover:true,clipboardDirections:true,textClipboard:true,
    renderers:["canvas2d"],fileTransfer:true,...fileV1,fileClipboardFromRemote:false})
  await ui.reconnectSharing()
  assert.equal(ui.sockets.length,0)
  assert.equal(ui.changeOptions.value,true)
  ui.fileGrants.value.toRemote=false
  ui.fromRemote.value=false
  ui.drive.value=true
  await ui.login()
  assert.deepEqual(saved,[{toRemote:true,fromRemote:false,fileToRemote:false}])
  ui.unmount()
})

test("clipboard offers cannot claim a gesture or replace any local format without current confirmation",async()=>{
  const writes=[]
  let reads=0
  const ui=setup(false,true,true,false,{read:async()=>{reads++;return ""},write:async text=>writes.push(text)})
  await ui.start(true)
  ui.ws.event("capabilities",{textClipboard:true})
  const remote=text=>ui.ws.event("clipboard",{text})
  remote("unsolicited")
  assert.equal(ui.copyOffer.value,undefined)
  ui.beginCopy()
  const a=ui.copyOffer.value.serial
  ui.events.dispatchEvent(new Event("blur"))
  ui.beginCopy()
  const b=ui.copyOffer.value.serial
  remote("late A")
  await ui.confirmCopy(a)
  await ui.confirmCopy(b)
  remote("unrelated")
  assert.deepEqual(writes,[])
  assert.equal(reads,0)
  for(const cancel of [
    ()=>ui.events.dispatchEvent(new Event("blur")),
    ()=>{ui.props.active=false;ui.props.active=true},
    ()=>{ui.toggle("clipboard");ui.toggle("")},
    ()=>{ui.fromRemote.value=false;ui.fromRemote.value=true},
    ()=>{ui.props.visible=false;ui.props.visible=true},
    ()=>{ui.props.obstructed=true;ui.props.obstructed=false},
  ]){
    ui.beginCopy()
    remote("stale")
    const serial=ui.copyOffer.value.serial
    cancel()
    await ui.confirmCopy(serial)
  }
  assert.deepEqual(writes,[])
  remote("中文")
  for(let i=0;i<2;i++){
    ui.beginCopy()
    const serial=ui.copyOffer.value.serial
    await ui.confirmCopy(serial)
    await ui.confirmCopy(serial)
  }
  assert.deepEqual(writes,["中文","中文"])
  assert.equal(reads,0)
  ui.unmount()
})

test("copy expiry, delayed A after B and paste timeouts cannot replay old clipboard work",async()=>{
  const timers=[],writes=[]
  const ui=setup(false,true,true,false,{write:async text=>writes.push(text)},{
    setTimeout:(callback,ms)=>{timers.push({callback,ms});return 0},
  })
  await ui.start(true)
  ui.ws.event("capabilities",{textClipboard:true})
  ui.beginCopy()
  const expireA=timers.at(-1).callback
  expireA()
  ui.ws.event("clipboard",{text:"expired"})
  assert.equal(ui.copyOffer.value,undefined)
  ui.beginCopy()
  const stale=ui.copyOffer.value.serial
  expireA()
  ui.ws.event("clipboard",{text:"late A"})
  await ui.confirmCopy(stale)
  assert.deepEqual(writes,[])
  ui.caps.value.textPasteV1=true
  ui.caps.value.textPasteConfirmV1=true
  ui.manualPaste.value=false
  const data={types:["text/plain"],files:[],getData:()=>"one"}
  ui.pasteGesture(data)
  const timeout=timers.at(-1).callback
  ui.ws.event("textPasteReady",{id:1})
  ui.ws.event("textPasteResult",{id:1,ok:true})
  ui.pasteGesture(data)
  timeout()
  assert.equal(ui.panel.value,"")
  timers.at(-1).callback()
  assert.deepEqual(ui.ws.sent.at(-1).payload,{id:2})
  assert.equal(ui.ws.sent.at(-1).type,"textPasteCancel")
  assert.equal(ui.panel.value,"clipboard")
  ui.toggle("")
  ui.ws.event("textPasteResult",{id:2,ok:false})
  assert.equal(ui.panel.value,"")
  assert.deepEqual(writes,[])
  ui.unmount()
})

test("the active RDP tab floats tools over its workspace and keeps the inline rail accessible",()=>{
  const component=name=>readFileSync(new URL("../../components/"+name+".vue",import.meta.url),"utf8")
  const activity=component("ActivityBar")
  const app=readFileSync(new URL("../../App.vue",import.meta.url),"utf8")
  assert.match(app,/standalone selected active visible/)
  assert.match(app,/:selected="tab.key === activeTabKey"/)
  assert.match(component("sftp/LocalPane"),/terminalActions: true/)
  assert.match(activity,/slot v-if="tabs.some\(tab => tab.key === activeKey && tab.kind === 'rdp'\)" name="rdp" \/>\s*<template v-else>/)
  for(const name of ["sftp","host-info","forward","tmux","ai","template","local-files"])
    assert.ok(activity.includes("emit('toggle-"+name+"')"))
  const tools=component("RdpTools")
  for(const key of ["files","clipboard","hostInfo","display","actions","settings"]){
    assert.ok(tools.includes('["'+key+'",'))
    assert.ok(zh[key]&&en[key])
  }
  const view=component("RdpView")
  assert.doesNotMatch(view,/class="bar"|\.bar\s*\{/)
  assert.match(view,/\.exit-float \{[^}]*position: absolute;[^}]*50%/)
  assert.match(view,/@picture-drag="pictureDrag"/)
  assert.match(view,/class="exit-float"[^>]*:class="\{ dragging: pictureDragging \}"/)
  assert.match(view,/\.exit-float\.dragging, \.exit-float\.dragging \* \{[^}]*pointer-events: none;[^}]*opacity: 0/)
  assert.match(view,/\.prompts\.floating \{[^}]*position: absolute/)
  assert.match(view,/v-if="full && revealed"[^>]*data-rdp-tools[^>]*@pointerdown\.stop[^>]*@wheel\.prevent\.stop/)
  const actions=view.split('v-if="panel === \'actions\'"')[1].split('v-if="panel === \'display\'"')[0]
  assert.match(actions,/standalone && !direct && !control[\s\S]*:disabled="!relayIme" @change="changeRelayIme"/)
  for(const control of ["changeScale","fullscreen","toggleMute","setVolume","transferWindow","quickAction"])
    assert.ok(actions.includes(control))
  assert.match(view,/v-if="panel === 'display'"[\s\S]*screen\?\.statusText[\s\S]*display\.fps/)
  assert.doesNotMatch(view,/:panel-open="!!panel"/)
  assert.match(view,/class="workspace">\s*<RdpScreen/)
  assert.match(view,/\.workspace \{ display: flex/)
  assert.match(view,/\.workspace \{[^}]*position: relative/)
  assert.match(view,/\naside \{[^}]*position: absolute;[^}]*max-width: calc\(100% - var\(--rail, 0px\)\)/)
  assert.match(view,/aside\.beside-rail \{ --rail: 44px;/)
  assert.match(view,/:floating-tools="floatingTools"/)
  assert.match(view,/:overlay-panel="!isWeb && caps\?\.nativeOverlayV1 === true \? panelBody : undefined"/)
  assert.match(view,/<aside v-show="floatingTools"[^>]*@pointerdown\.stop[^>]*@wheel\.stop[^>]*@keydown\.stop @keyup\.stop @paste\.stop/)
  assert.match(view,/LocalPane .*standalone :terminal-actions="false"/)
})

test("opening, switching and closing floating tools never resizes or saves a transient picture",async()=>{
  const ui=await displaySession()
  assert.equal(ui.resizeEnabled.value,true)
  for(const name of ["hostInfo","display","settings"]){
    ui.chooseTool(name)
    ui.send("resize",{width:900,height:600})
    ui.onSynced(false)
    ui.onSynced(true)
    ui.settle()
  }
  ui.chooseTool("settings")
  assert.equal(ui.panel.value,"")
  ui.settle()
  assert.deepEqual(ui.writes,[])
  assert.equal(ui.ws.sent.some(m=>m.type==="resize"),false)
  ui.unmount()
})

test("side tools stay on the selected session and preserve input and cursor delivery",async()=>{
  const a=setup(false,true,true,true,{}), b=setup(false,true,true,true,{})
  await a.start()
  await b.start()
  a.props.toolTarget={dock:true}
  assert.equal(a.toolsTarget.value.dock,true)
  a.full.value=true
  assert.equal(a.toolsTarget.value,undefined)
  a.full.value=false
  a.props.toolTarget=undefined
  assert.equal(a.toolsTarget.value,undefined)
  const received=[]
  a.screen.value.remoteCursor=p=>received.push(p)
  for(const name of ["files","clipboard","hostInfo","display","actions","settings"]){
    a.chooseTool(name)
    assert.equal(a.panel.value,name)
    assert.equal(a.interactive.value,true)
    a.ws.event("cursor",{version:received.length+1})
    assert.equal(b.panel.value,"")
  }
  assert.equal(received.length,6)
  assert.equal(a.milliseconds(undefined),"rdp.notProvided")
  assert.equal(a.milliseconds(0),"0.00 ms")
  a.props.selected=false
  a.chooseTool("files")
  assert.equal(a.panel.value,"")
  assert.equal(a.interactive.value,false)
  b.chooseTool("clipboard")
  assert.equal(b.panel.value,"clipboard")
  a.unmount()
  b.unmount()
})

test("quick actions require a synced, unobstructed current controller and cannot cross ownership",async()=>{
  const ui=setup(false,true,true,true,{})
  await ui.start()
  const sent=[]
  ui.screen.value.combo=action=>sent.push(action)
  ui.chooseTool("actions")
  const lock=ui.quickAction("lock")
  lock()
  ui.quickAction("secure")()
  ui.props.obstructed=true
  lock()
  ui.props.obstructed=false
  ui.onSynced(false)
  lock()
  ui.onSynced(true)
  ui.pairing.value=true
  lock()
  ui.pairing.value=false
  ui.control.value={sid:"sid",controlToken:"replacement"}
  lock()
  ui.props.active=false
  ui.quickAction("lock")()
  assert.deepEqual(sent,["lock","secure"])
  ui.unmount()
})

test("fullscreen preserves fit and original across resize, delayed observer and keyboard exit",async()=>{
  for(const scale of ["fit","original"]){
    const ui=await displaySession({...size,scale})
    ui.settle()
    ui.resize(1600)
    assert.equal(ui.resizeEnabled.value,true)
    ui.root.value={requestFullscreen(){ui.doc.fullscreenElement=this}}
    ui.doc.exitFullscreen=()=>{ui.doc.fullscreenElement=null}
    ui.toolbarKey({altKey:true,code:"F10",preventDefault(){},stopPropagation(){}})
    assert.equal(ui.panel.value,"actions")
    await ui.fullscreen()
    assert.equal(ui.full.value,true)
    assert.equal(ui.panel.value,"")
    ui.resize(1920)
    ui.viewportChanged(1876,1080)
    ui.restore()
    ui.toolbarPointer({buttons:0,clientX:960,clientY:2})
    assert.equal(ui.revealed.value,true)
    ui.send("resize",{width:1876,height:1080})
    ui.toolbarKey({code:"Escape",preventDefault(){},stopPropagation(){}})
    await Promise.resolve()
    assert.equal(ui.full.value,false)
    assert.equal(ui.revealed.value,false)
    assert.equal(ui.freezeSize.value,true)
    ui.resize(1600)
    ui.viewportChanged(1400,800)
    ui.send("resize",{width:1400,height:800})
    ui.restore()
    ui.settle()
    assert.equal(ui.original.value,scale==="original")
    assert.equal(ui.freezeSize.value,false)
    assert.deepEqual(ui.writes,[])
    assert.equal(ui.ws.sent.some(m=>m.type==="resize"),false)
    ui.unmount()
  }
})

test("only top center reveals exit, drag never focuses it, hover and focus keep it open",async()=>{
  const timers=[]
  const ui=setup(false,true,true,false,undefined,{setTimeout(fn,ms){
    if(ms===650)timers.push(fn)
    return timers.length
  }})
  await ui.start()
  ui.win.innerWidth=360
  ui.full.value=true
  let pinned=false
  ui.toolbar.value={matches:selector=>{assert.equal(selector,":hover,:focus-within");return pinned},
    querySelectorAll(){assert.fail("pointer must not take focus")}}
  const move=(clientX,clientY,buttons=0)=>ui.toolbarPointer({clientX,clientY,buttons})
  move(5,1)
  move(180,50)
  move(180,2,1)
  assert.equal(ui.revealed.value,false)
  move(180,4)
  assert.equal(ui.revealed.value,true)
  ui.pictureDrag(true)
  move(180,2,1)
  timers.at(-1)()
  assert.equal(ui.pictureDragging.value,true)
  assert.equal(ui.revealed.value,true)
  ui.pictureDrag(false)
  assert.equal(ui.pictureDragging.value,false)
  pinned=true
  timers.at(-1)()
  assert.equal(ui.revealed.value,true)
  pinned=false
  move(320,180)
  timers.at(-1)()
  assert.equal(ui.revealed.value,false)
  assert.deepEqual(ui.ws.sent.map(m=>m.type),["attach"])
  ui.unmount()
})

test("quick actions allow reclaim but no remote command in preview or after transfer",async()=>{
  const guest=await previewGuest()
  guest.chooseTool("actions")
  assert.equal(guest.floatingTools.value,true)
  assert.equal(guest.canTransfer.value,false)
  guest.transferWindow()
  guest.quickAction("secure")()
  assert.deepEqual(guest.ws.sent.map(m=>m.type),["attach"])
  guest.ack()
  guest.ws.event("ownership",grant,2)
  assert.equal(guest.canTransfer.value,true)
  await guest.requestReturn()
  assert.equal(guest.ws.sent.at(-1).type,"return")
  const home=setup(false,true,true,true,{})
  await home.start()
  home.ws.event("ownership",{active:false},2)
  home.chooseTool("actions")
  assert.equal(home.floatingTools.value,true)
  assert.equal(home.canAct.value,false)
  assert.equal(home.canTransfer.value,true)
  home.screen.value.combo=()=>assert.fail("no remote commands after transfer")
  home.quickAction("lock")()
  home.props.obstructed=true
  home.transferWindow()
  assert.equal(home.ws.sent.some(m=>m.type==="reclaim"),false)
  home.props.obstructed=false
  home.transferWindow()
  assert.equal(home.ws.sent.at(-1).type,"reclaim")
  home.unmount()
})

test("floating copy confirmation survives a renderer switch but cannot commit while recovering",async()=>{
  const writes=[]
  const ui=setup(false,true,true,false,{read:()=>assert.fail(),write:async text=>writes.push(text)})
  await ui.start(true)
  ui.ws.event("capabilities",{textClipboard:true})
  ui.ws.event("clipboard",{text:"first"})
  ui.beginCopy()
  const first=ui.copyOffer.value.serial
  ui.onSynced(false)
  assert.equal(ui.freezeSize.value,true)
  await ui.confirmCopy(first)
  ui.ws.event("clipboard",{text:"second"})
  const second=ui.copyOffer.value.serial
  ui.onSynced(true)
  await ui.confirmCopy(first)
  assert.deepEqual(writes,[])
  await ui.confirmCopy(second)
  assert.deepEqual(writes,["second"])
  ui.beginCopy()
  ui.onSynced(false)
  ui.props.active=false
  assert.equal(ui.copyOffer.value,undefined)
  ui.unmount()
})

test("Alt+F10 reveals fullscreen controls and skips hidden buttons",async()=>{
  const ui=setup()
  await ui.start()
  const actions=[]
  ui.full.value=true
  ui.toolbar.value={querySelectorAll:selector=>{
    assert.equal(selector,"button:enabled")
    return [false,true].map(visible=>({getClientRects:()=>visible?[{}]:[],focus:()=>actions.push(visible)}))
  }}
  ui.toolbarKey({altKey:true,code:"F10",preventDefault(){},stopPropagation(){}})
  await Promise.resolve()
  assert.equal(ui.revealed.value,true)
  assert.deepEqual(actions,[true])
  ui.toolRail.value={querySelector:selector=>({focus:()=>actions.push(selector)})}
  ui.toolbarKey({altKey:true,shiftKey:true,code:"F10",preventDefault(){},stopPropagation(){}})
  assert.deepEqual(actions,[true,"button:enabled"])
  ui.unmount()
})

test("textPaste uses one bounded request, exact result and manual fallback without Unicode injection",async()=>{
  const data={types:["text/plain"],files:[],getData:()=>"新文本🌐".repeat(3000)}
  for(const [base,confirm] of [[false,true],[true,undefined],[true,"true"],[true,true]]){
    const ui=setup(false,true,true,false,{})
    await ui.start(true)
    ui.caps.value.textPasteV1=base
    ui.caps.value.textPasteConfirmV1=confirm
    ui.ws.event("capabilities",{textClipboard:true})
    ui.pasteGesture(data)
    if(base && confirm===true){
      assert.deepEqual(ui.ws.sent.slice(1).map(m=>[m.type,m.payload]),[["textPaste",{id:1,text:data.getData(),confirm:true}]])
      for(const payload of [{id:2},{id:"1"},{id:1,extra:true},{id:1},{id:1}]) ui.ws.event("textPasteReady",payload)
      assert.deepEqual(ui.ws.sent.slice(2).map(m=>[m.type,m.payload]),[["textPasteCommit",{id:1}]])
      ui.ws.event("textPasteResult",{id:2,ok:false})
      ui.ws.event("textPasteResult",{id:1,ok:"false"})
      assert.equal(ui.panel.value,"")
      ui.ws.event("textPasteResult",{id:1,ok:true})
      ui.pasteGesture(data)
      assert.equal(ui.ws.sent.at(-1).payload.id,2)
      ui.ws.event("textPasteResult",{id:1,ok:false})
      assert.equal(ui.panel.value,"")
      ui.ws.event("textPasteResult",{id:2,ok:false})
    }else assert.equal(ui.ws.sent.length,1)
    assert.equal(ui.panel.value,"clipboard")
    for(const invalid of [{...data,files:[{}]},null,{...data,getData:()=>"文".repeat(50000)}]){
      ui.toggle("")
      ui.pasteGesture(invalid)
      assert.equal(ui.panel.value,"clipboard")
    }
    assert.ok(!ui.ws.sent.some(m=>m.type==="text"))
    ui.outbound.value="manually offered"
    ui.sendText()
    ui.toggle("")
    assert.equal(ui.manualPaste.value,true)
    ui.pasteGesture(data)
    assert.equal(ui.ws.sent.at(-1).type,"clipboard")
    ui.unmount()
  }
})

test("textPaste unknown result or timeout after commit never offers a retry",async()=>{
  for(const timeout of [false,true]){
    const timers=[]
    const ui=setup(false,true,true,false,{},{
      setTimeout:(fn,ms)=>{if(ms===5000) timers.push(fn);return 0},
    })
    await ui.start(true)
    Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:true})
    ui.ws.event("capabilities",{textClipboard:true})
    const data={types:["text/plain"],files:[],getData:()=>"A"}
    const result={id:1,unknown:true,retryable:false}
    ui.pasteGesture(data)
    ui.ws.event("textPasteResult",result)
    ui.ws.event("textPasteReady",{id:1})
    assert.equal(ui.ws.sent.at(-1).type,"textPasteCommit")
    for(const invalid of [{...result,id:2},{...result,retryable:true},{...result,extra:true}])
      ui.ws.event("textPasteResult",invalid)
    assert.equal(ui.notice.value,"")
    const expire=timers.at(-1)
    if(timeout) expire()
    else ui.ws.event("textPasteResult",result)
    assert.equal(ui.notice.value,"rdp.pasteUnknown")
    assert.equal(ui.panel.value,"")
    assert.deepEqual(ui.ws.sent.slice(1).map(m=>m.type),
      timeout?["textPaste","textPasteCommit","textPasteCancel"]:["textPaste","textPasteCommit"])
    ui.notice.value=""
    ui.pasteGesture(data)
    assert.equal(ui.ws.sent.at(-1).payload.id,2)
    expire()
    ui.ws.event("textPasteResult",result)
    ui.ws.event("textPasteResult",{id:1,ok:false})
    assert.equal(ui.notice.value,"")
    assert.equal(ui.panel.value,"")
    ui.unmount()
  }
})

test("released keys do not keep paste alive after focus, authority or visibility loss",async()=>{
  for(const stop of [
    ui=>ui.events.dispatchEvent(new Event("blur")),
    ui=>{ui.doc.hidden=true;ui.doc.dispatchEvent(new Event("visibilitychange"))},
    ui=>{ui.props.obstructed=true},ui=>{ui.props.visible=false},ui=>{ui.pairing.value=true},
    ui=>{ui.props.active=false},ui=>{ui.screen.value.pasteFocused=()=>false},
  ]){
    const ui=setup(false,true,true,false,{})
    await ui.start(true)
    Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:true})
    ui.ws.event("capabilities",{textClipboard:true})
    ui.pasteGesture({types:["text/plain"],files:[],getData:()=>"A"})
    stop(ui)
    ui.ws.event("textPasteReady",{id:1})
    ui.ws.event("textPasteReady",{id:1})
    ui.ws.event("textPasteResult",{id:1,ok:false})
    assert.deepEqual(ui.ws.sent.slice(1).map(m=>m.type),["textPaste","textPasteCancel"])
    assert.deepEqual(ui.ws.sent.at(-1).payload,{id:1})
    assert.equal(ui.panel.value,"")
    ui.unmount()
  }
})

test("reattach forgets pending work without reusing its request id",async()=>{
  const ui=setup(false,true,true,false,{})
  await ui.start(true)
  Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:true})
  const data={types:["text/plain"],files:[],getData:()=>"A"}
  const old=ui.ws
  old.event("capabilities",{textClipboard:true})
  ui.pasteGesture(data)
  old.close()
  old.onclose()
  await ui.resume()
  ui.ws.onopen()
  ui.ws.event("ready",size)
  ui.onSynced(true)
  ui.ws.event("capabilities",{textClipboard:true})
  ui.pasteGesture(data)
  old.event("textPasteReady",{id:1})
  ui.ws.event("textPasteReady",{id:1})
  ui.ws.event("textPasteReady",{id:2})
  assert.deepEqual(ui.ws.sent.slice(1).map(m=>[m.type,m.payload.id]),[["textPaste",2],["textPasteCommit",2]])
  ui.unmount()
})

test("unattributed menu copies, identical repeats and late updates keep local A private",async()=>{
  let reads=0,writes=0
  const ui=setup(false,true,true,false,{read:async()=>{reads++;return "A"},write:async()=>{writes++}})
  await ui.start(true)
  Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:true})
  ui.ws.event("capabilities",{textClipboard:true})
  const local={types:["text/plain"],files:[],getData:()=>{reads++;return "A"}}
  for(const text of ["B","B","late","late"]){
    ui.manualPaste.value=false
    ui.ws.event("clipboard",{text})
    assert.equal(ui.manualPaste.value,true)
    assert.equal(ui.copyOffer.value,undefined)
    ui.pasteGesture(local)
  }
  assert.deepEqual([reads,writes,ui.ws.sent.length],[0,0,1])
  ui.manualPaste.value=false
  ui.pasteGesture(local)
  ui.ws.event("clipboard",{text:"late"})
  ui.ws.event("clipboard",{text:"late"})
  ui.ws.event("textPasteReady",{id:1})
  assert.deepEqual(ui.ws.sent.slice(1).map(m=>m.type),["textPaste","textPasteCancel"])
  assert.deepEqual([reads,writes],[1,0])
  ui.unmount()
})

test("remote copy stays remote across missing, confirmed and delayed announcements",async()=>{
  const ui=setup(false,true,true,false,{write:async()=>{}})
  await ui.start(true)
  Object.assign(ui.caps.value,{textPasteV1:true,textPasteConfirmV1:true})
  ui.ws.event("capabilities",{textClipboard:true})
  const paste=()=>ui.pasteGesture({types:["text/plain"],files:[],getData:()=>assert.fail("local A")})
  ui.beginCopy()
  paste()
  ui.beginCopy()
  ui.ws.event("clipboard",{text:"B"})
  await ui.confirmCopy(ui.copyOffer.value.serial)
  paste()
  ui.ws.event("clipboard",{text:"late B"})
  paste()
  assert.equal(ui.manualPaste.value,true)
  assert.equal(ui.ws.sent.length,1)
  ui.unmount()
})

test("host and preference changes stop stale creates, authentication remains mandatory after refresh",async()=>{
  for(const check of [true,false]){
    const host={addr:"A.example",username:"User",port:"03389",rdp_profile:{domain:"Work"}}
    const prefs=protocol.sharingDefaults()
    const record=vueRef()
    const store=reactive({savingHost:0,findHost:()=>record.value})
    const ui=setup(false,true,true,false,{}, {host,preferences:prefs,store})
    const create=ui.rdp.create,requests=[]
    ui.rdp.create=body=>{requests.push(body);return create(body)}
    ui.rdp.capabilities=async()=>({available:true,renderers:["canvas2d"],hostIdentityCheck:check,
      textClipboard:true,clipboardDirections:true})
    await ui.mounted()
    ui.password.value="test"
    host.addr="B.example"
    await ui.login()
    assert.equal(ui.password.value,"")
    assert.equal(requests.length,0)
    prefs.toRemote=false
    await ui.login()
    assert.equal(ui.toRemote.value,false)
    assert.equal(requests.length,0)
    store.savingHost=1
    await ui.login()
    assert.equal(requests.length,0)
    store.savingHost=0
    ui.password.value="test"
    await ui.login()
    assert.equal(requests.length,1)
    assert.deepEqual(requests[0].expectedHost,check?{addr:host.addr,port:host.port,username:host.username,domain:"Work"}:undefined)
    assert.equal(requests[0].sharing.textToRemote,false)
    ui.ws.onopen()
    ui.ws.event("error",{code:"RDP_AUTHENTICATION_FAILED"})
    record.value={...host,id:1,protocol:"rdp",has_password:true}
    await new Promise(resolve=>setImmediate(resolve))
    assert.equal(ui.needPassword.value,true)
    await ui.login()
    assert.equal(requests.length,1)
    ui.unmount()
  }
})

test("file clipboard needs an independent grant and fresh direction, fromRemote warns before local replacement",async()=>{
  for(const d of fileClipboard.fileDirections){
    const other=d==="toRemote"?"fromRemote":"toRemote"
    const key=d==="toRemote"?"fileClipboardToRemote":"fileClipboardFromRemote"
    const ui=await clipboardHome({features:{...fileV1,fileClipboardToRemote:d==="toRemote",fileClipboardFromRemote:d==="fromRemote"}})
    assert.deepEqual(ui.sharing,protocol.sharingRequest(true,false,false,false,{toRemote:d==="toRemote",fromRemote:d==="fromRemote"}))
    for(const state of [true,"negotiating","unknown","denied",undefined]){
      ui.ws.event("capabilities",{fileTransfer:true,textClipboard:true,fileClipboard:true,[key]:state})
      await ui.fileAction("prepare",d)()
    }
    assert.deepEqual(ui.commands,[])
    ui.ws.event("capabilities",{...fileSignals,fileTransfer:false,textClipboard:false})
    await ui.fileAction("prepare",other)()
    assert.deepEqual(ui.commands,[])
    await ui.fileAction("prepare",d)()
    assert.equal(ui.fileState.value.stage,"review")
    assert.deepEqual(ui.commands,[["rdp_file_clipboard_prepare",{sid:"sid",controlToken:"old",
      viewId:ui.ws.sent[0].viewId,generation:1,direction:d}]])
    const prompts=[]
    ui.confirm(key=>{prompts.push(key);return false})
    const confirm=ui.fileAction("commit")
    await confirm()
    assert.deepEqual(prompts,[d==="toRemote"?"rdp.fileOfferConfirm":"rdp.fileReceiveConfirm"])
    assert.equal(ui.commands.length,1)
    ui.confirm(()=>true)
    await confirm()
    const stage=d==="toRemote"?"offered":"clipboardReady"
    assert.equal(ui.fileState.value.stage,stage)
    ui.toggle("")
    ui.doc.hasFocus=()=>false
    ui.events.dispatchEvent(new Event("blur"))
    ui.doc.hasFocus=()=>true
    ui.events.dispatchEvent(new Event("focus"))
    ui.toggle("clipboard")
    await confirm()
    assert.equal(ui.fileState.value.stage,stage)
    assert.equal(ui.commands.length,2)
    ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason:"changed"},2)
    assert.equal(ui.fileState.value.stage,stage)
    await ui.fileAction("cancel")()
    assert.equal(ui.fileState.value.stage,"canceled")
    assert.equal(ui.commands.length,3)
    assert.equal(ui.ws.sent.length,1)
    ui.unmount()
  }
})

const nativeCopyCaps={...fileV1,fileClipboardNativeCopyConfirmation:true}
const copiedReceipt={offerId:fileOffer.offerId,direction:"fromRemote",status:"clipboardReady"}
function fileFocus(ui,focused){
  ui.doc.hasFocus=()=>focused
  ui.events.dispatchEvent(new Event(focused?"focus":"blur"))
}

test("native copy is a strict inbound UI hint and never grants access or comes from WS",async()=>{
  for(const locale of [zh,en]){
    for(const key of ["fileNativeSteps","fileNativeConfirm"]){
      assert.match(locale[key],/Finder/)
      assert.match(locale[key],/替换|replace/)
      assert.match(locale[key],/本机系统窗口|system dialog/)
    }
    assert.ok(locale.fileNativeReceive && locale.fileNativeReceiving)
    assert.match(locale.fileNativeReady,/Finder/)
  }
  for(const options of [{desktop:false},{from:false},{features:{fileClipboardNativeCopyConfirmation:true}},
    {features:{...nativeCopyCaps,fileClipboardVersion:"1"}},{features:{...nativeCopyCaps,fileClipboardFromRemote:false}}]){
    const ui=await clipboardHome({features:nativeCopyCaps,...options})
    ui.ws.event("capabilities",fileSignals)
    assert.equal(ui.nativeCopyConfirmation("fromRemote"),false)
    await ui.fileAction("prepare","fromRemote")()
    assert.deepEqual(ui.commands,[])
    ui.unmount()
  }
  for(const flag of [undefined,false,1,"true",null]){
    const ui=await clipboardHome({features:{...fileV1,fileClipboardNativeCopyConfirmation:flag}})
    ui.ws.event("capabilities",{...fileSignals,fileClipboardNativeCopyConfirmation:true})
    assert.equal(ui.nativeCopyConfirmation("fromRemote"),false)
    await ui.fileAction("prepare","fromRemote")()
    const prompts=[]
    ui.confirm(key=>{prompts.push(key);return true})
    await ui.fileAction("commit")()
    assert.deepEqual(prompts,["rdp.fileReceiveConfirm"])
    assert.equal(ui.fileStageLabel(ui.fileState.value),"rdp.fileStage_clipboardReady")
    ui.unmount()
  }
})

test("native copy waits for the exact receipt and foreground in either order, without JS clipboard access",async()=>{
  for(const focusFirst of [true,false]){
    const reply=Promise.withResolvers()
    const ui=await clipboardHome({features:nativeCopyCaps,commit:()=>reply.promise})
    assert.deepEqual(ui.sharing,protocol.sharingRequest(true,false,false,false,{toRemote:true,fromRemote:true}))
    for(const permission of ["unknown","negotiating","denied",true]){
      ui.ws.event("capabilities",{fileClipboardFromRemote:permission})
      assert.equal(ui.nativeCopyConfirmation("fromRemote"),false)
      await ui.fileAction("prepare","fromRemote")()
    }
    ui.ws.event("capabilities",fileSignals)
    assert.equal(ui.nativeCopyConfirmation("fromRemote"),true)
    assert.equal(ui.nativeCopyConfirmation("toRemote"),false)
    assert.deepEqual(ui.commands,[])
    await ui.fileAction("prepare","fromRemote")()
    const prompts=[]
    ui.confirm(key=>{prompts.push(key);return prompts.length===2})
    const confirm=ui.fileAction("commit")
    await confirm()
    assert.equal(ui.commands.length,1)
    const pending=confirm()
    assert.deepEqual(prompts,["rdp.fileNativeConfirm","rdp.fileNativeConfirm"])
    fileFocus(ui,false)
    ui.ws.event("capabilities",fileSignals)
    if(focusFirst)fileFocus(ui,true)
    else reply.resolve(copiedReceipt)
    await new Promise(resolve=>setImmediate(resolve))
    assert.equal(ui.fileStageLabel(ui.fileState.value),"rdp.fileNativeReceiving")
    if(focusFirst)reply.resolve(copiedReceipt)
    else fileFocus(ui,true)
    await pending
    assert.equal(ui.fileStageLabel(ui.fileState.value),"rdp.fileNativeReady")
    fileFocus(ui,false)
    assert.equal(ui.fileState.value.stage,"clipboardReady")
    const [prepare,cancel]=reviewCommands(ui.ws.sent[0].viewId,"fromRemote")
    assert.deepEqual(ui.commands,[prepare,["rdp_file_clipboard_commit",{...cancel[1],direction:"fromRemote"}]])
    assert.deepEqual([ui.reads,ui.writes,ui.ws.sent.length],[[],[],1])
    fileFocus(ui,true)
    ui.send("refresh")
    ui.ws.event("capabilities",fileSignals)
    assert.equal(ui.fileState.value.stage,"clipboardReady")
    ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason:"expired"})
    assert.equal(ui.fileState.value.stage,"expired")
    assert.equal(ui.fileState.value.offer,undefined)
    assert.equal(ui.commands.length,2)
    ui.unmount()
  }
})

test("refresh while the native confirmation dialog owns focus preserves the matching receipt only",async()=>{
  for(const expired of [true,false]){
    const reply=Promise.withResolvers()
    const ui=await clipboardHome({features:nativeCopyCaps,commit:()=>reply.promise})
    ui.ws.event("capabilities",fileSignals)
    await ui.fileAction("prepare","fromRemote")()
    const pending=ui.fileAction("commit")()
    fileFocus(ui,false)
    ui.send("refresh")
    ui.ws.event("capabilities",fileSignals)
    if(expired)ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason:"expired"})
    reply.resolve(copiedReceipt)
    fileFocus(ui,true)
    await pending
    assert.equal(ui.fileState.value.stage,expired?"expired":"clipboardReady")
    assert.equal(ui.commands.length,2)
    ui.unmount()
  }
})

test("a hidden or retired native copy cannot become ready on refocus or regrant",async()=>{
  for(const invalidate of [
    ui=>{ui.doc.hidden=true;ui.doc.dispatchEvent(new Event("visibilitychange"))
      ui.doc.hidden=false;ui.doc.dispatchEvent(new Event("visibilitychange"))},
    ui=>{ui.props.active=false;ui.props.active=true},
    ui=>{ui.toggle("display");ui.toggle("clipboard")},
    ui=>{ui.fileGrants.value.fromRemote=false;ui.fileGrants.value.fromRemote=true},
    ui=>ui.ws.event("capabilities",{fileClipboardFromRemote:"denied"}),
    ui=>ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason:"changed"}),
    ui=>ui.ws.event("ownership",{active:false},2),
    ui=>{ui.send("refresh");ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason:"changed"})},
  ]){
    const reply=Promise.withResolvers()
    const ui=await clipboardHome({features:nativeCopyCaps,commit:()=>reply.promise})
    ui.ws.event("capabilities",fileSignals)
    await ui.fileAction("prepare","fromRemote")()
    const pending=ui.fileAction("commit")()
    fileFocus(ui,false)
    reply.resolve(copiedReceipt)
    await new Promise(resolve=>setImmediate(resolve))
    invalidate(ui)
    ui.ws.event("capabilities",fileSignals)
    fileFocus(ui,true)
    await pending
    assert.ok(["check","idle","changed"].includes(ui.fileState.value.stage))
    assert.equal(ui.commands.length,2)
    assert.deepEqual([ui.reads,ui.writes],[[],[]])
    ui.unmount()
  }
})

const attemptSignal={fileClipboardToRemote:"unknown",fileClipboardCanAttemptToRemote:true}
const accepted={offerId:fileOffer.offerId,direction:"toRemote",status:"offered"}

test("one-way file clipboard explains local limitations independently of peer and grant changes",async()=>{
  for(const local of fileClipboard.fileDirections){
    const missing=local==="toRemote"?"fromRemote":"toRemote"
    const field=missing==="toRemote"?"fileClipboardToRemote":"fileClipboardFromRemote"
    const key="fileClipUnavailable_"+missing
    for(const locale of [zh,en]){
      assert.match(locale[key],/当前桌面端无法|unavailable in this desktop app/)
      assert.match(locale.fileClipExchange,/本机授权且远端允许|authorize it locally and the remote computer allows/)
    }
    for(const unavailable of [false,null,"true",undefined]){
      const features={...fileV1,[field]:unavailable}
      if(unavailable===undefined)delete features[field]
      const ui=await clipboardHome({features})
      const grants={toRemote:local==="toRemote",fromRemote:local==="fromRemote"}
      assert.equal(ui.hasFileClip.value,true)
      assert.equal(ui.loginHint,"rdp."+key+" rdp.fileClipExchange")
      assert.deepEqual({...ui.fileGrants.value},grants)
      assert.deepEqual(ui.sharing,protocol.sharingRequest(true,false,false,false,grants))
      for(const state of ["negotiating","unknown","denied","allowed"]){
        ui.ws.event("capabilities",{fileClipboardToRemote:state,fileClipboardFromRemote:state})
        assert.equal(ui.fileClipHint.value,"rdp."+key+" rdp.fileClipExchange")
        assert.equal(ui.sharingState(ui.filePeer.value[local]),"rdp."+(state==="denied"?"remoteDenied":state))
        assert.equal(ui.fileCanOperate(local),state==="allowed")
        assert.equal(ui.fileCanOperate(missing),false)
        await ui.fileAction("prepare",missing)()
      }
      ui.ws.event("capabilities",attemptSignal)
      assert.equal(ui.fileCanOperate("toRemote"),local==="toRemote")
      assert.equal(ui.fileAllowed("toRemote"),false)
      ui.fileGrants.value[local]=false
      assert.equal(ui.fileCanOperate(local),false)
      assert.equal(ui.fileClipHint.value,"rdp."+key+" rdp.fileClipExchange")
      await ui.fileAction("prepare",local)()
      await ui.fileAction("prepare",missing)()
      assert.deepEqual(ui.commands,[])
      assert.deepEqual(ui.reads,[])
      ui.unmount()
    }
    const ui=await clipboardHome({features:{...fileV1,[field]:false,fileTransfer:false}})
    assert.equal(ui.fileClipHint.value,"rdp."+key)
    ui.unmount()
  }
})

test("no one-way notice or new actions on Web, older, disabled or fully capable desktops",async()=>{
  for(const options of [{desktop:false,features:{...fileV1,fileClipboardFromRemote:false}},
    {features:{}},{features:{fileClipboardToRemote:true}},
    {features:{fileClipboardVersion:1,fileClipboardToRemote:false,fileClipboardFromRemote:false}},
    {features:fileV1,to:false,from:false}]){
    const ui=await clipboardHome(options)
    ui.ws.event("capabilities",fileSignals)
    assert.equal(ui.hasFileClip.value,options.features===fileV1)
    assert.equal(ui.loginHint,"")
    assert.equal(ui.fileClipHint.value,"")
    for(const direction of fileClipboard.fileDirections)await ui.fileAction("prepare",direction)()
    assert.deepEqual(ui.commands,[])
    assert.deepEqual(ui.reads,[])
    ui.unmount()
  }
})

test("first offer is opt-in and does not infer a grant from either receipt order",async()=>{
  for(const locale of [zh,en]){
    assert.ok(locale.fileAttempt)
    for(const key of ["fileAttemptWarning","fileAttemptConfirm"])assert.match(locale[key],/拒绝|refus/i)
  }
  for(const wsFirst of [true,false]){
    const result=Promise.withResolvers()
    const ui=await clipboardHome({commit:()=>result.promise})
    const [prepare,cancel]=reviewCommands(ui.ws.sent[0].viewId)
    ui.ws.event("capabilities",attemptSignal)
    assert.equal(ui.fileAllowed("toRemote"),false)
    assert.equal(ui.fileCanOperate("toRemote"),true)
    assert.equal(ui.fileCanOperate("fromRemote"),false)
    assert.equal(ui.toRemote.value,false)
    await ui.fileAction("prepare","fromRemote")()
    assert.deepEqual(ui.commands,[])
    await ui.fileAction("prepare","toRemote")()
    const review=ui.fileState.value
    assert.equal(review.stage,"review")
    const confirm=ui.fileAction("commit")
    ui.ws.event("capabilities",attemptSignal)
    ui.ws.event("capabilities",{fileClipboardFromRemote:"unknown",textClipboard:false})
    ui.ws.event("capabilities",{fileClipboardToRemote:"denied"},2)
    assert.equal(ui.fileState.value,review)
    const prompts=[]
    ui.confirm(key=>{prompts.push(key);return prompts.length===2})
    await confirm()
    assert.deepEqual(ui.commands,[prepare])
    const pending=confirm()
    assert.deepEqual(prompts,["rdp.fileAttemptConfirm","rdp.fileAttemptConfirm"])
    const allow=()=>ui.ws.event("capabilities",{fileClipboardToRemote:"allowed",fileClipboardCanAttemptToRemote:false})
    if(wsFirst)allow()
    else ui.ws.event("capabilities",attemptSignal)
    assert.equal(ui.fileState.value.stage,"committing")
    result.resolve(accepted)
    await pending
    assert.equal(ui.fileState.value.stage,"offered")
    assert.equal(ui.fileAllowed("toRemote"),wsFirst)
    ui.doc.hasFocus=()=>false
    ui.events.dispatchEvent(new Event("blur"))
    if(!wsFirst)allow()
    ui.doc.hasFocus=()=>true
    ui.events.dispatchEvent(new Event("focus"))
    assert.equal(ui.fileState.value.stage,"offered")
    await ui.fileAction("cancel")()
    assert.equal(ui.fileState.value.stage,"canceled")
    assert.deepEqual(ui.commands,[prepare,["rdp_file_clipboard_commit",{...cancel[1],direction:"toRemote"}],cancel])
    assert.equal(ui.ws.sent.length,1)
    ui.unmount()
  }
})

test("attempt evidence cannot cross a controller, grant, denial after refresh or incompatible host",async()=>{
  for(const options of [{desktop:false},{features:{}},{direct:false},{to:false},
    {features:{...fileV1,fileClipboardToRemote:false}}]){
    const ui=await clipboardHome(options)
    ui.ws.event("capabilities",attemptSignal)
    ui.fileGrants.value.toRemote=true
    await ui.fileAction("prepare","toRemote")()
    assert.equal(ui.fileCanOperate("toRemote"),false)
    assert.deepEqual(ui.commands,[])
    ui.unmount()
  }
  const guest=await previewGuest(fileV1)
  guest.ws.event("capabilities",attemptSignal)
  guest.ack()
  guest.ws.event("ownership",{...grant,fileClipboard:true,fileClipboardToRemote:true,fileClipboardFromRemote:false},2)
  guest.ws.event("capabilities",attemptSignal,1)
  assert.equal(guest.fileCanOperate("toRemote"),false)
  guest.ws.event("capabilities",attemptSignal,2)
  assert.equal(guest.fileCanOperate("toRemote"),true)
  guest.unmount()

  for(const invalidate of [
    ui=>{ui.send("refresh");ui.ws.event("capabilities",{fileClipboardToRemote:"denied"})},
    ui=>{ui.fileGrants.value.toRemote=false;ui.fileGrants.value.toRemote=true},
    ui=>ui.ws.event("ownership",{active:false},2),
    ...[{fileClipboardToRemote:"unknown"},{fileClipboardCanAttemptToRemote:true},
      {...attemptSignal,fileClipboardToRemote:"bad"},{...attemptSignal,fileClipboardCanAttemptToRemote:1},
      {...attemptSignal,fileClipboardToRemote:"negotiating"}].map(p=>ui=>ui.ws.event("capabilities",p)),
  ]){
    const result=Promise.withResolvers()
    const ui=await clipboardHome({prepare:()=>result.promise})
    ui.ws.event("capabilities",attemptSignal)
    const pending=ui.fileAction("prepare","toRemote")()
    invalidate(ui)
    ui.ws.event("capabilities",{fileTransfer:true})
    assert.equal(ui.fileCanOperate("toRemote"),false)
    result.resolve(fileOffer)
    await pending
    await ui.fileAction("commit")()
    assert.equal(ui.fileState.value.stage,"idle")
    assert.deepEqual(ui.commands,reviewCommands(ui.ws.sent[0].viewId))
    ui.unmount()
  }
})

test("a downgrade requires a fresh click and an isolated hint retires the review once",async()=>{
  const ui=await clipboardHome()
  ui.ws.event("capabilities",fileSignals)
  const old=ui.fileAction("prepare","toRemote")
  ui.ws.event("capabilities",attemptSignal)
  await old()
  assert.deepEqual(ui.commands,[])
  await ui.fileAction("prepare","toRemote")()
  const confirm=ui.fileAction("commit")
  ui.ws.event("capabilities",{fileClipboardCanAttemptToRemote:true})
  ui.ws.event("capabilities",attemptSignal)
  await confirm()
  assert.equal(ui.fileState.value.stage,"idle")
  ui.unmount()
  assert.deepEqual(ui.commands,reviewCommands(ui.ws.sent[0].viewId))
})

test("denial, end and manual cancel outrank a late first-offer receipt without retry",async()=>{
  for(const stop of ["denied","ended","cancel"]){
    const result=Promise.withResolvers()
    const ui=await clipboardHome({commit:()=>result.promise})
    ui.ws.event("capabilities",attemptSignal)
    await ui.fileAction("prepare","toRemote")()
    const pending=ui.fileAction("commit")()
    if(stop==="denied")ui.ws.event("capabilities",{fileClipboardToRemote:"denied",fileClipboardCanAttemptToRemote:false})
    if(stop==="ended")ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason:"failed"})
    if(stop==="cancel")await ui.fileAction("cancel")()
    ui.ws.event("capabilities",fileSignals)
    result.resolve(accepted)
    await pending
    assert.equal(ui.fileState.value.stage,stop==="denied"?"idle":stop==="ended"?"failed":"canceled")
    const [prepare,cancel]=reviewCommands(ui.ws.sent[0].viewId)
    assert.deepEqual(ui.commands,[prepare,["rdp_file_clipboard_commit",{...cancel[1],direction:"toRemote"}],
      ...(stop==="cancel"?[cancel]:[])])
    ui.unmount()
  }
})

test("refresh preserves published offers and direction grants without replaying native commands",async()=>{
  const ui=await clipboardHome()
  ui.ws.event("capabilities",fileSignals)
  await ui.fileAction("prepare","toRemote")()
  await ui.fileAction("commit")()
  const oldCancel=ui.fileAction("cancel")
  ui.send("refresh")
  assert.equal(ui.fileAllowed("toRemote"),true)
  ui.ws.event("capabilities",{fileClipboard:true,fileTransfer:true})
  assert.equal(ui.fileAllowed("toRemote"),true)
  ui.ws.event("capabilities",fileSignals)
  assert.equal(ui.fileState.value.stage,"offered")
  assert.equal(ui.commands.length,2)
  await oldCancel()
  assert.equal(ui.commands.length,3)
  assert.equal(ui.fileState.value.stage,"canceled")
  ui.unmount()
})

test("denial following refresh cannot revive the old offer on a later grant",async()=>{
  const ui=await clipboardHome()
  ui.ws.event("capabilities",fileSignals)
  await ui.fileAction("prepare","toRemote")()
  await ui.fileAction("commit")()
  ui.send("refresh")
  ui.ws.event("capabilities",{fileClipboardToRemote:"denied"})
  ui.ws.event("capabilities",fileSignals)
  assert.equal(ui.fileState.value.stage,"idle")
  assert.equal(ui.commands.length,2)
  ui.unmount()
})

test("legacy relay never inherits clipboard operations or remote permissions",async()=>{
  const ui=await clipboardHome({direct:false})
  ui.ws.event("capabilities",fileSignals)
  await ui.fileAction("prepare","toRemote")()
  await ui.fileAction("commit")()
  ui.move()
  assert.equal(ui.open,undefined)
  assert.equal(ui.notice.value,"rdp.fileClipRelay")
  await ui.fileAction("cancel")()
  assert.equal(ui.commands.length,3)
  const old=ui.fileAction("prepare","fromRemote")
  ui.move()
  await ui.open.approve(ui.port,"relay")
  ui.port.onmessage({data:{type:"ack",payload:{seq:1}}})
  ui.ws.event("capabilities",fileSignals)
  await old()
  await ui.fileAction("prepare","fromRemote")()
  assert.equal(ui.commands.length,3)
  assert.equal(ui.fileAllowed("fromRemote"),false)
  ui.unmount()
})

function reviewCommands(viewId,direction="toRemote"){
  const original={sid:"sid",viewId,controlToken:"old",generation:1}
  return [
    ["rdp_file_clipboard_prepare",{...original,direction}],
    ["rdp_file_clipboard_cancel",{...original,offerId:fileOffer.offerId}],
  ]
}

test("abandoned and late reviews use only their original window and grant for one cancellation",async()=>{
  for(const late of [false,true])for(const invalidate of [
    ui=>{ui.toggle("display");ui.toggle("clipboard")},
    ui=>{ui.props.active=false;ui.props.active=true},
    ui=>{ui.props.obstructed=true;ui.props.obstructed=false},
    ui=>{ui.doc.hidden=true;ui.doc.dispatchEvent(new Event("visibilitychange"))},
    ui=>{ui.doc.hasFocus=()=>false;ui.events.dispatchEvent(new Event("blur"))},
    ui=>{ui.fileGrants.value.toRemote=false;ui.fileGrants.value.toRemote=true},
    ui=>{ui.ws.event("capabilities",{fileClipboardToRemote:"denied"});ui.ws.event("capabilities",fileSignals)},
    ui=>{ui.send("refresh");ui.ws.event("capabilities",{fileClipboardToRemote:"unknown"})},ui=>ui.onSynced(false),
    ui=>ui.ws.onclose(),ui=>ui.ws.event("ownership",{active:false},2),ui=>ui.unmount(),
  ]){
    const result=Promise.withResolvers()
    const ui=await clipboardHome({prepare:()=>late?result.promise:fileOffer})
    ui.ws.event("capabilities",fileSignals)
    const expected=reviewCommands(ui.ws.sent[0].viewId)
    const stale=ui.fileAction("prepare","toRemote"),pending=stale()
    if(!late)await pending
    assert.equal(ui.fileState.value.stage,late?"preparing":"review")
    const confirm=ui.fileAction("commit"),cancel=ui.fileAction("cancel")
    invalidate(ui)
    result.resolve(fileOffer)
    await pending
    await stale()
    await confirm()
    await cancel()
    assert.equal(ui.fileState.value.stage,"idle")
    assert.deepEqual(ui.commands,expected)
    ui.unmount()
    assert.deepEqual(ui.commands,expected)
  }
})

test("guest needs explicit ownership directions, home intersects original grants and requires a fresh replay",async()=>{
  const both={...grant,fileClipboard:true,fileClipboardToRemote:true,fileClipboardFromRemote:true}
  for(const payload of [grant,{...grant,fileClipboard:true,fileClipboardToRemote:true},both]){
    const guest=await previewGuest(fileV1)
    guest.ws.event("capabilities",fileSignals)
    guest.ack()
    guest.ws.event("ownership",payload,2)
    guest.toggle("clipboard")
    assert.equal(guest.fileAllowed("toRemote"),false)
    guest.ws.event("capabilities",fileSignals,2)
    assert.equal(guest.fileAllowed("toRemote"),payload===both)
    guest.rdp.share=async()=>assert.fail("guest tried to revoke")
    await guest.fileAction("revoke","toRemote")()
    assert.equal(guest.phase.value,"online")
    guest.unmount()
  }
  const replacement={...fileOffer,offerId:"a".repeat(32)}
  let selections=0
  const ui=await clipboardHome({from:false,prepare:()=>selections++?replacement:fileOffer})
  ui.ws.event("capabilities",fileSignals)
  await ui.fileAction("prepare","toRemote")()
  const viewId=ui.ws.sent[0].viewId
  const old=ui.fileAction("commit")
  ui.ws.event("ownership",{active:false},2)
  ui.ws.event("ready",ready,2)
  ui.ws.event("capabilities",fileSignals,2)
  ui.ack(2)
  ui.ws.event("ownership",both,3)
  ui.toggle("clipboard")
  assert.equal(ui.fileAllowed("toRemote"),false)
  ui.ws.event("capabilities",fileSignals,3)
  assert.equal(ui.fileAllowed("fromRemote"),false)
  await old()
  await ui.fileAction("prepare","toRemote")()
  const expected=[...reviewCommands(viewId),
    ["rdp_file_clipboard_prepare",{sid:"sid",viewId,controlToken:"new",generation:3,direction:"toRemote"}]]
  assert.deepEqual(ui.commands,expected)
  ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason:"expired"},3)
  assert.equal(ui.fileState.value.stage,"review")
  ui.ws.event("fileClipboardEnded",{offerId:replacement.offerId,reason:"expired"},3)
  assert.equal(ui.fileState.value.stage,"expired")
  ui.ws.onclose()
  await ui.resume()
  ui.ws.onopen()
  ui.ws.event("ready",size,3)
  ui.onSynced(true)
  ui.toggle("clipboard")
  await ui.fileAction("prepare","toRemote")()
  assert.deepEqual(ui.commands,expected)
  ui.unmount()
  assert.deepEqual(ui.commands,expected)
})

function unloadProtected(ui){
  const event=new Event("beforeunload",{cancelable:true})
  Object.defineProperty(event,"returnValue",{writable:true,value:false})
  ui.events.dispatchEvent(event)
  assert.equal(event.returnValue,event.defaultPrevented)
  return event.defaultPrevented
}

async function clipboardOffer(direction,options={}){
  const ui=await clipboardHome(options)
  ui.ws.event("capabilities",fileSignals)
  await ui.fileAction("prepare",direction)()
  await ui.fileAction("commit")()
  return ui
}

test("clipboard alone protects tab close, disconnect and reconnect once in both directions",async()=>{
  for(const locale of [zh,en]){
    assert.match(locale.fileClipLoss,/取消断开.*粘贴.*核实.*放弃|Cancel.*past.*verify.*abandon/)
    assert.doesNotMatch(locale.fileClipLoss,/删除|delete/i)
  }
  for(const direction of fileClipboard.fileDirections)for(const action of ["canClose","disconnect","reconnect","reconnectSharing"]){
    const ui=await clipboardOffer(direction)
    const state=ui.fileState.value,owner=ui.control.value
    const calls=ui.calls.slice(),commands=ui.commands.slice(),sent=ui.ws.sent.slice()
    const prompts=[]
    assert.equal(state.stage,direction==="toRemote"?"offered":"clipboardReady")
    assert.equal(unloadProtected(ui),true)
    ui.confirm(message=>{
      prompts.push(message)
      assert.equal(ui.canClose(),false)
      return false
    })
    const result=await ui[action]()
    if(action==="canClose")assert.equal(result,false)
    const message=action==="reconnectSharing"?"rdp.fileClipLoss\n\nrdp.restart":"rdp.fileClipLoss"
    assert.deepEqual(prompts,[message])
    assert.equal(ui.control.value,owner)
    assert.equal(ui.fileState.value,state)
    assert.deepEqual(ui.calls,calls)
    assert.deepEqual(ui.commands,commands)
    assert.deepEqual(ui.ws.sent,sent)
    ui.confirm(message=>{prompts.push(message);return true})
    const accepted=await ui[action]()
    if(action==="canClose")assert.equal(accepted,true)
    else assert.equal(unloadProtected(ui),false)
    assert.deepEqual(prompts,[message,message])
    ui.unmount()
    assert.deepEqual(ui.calls.filter(c=>c[0]==="delete"),[["delete",owner]])
  }
})

test("pending operations and uncertain references survive a canceled close and prompt blur",async()=>{
  for(const stage of ["preparing","review","committing","canceling","check"]){
    const wait=Promise.withResolvers()
    const ui=await clipboardHome({
      features:nativeCopyCaps,prepare:()=>stage==="preparing"?wait.promise:fileOffer,
      commit:()=>stage==="committing"?wait.promise:null,cancel:()=>wait.promise,
    })
    ui.ws.event("capabilities",fileSignals)
    let pending=ui.fileAction("prepare","fromRemote")()
    if(stage!=="preparing")await pending
    if(stage==="canceling")pending=ui.fileAction("cancel")()
    if(stage==="committing"||stage==="check")pending=ui.fileAction("commit")()
    if(stage==="check")await pending
    assert.equal(ui.fileState.value.stage,stage)
    assert.equal(unloadProtected(ui),true)
    const commands=ui.commands.slice(),prompts=[]
    ui.confirm(message=>{
      prompts.push(message)
      fileFocus(ui,false)
      fileFocus(ui,true)
      return false
    })
    ui.disconnect()
    assert.deepEqual(prompts,["rdp.fileClipLoss"])
    assert.deepEqual(ui.commands,commands)
    assert.equal(ui.fileState.value.stage,stage)
    assert.equal(ui.phase.value,"online")
    wait.resolve(stage==="preparing"?fileOffer:stage==="canceling"?true:null)
    await pending
    assert.notEqual(ui.fileState.value.stage,"clipboardReady")
    if(stage==="canceling")assert.equal(unloadProtected(ui),false)
    ui.unmount()
  }
})

test("one clipboard warning keeps the original sharing, exchange or mapping warning",async()=>{
  for(const [action,key] of [["disconnect","loss"],["pending","transferLoss"],["folder","mappingWarning"],
    ["mapping","mappingWarning"],["drive","revokeFilesWarning"],["text","revokeWarning"],["grant","fileClipRevokeWarning"]]){
    const folder=action==="folder"||action==="mapping"
    const ui=await clipboardOffer("toRemote",{drive:!folder,text:true,folder})
    if(action==="mapping"||action==="drive")ui.toggle("files")
    const prompts=[],effects=[]
    ui.files.value={outstanding:action==="pending",revoke:()=>effects.push("revoke"),cancelAll:()=>effects.push("cancel")}
    ui.rdp.share=async()=>{effects.push("share");return revokedDirections}
    ui.confirm(message=>{prompts.push(message);return false})
    if(action==="text")await ui.revokeText("to")
    else if(action==="grant")await ui.fileAction("revoke","fromRemote")()
    else if(action==="drive")await ui.fileRevoker.value()
    else if(action==="mapping")await ui.mappingRevoker.value()
    else await ui.disconnect()
    assert.deepEqual(prompts,["rdp.fileClipLoss\n\nrdp."+key])
    assert.deepEqual(effects,[])
    assert.equal(ui.fileState.value.stage,"offered")
    assert.equal(ui.commands.length,2)
    assert.ok(!ui.calls.some(c=>c[0]==="delete"))
    ui.unmount()
  }
})

test("no clipboard warning for grants, text, empty or unreadable lists, cancellation or ended offers",async()=>{
  for(const reason of ["idle","empty","check","cancel","expired","failed","changed","canceled"]){
    const ui=await clipboardHome({text:true,prepare:()=>reason==="empty"?null:reason==="check"?{}:fileOffer})
    ui.ws.event("capabilities",fileSignals)
    if(reason!=="idle")await ui.fileAction("prepare","toRemote")()
    if(ui.fileState.value.offer){
      await ui.fileAction("commit")()
      if(reason==="cancel")await ui.fileAction("cancel")()
      else ui.ws.event("fileClipboardEnded",{offerId:fileOffer.offerId,reason})
    }
    assert.equal(ui.fileState.value.offer,undefined)
    const prompts=[]
    ui.confirm(message=>{prompts.push(message);return false})
    assert.equal(unloadProtected(ui),false)
    assert.equal(ui.canClose(),true)
    await ui.disconnect()
    assert.deepEqual(prompts,[])
    assert.equal(ui.phase.value,"closed")
    ui.unmount()
  }
})

test("handover and remote termination never ask to discard clipboard offers or close a successor",async()=>{
  for(const action of ["move","closed","onclose","rotate"]){
    const ui=await clipboardOffer("toRemote")
    const prompts=[]
    ui.confirm(message=>{
      prompts.push(message)
      if(action==="rotate")ui.ws.event("ownership",{active:false},2)
      return true
    })
    if(action==="closed")ui.ws.event("closed",{})
    if(action==="onclose")ui.ws.onclose()
    if(action==="rotate")ui.disconnect()
    if(action==="move"){
      ui.move()
      assert.ok(ui.open)
      ui.ws.event("ownership",{active:false},2)
      ui.ws.event("ready",ready,2)
      assert.equal(ui.canClose(),true)
    }
    assert.equal(unloadProtected(ui),false)
    assert.deepEqual(prompts,action==="rotate"?["rdp.fileClipLoss"]:[])
    assert.ok(!ui.calls.some(c=>c[0]==="delete"))
    ui.unmount()
  }
})

test("guest disconnect warns for its own offer, returning control does not",async()=>{
  const commands=[],prompts=[]
  const guest=await previewGuest(fileV1,true,{files:{async invoke(command){
    commands.push(command)
    return command==="rdp_file_clipboard_prepare"?fileOffer:copiedReceipt
  }}})
  assert.equal(unloadProtected(guest),false)
  guest.ack()
  guest.ws.event("ownership",{...grant,drive:false,fileClipboard:true,fileClipboardToRemote:false,fileClipboardFromRemote:true},2)
  guest.ws.event("capabilities",fileSignals,2)
  guest.toggle("clipboard")
  await guest.fileAction("prepare","fromRemote")()
  await guest.fileAction("commit")()
  assert.equal(guest.fileState.value.stage,"clipboardReady")
  guest.confirm(message=>{prompts.push(message);return false})
  guest.disconnect()
  assert.equal(guest.phase.value,"online")
  await guest.requestReturn()
  assert.equal(guest.ws.sent.at(-1).type,"return")
  assert.equal(unloadProtected(guest),false)
  assert.deepEqual(prompts,["rdp.fileClipLoss"])
  assert.deepEqual(commands,["rdp_file_clipboard_prepare","rdp_file_clipboard_commit"])
  guest.unmount()
})

test("each sharing PUT preserves unrelated file, drive and text grants and requires confirmed shutdown",async()=>{
  for(const kind of ["drive","text","toRemote","fromRemote","last"]){
    const ui=await clipboardHome({drive:true,text:true,from:kind!=="last"})
    const puts=[]
    ui.rdp.share=async(_,request)=>{puts.push(request);return revokedDirections}
    if(kind==="drive"){ui.toggle("files");await ui.fileRevoker.value()}
    else if(kind==="text")await ui.revokeText("to")
    else {
      const revoke=ui.fileAction("revoke",kind==="last"?"toRemote":kind)
      ui.confirm(()=>false)
      await revoke()
      assert.equal(puts.length,0)
      ui.confirm(()=>true)
      await Promise.all([revoke(),revoke()])
    }
    assert.deepEqual(puts,[protocol.sharingRequest(true,kind!=="drive",kind!=="text",false,{
      toRemote:kind!=="toRemote" && kind!=="last",fromRemote:kind!=="fromRemote" && kind!=="last",
    })])
    assert.equal(ui.phase.value,"closed")
    assert.deepEqual(ui.commands,[])
    ui.unmount()
  }
  const ui=await clipboardHome()
  ui.rdp.share=async()=>({...revokedDirections,fileClipboardToRemote:true,fileClipboardFromRemote:false})
  await ui.fileAction("revoke","toRemote")()
  assert.equal(ui.phase.value,"revokeUnknown")
  assert.ok(ui.control.value)
  await ui.disconnect()
  ui.unmount()
})

test("file paths require the session drive choice and a current explicit RDPDR grant",async()=>{
  for(const handover of [true,false]){
    const ui=setup(false,handover,true,false,{})
    await ui.start(true)
    ui.toggle("files")
    const owner=ui.control.value
    assert.equal(ui.caps.value.fileTransfer,true)
    assert.equal(ui.pathAccess.value,undefined)
    for(const payload of [{textClipboard:true,fileClipboard:true},{fileTransferState:"negotiating"},
      {fileTransfer:true},{fileTransfer:null},{fileTransferState:"allowed",fileTransfer:false},{fileTransfer:"allowed"}]){
      ui.ws.event("capabilities",payload)
      assert.equal(ui.pathAccess.value,undefined)
      assert.equal(ui.driveBlocked.value,false)
    }
    ui.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"})
    const old=ui.pathAccess.value
    assert.ok(old(owner))
    assert.equal(old({...owner}),false)
    ui.ws.event("capabilities",{textClipboard:false})
    assert.ok(old(owner))
    ui.ws.event("capabilities",{fileTransferState:"denied"})
    assert.equal(ui.driveBlocked.value,true)
    assert.equal(old(owner),false)
    ui.ws.event("capabilities",{fileTransferState:"allowed"})
    assert.equal(old(owner),false)
    for(const key of ["active","visible","obstructed"]){
      const prior=ui.pathAccess.value
      assert.ok(prior(owner))
      ui.props[key]=key==="obstructed"
      assert.equal(prior(owner),false)
      ui.props[key]=key!=="obstructed"
      assert.equal(prior(owner),false)
    }
    const prior=ui.pathAccess.value
    ui.toggle("files")
    ui.toggle("files")
    assert.equal(prior(owner),false)
    assert.ok(ui.pathAccess.value(owner))
    const visible=ui.pathAccess.value
    ui.doc.hidden=true
    ui.doc.dispatchEvent(new Event("visibilitychange"))
    assert.equal(ui.pathAccess.value,undefined)
    ui.doc.hidden=false
    ui.doc.dispatchEvent(new Event("visibilitychange"))
    assert.equal(visible(owner),false)
    assert.ok(ui.pathAccess.value(owner))
    const beforeRefresh=ui.pathAccess.value
    ui.send("refresh")
    assert.equal(beforeRefresh(owner),false)
    for(const partial of [{fileTransfer:true},{textClipboard:true},{fileTransferState:"unknown"}]){
      ui.ws.event("capabilities",partial)
      assert.equal(ui.pathAccess.value,undefined)
    }
    ui.ws.event("capabilities",{fileTransferState:"allowed"})
    assert.ok(ui.pathAccess.value(owner))
    assert.equal(beforeRefresh(owner),false)
    ui.drive.value=false
    assert.equal(ui.pathAccess.value,undefined)
    ui.unmount()
  }
  const noDrive=setup()
  await noDrive.mounted()
  await noDrive.login()
  noDrive.ws.onopen()
  noDrive.ws.event("ready",size)
  noDrive.onSynced(true)
  noDrive.drive.value=true
  noDrive.toggle("files")
  noDrive.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"})
  assert.equal(noDrive.pathAccess.value,undefined)
  assert.equal(noDrive.fileRevoker.value,undefined)
  noDrive.unmount()
})

async function dropPanel(desktop){
  const ui=setup(false,true,true,desktop,{})
  await ui.start()
  const received=[]
  let revision=0
  ui.files.value={
    reserveDrop(){const request=++revision;return ()=>request===revision},
    invalidateSelection(){revision++},cancelAll(){revision++},relinquish(){revision++},
    offerLocal:paths=>received.push(paths),addFiles:files=>received.push(files.map(f=>f.name)),
    dropEntries:entries=>received.push(entries.map(e=>e.name)),
  }
  ui.received=received
  ui.submit=name=>desktop?ui.nativeDrop({paths:["/"+name]}):ui.drop({dataTransfer:{
    files:[new File(["x"],name)],items:[{kind:"file",webkitGetAsEntry:()=>null}],
  }})
  return ui
}

test("drop survives picker blur but not same-tick close, denial, obstruction, handover or a newer drop",async()=>{
  for(const desktop of [true,false]){
    const ui=await dropPanel(desktop)
    const first=ui.submit("first")
    ui.doc.hasFocus=()=>false
    ui.events.dispatchEvent(new Event("blur"))
    await first
    assert.deepEqual(ui.received,[[desktop?"/first":"first"]])
    ui.doc.hasFocus=()=>true
    ui.events.dispatchEvent(new Event("focus"))
    for(const change of [
      ()=>{ui.toggle("");ui.toggle("files")},
      ()=>{ui.props.obstructed=true;ui.props.obstructed=false},
      ()=>{ui.props.active=false;ui.props.active=true},
      ()=>{ui.pairing.value=true;ui.pairing.value=false},
      ()=>{ui.ws.event("capabilities",{fileTransfer:false});ui.ws.event("capabilities",{fileTransfer:true})},
      ()=>ui.files.value.cancelAll(),
    ]){
      const late=ui.submit("late")
      change()
      await late
      assert.equal(ui.received.length,1)
    }
    await Promise.all([ui.submit("old"),ui.submit("latest")])
    assert.deepEqual(ui.received.slice(1),[[desktop?"/latest":"latest"]])
    const retired=ui.submit("retired")
    ui.ws.event("ownership",{active:false},2)
    await retired
    assert.equal(ui.received.length,2)
    ui.unmount()
  }
})

test("incomplete drop metadata never silently uploads a subset or posts a stale warning",async()=>{
  const ui=await dropPanel(false)
  const file=new File(["x"],"regular"),folder=new File([],"directory")
  const entry={kind:"file",webkitGetAsEntry:()=>({name:"entry"})}
  for(const dataTransfer of [
    {files:[file,folder],items:[entry,{kind:"file"}]},
    {files:[file],items:[entry,entry]},
    {files:[folder],items:[]},
    {files:[file],items:[{kind:"file",webkitGetAsEntry(){throw Error("private")}}]},
  ]){
    ui.notice.value=""
    await ui.drop({dataTransfer})
    assert.equal(ui.notice.value,"rdp.useFolder")
    assert.deepEqual(ui.received,[])
  }
  const stale=ui.drop({dataTransfer:{files:[],items:[]}})
  ui.notice.value="current"
  await Promise.all([stale,ui.drop({dataTransfer:{files:[file],items:[entry]}})])
  assert.equal(ui.notice.value,"current")
  assert.deepEqual(ui.received,[["entry"]])
  ui.unmount()
})

const revokedFiles={drive:false,fileClipboard:false,textClipboard:false,requiresReconnect:true,disconnected:true}
const revokedDirections={...revokedFiles,textToRemote:false,textFromRemote:false,reason:"RDP_RECONNECT_REQUIRED"}
async function filePanel(directions=true,direct=true) {
  const ui=setup(false,direct,directions,false,{})
  await ui.start()
  ui.toggle("files")
  ui.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"})
  ui.transfers=[]
  ui.files.value={outstanding:true,revoke:()=>ui.transfers.push("abort"),
    relinquish:()=>ui.transfers.push("retire"),cancelAll:()=>ui.transfers.push("cancel")}
  ui.puts=[]
  ui.reply=Promise.withResolvers()
  ui.rdp.share=(owner,request)=>{ui.puts.push([owner,request]);return ui.reply.promise}
  return ui
}

test("file revocation warns about pending retrieval and transfers in both languages, cancel changes nothing",async()=>{
  for(const [locale,warning,home] of [[zh,/断开.*取消传输.*清空交换区.*取消.*保存/,/原标签/],
    [en,/disconnect.*cancel transfers.*clear the exchange.*cancel.*save/,/original tab/]]){
    const ui=await filePanel()
    const owner=ui.control.value,copy=ui.pathAccess.value
    const prompts=[]
    ui.confirm(key=>{prompts.push(locale[key.slice(4)]);return false})
    await ui.fileRevoker.value()
    assert.match(prompts[0],warning)
    assert.match(locale.revokeAtHome,home)
    assert.ok(locale.revokeDisconnect && locale.revokeCleanup && locale.revokeUnknown && locale.revokeFiles)
    assert.equal(copy(owner),true)
    ui.disconnect()
    assert.equal(prompts[1],locale.transferLoss)
    ui.files.value.outstanding=false
    await ui.fileRevoker.value()
    assert.match(prompts[2],warning)
    ui.disconnect()
    assert.equal(prompts[3],locale.loss)
    assert.equal(ui.control.value,owner)
    assert.equal(ui.phase.value,"online")
    assert.deepEqual(ui.transfers,[])
    assert.deepEqual(ui.puts,[])
    ui.unmount()
  }
})

test("only active home may revoke, even after remote denial, once with the existing text grant",async()=>{
  for(const direct of [false,true]) for(const directions of [false,true]){
    const ui=await filePanel(directions,direct)
    const click=ui.fileRevoker.value,owner=ui.control.value,copy=ui.pathAccess.value
    let prompts=0
    ui.confirm(()=>{prompts++;return true})
    for(const key of ["active","visible","obstructed"]){
      ui.props[key]=key==="obstructed"
      await click()
      assert.equal(ui.fileRevoker.value,undefined)
      ui.props[key]=key!=="obstructed"
    }
    ui.doc.hasFocus=()=>false
    ui.events.dispatchEvent(new Event("blur"))
    assert.equal(ui.fileRevoker.value,undefined)
    await click()
    ui.doc.hasFocus=()=>true
    ui.events.dispatchEvent(new Event("focus"))
    ui.pairing.value=true
    await click()
    ui.pairing.value=false
    ui.toggle("clipboard")
    await click()
    ui.toggle("files")
    assert.equal(prompts,0)
    ui.ws.event("capabilities",{fileTransfer:false})
    assert.equal(ui.driveBlocked.value,true)
    const pending=ui.fileRevoker.value()
    await click()
    ui.move()
    await ui.reconnect()
    ui.disconnect()
    ui.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"})
    ui.ws.event("ready",size)
    assert.equal(ui.phase.value,"revokingFiles")
    assert.equal(ui.open,undefined)
    assert.equal(ui.fileRevoker.value,undefined)
    assert.equal(copy(owner),false)
    assert.equal(prompts,1)
    assert.deepEqual(ui.transfers,["abort"])
    assert.deepEqual(ui.puts,[[owner,protocol.sharingRequest(directions,false,true,false)]])
    if(direct) ui.ws.event("closed",{})
    ui.ws.onclose()
    assert.equal(ui.phase.value,"revokingFiles")
    ui.reply.resolve(directions?revokedDirections:revokedFiles)
    await pending
    assert.equal(ui.phase.value,"closed")
    assert.equal(ui.detail.value,"")
    assert.equal(ui.control.value,undefined)
    ui.unmount()
    assert.equal(ui.calls.filter(c=>c==="login").length,1)
    assert.ok(!ui.calls.some(c=>c[0]==="delete"))
  }
})

test("socket rotation and losing authority during confirmation invalidate the rendered action",async()=>{
  const ui=await filePanel(),old=ui.fileRevoker.value
  ui.ws.onclose()
  await ui.resume()
  ui.ws.onopen()
  ui.ws.event("ready",size)
  ui.onSynced(true)
  ui.toggle("files")
  await old()
  ui.confirm(()=>{ui.ws.event("ownership",{active:false},2);return true})
  await ui.fileRevoker.value()
  assert.deepEqual(ui.puts,[])
  assert.equal(ui.control.value,undefined)
  assert.ok(!ui.transfers.includes("abort"))
  ui.unmount()
})

test("closing the tab during PUT only needs a fallback DELETE if termination remains unconfirmed",async()=>{
  for(const result of [revokedDirections,Error("offline"),Error("RDP_CLEANUP_PENDING")]){
    const ui=await filePanel(),owner=ui.control.value,pending=ui.fileRevoker.value()
    ui.unmount()
    assert.ok(!ui.calls.some(c=>c[0]==="delete"))
    if(result instanceof Error) ui.reply.reject(result)
    else ui.reply.resolve(result)
    await pending
    assert.deepEqual(ui.calls.filter(c=>c[0]==="delete"),result.message==="offline"?[["delete",owner]]:[])
  }
})

test("missing or contradictory revocation evidence keeps authority for explicit disconnect even after transport loss",async()=>{
  for(const result of [null,revokedFiles,{...revokedDirections,drive:true},{...revokedDirections,fileClipboard:true},
    {...revokedDirections,disconnected:false},{...revokedDirections,textFromRemote:true},
    {...revokedDirections,requiresReconnect:false},Error("timeout private")]){
    const ui=await filePanel(),owner=ui.control.value
    const pending=ui.fileRevoker.value()
    ui.ws.onclose()
    if(result instanceof Error) ui.reply.reject(result)
    else ui.reply.resolve(result)
    await pending
    await ui.resume()
    assert.equal(ui.phase.value,"revokeUnknown")
    assert.equal(ui.detail.value,"rdp.revokeDisconnect")
    assert.equal(ui.control.value,owner)
    assert.equal(ui.fileRevoker.value,undefined)
    const deletes=[]
    ui.rdp.close=async c=>{deletes.push(c);if(deletes.length===1)throw Error("offline");return {closed:true}}
    await ui.disconnect()
    assert.equal(ui.control.value,owner)
    assert.equal(ui.phase.value,"revokeUnknown")
    await Promise.all([ui.disconnect(),ui.disconnect()])
    assert.deepEqual(deletes,[owner,owner])
    assert.equal(ui.phase.value,"closed")
    assert.equal(ui.puts.length,1)
    ui.unmount()
  }
})

test("closed before or after a lost response and server cleanup pending never imply confirmed cleanup",async()=>{
  for(const order of ["first","last","cleanup"]){
    const ui=await filePanel(),pending=ui.fileRevoker.value()
    if(order==="first") ui.ws.event("closed",{})
    ui.reply.reject(Error(order==="cleanup"?"conflict: RDP_CLEANUP_PENDING":"timeout"))
    await pending
    if(order==="last") ui.ws.event("closed",{})
    assert.equal(ui.phase.value,"closed")
    assert.equal(ui.detail.value,"rdp.revokeCleanup")
    assert.equal(ui.control.value,undefined)
    ui.unmount()
    assert.ok(!ui.calls.some(c=>c[0]==="delete"))
  }
})

test("guest preview and controller cannot revoke, late home PUT cannot close a returned or new session",async()=>{
  const guest=await previewGuest({fileTransfer:true,fileTransferState:"allowed"},false)
  guest.toggle("files")
  assert.equal(guest.fileRevoker.value,undefined)
  guest.ack()
  guest.ws.event("ownership",grant,2)
  assert.equal(guest.fileRevoker.value,undefined)
  guest.unmount()
  const ui=await filePanel(),old=ui.fileRevoker.value
  const pending=old()
  ui.ws.event("ownership",{active:false},2)
  ui.ws.event("ready",ready,2)
  ui.ack(2)
  ui.ws.event("ownership",{...grant,controlToken:"returned"},3)
  assert.equal(ui.phase.value,"revokeUnknown")
  assert.equal(ui.control.value.controlToken,"returned")
  await ui.disconnect()
  await ui.reconnect()
  ui.drive.value=true
  await ui.login()
  ui.ws.onopen()
  ui.ws.event("ready",size)
  ui.onSynced(true)
  ui.toggle("files")
  await old()
  ui.reply.resolve(revokedDirections)
  await pending
  assert.equal(ui.phase.value,"online")
  assert.equal(ui.puts.length,1)
  assert.equal(typeof ui.fileRevoker.value,"function")
  ui.unmount()
})

test("an explicit sharing revocation cannot be undone by an RDPDR capability alone",async()=>{
  const ui=setup()
  await ui.start()
  ui.toggle("files")
  ui.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"})
  const copy=ui.pathAccess.value
  assert.ok(copy(ui.control.value))
  ui.rdp.share=async(_,request)=>({...request,drive:false,disconnected:false,requiresReconnect:true})
  await ui.revokeText("both")
  ui.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"})
  assert.equal(ui.fileRevoker.value,undefined)
  assert.equal(copy(ui.control.value),false)
  assert.equal(ui.pathAccess.value,undefined)
  assert.equal(ui.drive.value,true)
  ui.unmount()
})

test("preview, retired owners and resumed sockets cannot lend a path grant to the next controller",async()=>{
  const home=setup(),guest=await previewGuest({fileTransfer:true,fileTransferState:"allowed"},false)
  await home.start()
  home.toggle("files")
  home.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"})
  const owner=home.control.value,access=home.pathAccess.value
  assert.ok(access(owner))
  home.pairing.value=true
  assert.equal(access(owner),false)
  guest.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"})
  guest.ack()
  assert.equal(guest.pathAccess.value,undefined)
  home.ws.event("ownership",{active:false},2)
  guest.ws.event("ownership",grant,2)
  guest.toggle("files")
  assert.equal(guest.driveStatus.value,"unknown")
  assert.equal(guest.pathAccess.value,undefined)
  guest.ws.event("capabilities",{textClipboard:true},2)
  guest.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"},1)
  assert.equal(guest.pathAccess.value,undefined)
  guest.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"},2)
  const guestAccess=guest.pathAccess.value,guestOwner=guest.control.value
  assert.ok(guestAccess(guestOwner))
  assert.equal(access(owner),false)
  home.ws.event("ready",ready,2)
  home.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"},2)
  home.ack(2)
  guest.ws.event("ownership",{active:false},3)
  home.ws.event("ownership",{...grant,controlToken:"returned"},3)
  home.toggle("files")
  assert.equal(guestAccess(guestOwner),false)
  assert.equal(home.pathAccess.value,undefined)
  home.ws.event("capabilities",{fileTransferState:"allowed"},3)
  const current=home.control.value,prior=home.pathAccess.value,oldSocket=home.ws
  assert.ok(prior(current))
  assert.equal(access(owner),false)
  oldSocket.onclose()
  await home.resume()
  home.ws.onopen()
  home.ws.event("ready",size,3)
  home.onSynced(true)
  home.toggle("files")
  oldSocket.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"},3)
  assert.equal(home.pathAccess.value,undefined)
  home.ws.event("capabilities",{fileTransfer:true,fileTransferState:"allowed"},3)
  assert.ok(home.pathAccess.value(current))
  assert.equal(prior(current),false)
  home.unmount()
  guest.unmount()
})

test("only a paired Tauri guest with explicit capabilities promotes after preview ACK and ownership",async()=>{
  for(const [patch,desktop,enabled] of [[{},true,true],[{},false,false],[{nativeWindow:false},true,false],
    [{nativeWindow:undefined},true,false],[{nativeWindow:"true"},true,false],[{renderers:["canvas2d"]},true,false]]){
    const guest=await previewGuest(patch,desktop)
    assert.equal(guest.port.desktopDirect,desktop)
    assert.equal(guest.target===rendezvousId,desktop)
    assert.deepEqual(guest.calls.at(-1),["reset",1280,720,true,undefined,true])
    guest.ws.event("ownership",grant,2)
    guest.ack()
    guest.ack()
    guest.ws.event("ownership",{...grant,controlToken:" "},2)
    guest.ws.event("ownership",grant,3)
    assert.deepEqual(guest.activations,[])
    guest.ws.event("ownership",grant,2)
    guest.ws.event("ownership",grant,2)
    assert.deepEqual(guest.activations,[enabled?{sid:"sid",viewId:rendezvousId,controlToken:"new"}:undefined])
    assert.deepEqual(guest.ws.sent.map(m=>m.type),["attach","ack"])
    guest.pagehide()
    guest.unmount()
    assert.deepEqual(guest.ws.sent.map(m=>m.type),["attach","ack","return"])
    assert.equal(guest.control.value,undefined)
    assert.ok(!guest.calls.some(c=>c[0]==="delete"))
  }
})

test("independent GPU probes cannot change the Tauri direct handover target",async()=>{
  const canvas={...nativeCaps,renderers:["canvas2d"]}
  const legacy={...nativeCaps,nativeWindow:undefined}
  for(const [homeCaps,guestCaps,promote] of [[nativeCaps,canvas,false],[nativeCaps,legacy,false],
    [canvas,nativeCaps,true],[legacy,nativeCaps,true],[legacy,legacy,false]]){
    const home=setup(false,true,undefined,true),guest=setup(true,true,undefined,true)
    home.rdp.capabilities=async()=>homeCaps
    guest.rdp.capabilities=async()=>guestCaps
    const bindings=[]
    guest.screen.value.activate=binding=>bindings.push(binding)
    await home.start()
    home.move()
    await guest.mounted()
    assert.equal(home.open.desktopDirect,true)
    assert.equal(guest.port.desktopDirect,true)
    assert.equal(guest.target,rendezvousId)
    await home.open.approve(home.port,guest.target)
    assert.deepEqual(home.calls.at(-1),["ticket","old",rendezvousId,1,"handover"])
    guest.port.onmessage({data:home.messages[0]})
    guest.ws.onopen()
    assert.equal(guest.ws.sent[0].viewId,rendezvousId)
    guest.ws.event("ready",ready)
    guest.ack()
    assert.deepEqual(bindings,[])
    guest.ws.event("ownership",grant,2)
    home.ws.event("ownership",{active:false},2)
    assert.ok(home.moved.value && guest.interactive.value)
    assert.deepEqual(bindings,[promote?{sid:"sid",controlToken:"new",viewId:rendezvousId}:undefined])
  }
})

test("main native rendering remains independent of guest capability and legacy relay stays canvas",async()=>{
  for(const handover of [false,true]){
    const home=setup(false,handover,undefined,true)
    home.rdp.capabilities=async()=>({...nativeCaps,handover,nativeWindow:!handover})
    await home.start()
    assert.equal(home.calls.at(-1)[4].controlToken,"old")
    home.move()
    assert.equal(home.open.desktopDirect,handover)
    const guest=setup(true,handover,undefined,true)
    guest.rdp.capabilities=home.rdp.capabilities
    await guest.mounted()
    assert.equal(guest.port.desktopDirect,handover)
    if(!handover){
      guest.port.onmessage({data:{type:"size",...size}})
      assert.deepEqual(guest.calls.at(-1),["reset",1280,720])
      assert.equal(guest.sockets.length,0)
    }
  }
})

test("native guest refuses a ticket addressed to another window",async()=>{
  const guest=setup(true,true,undefined,true)
  guest.rdp.capabilities=async()=>nativeCaps
  await guest.mounted()
  guest.port.onmessage({data:{sid:"sid",viewId:crypto.randomUUID(),generation:1,ticket:"once"}})
  assert.equal(guest.phase.value,"error")
  assert.equal(guest.sockets.length,0)
  assert.equal(guest.control.value,undefined)
  assert.deepEqual(guest.messages,[])
})

test("guest return waits for detach, reclaim or close fences late completion without DELETE",async()=>{
  for(const outcome of ["return","reclaim","simultaneous","close"]){
    const guest=await previewGuest()
    guest.ack()
    guest.ws.event("ownership",grant,2)
    const pending=Promise.withResolvers()
    guest.screen.value.bindNative=()=>pending.promise
    guest.screen.value.retireNative=()=>guest.calls.push("retired")
    const returning=guest.requestReturn()
    assert.equal(guest.ws.sent.at(-1).type,"ack")
    if(outcome==="reclaim") guest.ws.event("ownership",{active:false},3)
    if(outcome==="simultaneous") guest.ws.event("nativeFallback",{reason:"handover"},2)
    if(outcome==="close") guest.pagehide()
    pending.resolve()
    await returning
    assert.equal(guest.ws.sent.filter(m=>m.type==="return").length,outcome==="return"?1:0)
    assert.ok(!guest.calls.some(c=>c[0]==="delete"))
  }
})

test("server handover fallback retires native once, failed handover can restore the current owner",async()=>{
  const guest=await previewGuest()
  guest.ack()
  guest.ws.event("ownership",grant,2)
  const log=[]
  guest.screen.value.retireNative=()=>log.push("retire")
  guest.screen.value.bindNative=async binding=>log.push(binding.controlToken)
  guest.ws.event("nativeFallback",{reason:"handover"},2)
  guest.ws.event("handoverFailed",{},2)
  assert.deepEqual(log,["retire","new"])
  assert.ok(guest.interactive.value)
})

for (const [isTauri,native] of [[true,true],[true,false],[false,false]]) test((native ? "Native" : isTauri ? "Tauri" : "Web")+" private rendezvous, one-shot view ID, no URL authorization", { timeout:3000 }, async () => {
  const parent = { setTimeout }
  const guest = { setTimeout, opener:parent }
  const site = new URL("https://app.example/index.html?unrelated=secret")
  let childUrl, nativeListener, messageListener, childPort
  const started = Promise.withResolvers()
  const paired = Promise.withResolvers()
  const listeners = new Set()
  class WebviewWindow {
    constructor(label, options) {
      this.label = label
      assert.equal(options.dragDropEnabled,true)
      childUrl = new URL(options.url)
      WebviewWindow.current=this
      started.resolve()
    }
    async once(){}
    async listen(name,callback){
      assert.equal(name,"rdp-pair")
      nativeListener = callback
      listeners.add(callback)
      return () => listeners.delete(callback)
    }
    async emitTo(label,name,payload){
      assert.equal(label,this.label)
      assert.equal(name,"rdp-pair")
      nativeListener({payload})
    }
  }
  parent.open = url => {
    childUrl = new URL(url)
    started.resolve()
    return {
      postMessage(data,origin){
        assert.equal(origin,site.origin)
        messageListener({data,origin,source:parent})
      },
    }
  }
  guest.addEventListener = (_,callback) => {
    messageListener = callback
    listeners.add(callback)
    const data = {rendezvous:childUrl.searchParams.get("rendezvous"), name:crypto.randomUUID()}
    callback({data,origin:"https://other.example",source:parent})
    callback({data,origin:site.origin,source:{}})
  }
  guest.removeEventListener = (_,callback)=>listeners.delete(callback)
  const create = new Function("window","location","isTauri","platform",pairingCode)
  const platform = { WebviewWindow,getCurrentWebviewWindow:()=>WebviewWindow.current }
  const home = create(parent,site,isTauri,platform)
  const cancel = home.openRdpWindow("Desktop",(port,id)=>paired.resolve({port,id}),()=>paired.reject(Error("timeout")),native)
  let homePort
  try {
    await started.promise
    assert.deepEqual([...childUrl.searchParams.keys()],["newwin","kind","rendezvous"])
    assert.equal(childUrl.hash,"")
    const id = native ? childUrl.searchParams.get("rendezvous") : crypto.randomUUID()
    const child = create(guest,childUrl,isTauri,platform)
    childPort = await child.pairRdpWindow(id,native)
    const result = await paired.promise
    homePort = result.port
    assert.equal(result.id,id)
    assert.equal(homePort.name,childPort.name)
    assert.notEqual(homePort.name,childUrl.searchParams.get("rendezvous"))
    assert.equal(listeners.size,0)
    if (!isTauri) assert.equal(guest.opener,null)
  } finally { cancel(); homePort?.close(); childPort?.close() }
})

test("ticket request uses current generation, the owner header and no credential in the URL", async () => {
  const source = readFileSync(new URL("../../api/rdp.ts", import.meta.url), "utf8")
    .replace(/^import .*$/gm,"").replace(/^export /gm,"")
  const api = new Function("request",stripTypeScriptTypes(source)+";return rdp")((url,options)=>({url,options}))
  const owner = {sid:"sid",controlToken:"private"}
  const {url,options} = api.ticket(owner,"guest",7,"handover")
  assert.equal(url,"/api/rdp/sessions/sid/tickets")
  assert.equal(options.method,"POST")
  assert.equal(options.headers["X-RDP-Control"],"private")
  assert.deepEqual(options.json,{viewId:"guest",generation:7,purpose:"handover"})
  assert.deepEqual(api.ticket(owner,"home").options.json,{viewId:"home",generation:1,purpose:"resume"})
})

test("hidden preview and first visible desktop acknowledge only after a full canvas publish",async()=>{
  const [frames,native,web]=await Promise.all([import("../rdpFrame.ts"),import("../rdpNative.ts"),import("../rdpWeb.ts")])
  const setup=readFileSync(new URL("../../components/RdpScreen.vue",import.meta.url),"utf8")
    .split("</script>")[0].split('<script setup lang="ts">')[1].replace(/^import .*$/gm,"")
  const log=[]
  const ref=value=>({value})
  const doc={hidden:true,hasFocus:()=>true,createElement:()=>({
    addEventListener(){},getContext:()=>({putImageData(){log.push("stage")},drawImage(){log.push("publish")}}),
  })}
  const props={visible:false,active:true}
  const watchers=[]
  const bindings={...diagnosticsHelpers,shallowReactive:value=>value,...protocol,...frames,...native,...web,createRdpIme,defineProps:()=>props,
    defineEmits:()=>((name,type)=>{if(name==="send") log.push(type)}),
    useI18n:()=>({t:k=>k}),ref,computed:f=>({ get value(){return f()} }),
    nextTick:fn=>Promise.resolve().then(fn),watch(get,notify){if(typeof get==="function") watchers.push({get,notify})},onMounted(){},onBeforeUnmount(){},defineExpose(){},
    document:doc,cancelAnimationFrame(){},isTauri:false,openGpu:async()=>{throw Error("wasm")},
  }
  globalThis.document=doc
  globalThis.ImageData=class{}
  try {
    const screen=new Function(...Object.keys(bindings),stripTypeScriptTypes(setup)+
      ";return {canvas,reset,accept,enabled,vw,vh,pageVisible}")(...Object.values(bindings))
    screen.canvas.value={replaceChildren(){}}
    screen.reset(2,1,true,undefined,true)
    await screen.accept(new Uint32Array([1,1,1,0,1,1,0,0,2,1,0,8,0,0]).buffer)
    assert.deepEqual(log,["stage","publish","ack"])
    assert.equal(screen.enabled(),false)
    await screen.accept(new Uint32Array([1,1,2,1,0,1,0,0,2,1,0,8,0,0]).buffer)
    assert.deepEqual(log,["stage","publish","ack"])

    log.length=0
    props.visible=screen.pageVisible.value=true
    screen.reset(2,1,true,undefined,false,true)
    await screen.accept(new Uint32Array([1,1,1,0,1,1,0,0,2,1,0,8,0,0]).buffer)
    assert.deepEqual(log,[])
    const before=watchers.map(w=>w.get())
    screen.vw.value=2
    screen.vh.value=1
    watchers.forEach(({get,notify},i)=>{if(before[i]===false && get()===true) notify(true)})
    await new Promise(resolve=>setImmediate(resolve))
    assert.deepEqual(log,["stage","publish","ack"])
  } finally {delete globalThis.document;delete globalThis.ImageData}
})

test("screen IPC simulation fences late layout and expired detach, keeps live detach failure fatal",async()=>{
  const [frames,native,web]=await Promise.all([import("../rdpFrame.ts"),import("../rdpNative.ts"),import("../rdpWeb.ts")])
  const source=readFileSync(new URL("../../components/RdpScreen.vue",import.meta.url),"utf8")
    .split("</script>")[0].split('<script setup lang="ts">')[1].replace(/^import .*$/gm,"")
    .replaceAll('import("@tauri-apps/api/core")',"Promise.resolve(core)")
  const ref=value=>({value})
  const log=[]
  const tick=()=>new Promise(resolve=>setImmediate(resolve))
  const first=Promise.withResolvers()
  const bindings={...diagnosticsHelpers,shallowReactive:value=>value,...protocol,...frames,...native,...web,createRdpIme,defineProps:()=>({visible:true,active:true}),
    defineEmits:()=>((name,type)=>{if(name!=="synced")log.push([name,type])}),
    useI18n:()=>({t:k=>k}),ref,computed:f=>({get value(){return f()}}),
    nextTick:fn=>Promise.resolve().then(fn),watch(){},onMounted(){},onBeforeUnmount(){},defineExpose(){},
    document:{hidden:false},window:{devicePixelRatio:1,setTimeout:()=>0},cancelAnimationFrame(){},isTauri:true,
    nativeRect:()=>({x:0,y:0,width:320,height:240}),
    core:{async invoke(command,args){
      const token=(args.layout??args).controlToken
      log.push([command,token])
      return command==="rdp_native_layout" && (token!=="first" || first.promise)
    }},
  }
  const screen=new Function(...Object.keys(bindings),stripTypeScriptTypes(source)+
    ";return {canvas,viewport,reset,accept,activate,bindNative,native,vw,vh}")(...Object.values(bindings))
  screen.canvas.value={replaceChildren(){}}
  screen.viewport.value={}
  screen.vw.value=320
  screen.vh.value=240
  const owner={sid:"sid",viewId:rendezvousId,controlToken:"first"}
  screen.reset(2,1,true,undefined,true)
  await tick()
  assert.deepEqual(log,[])
  screen.activate(owner)
  await tick()
  assert.deepEqual(log,[["rdp_native_layout","first"]])
  await screen.accept(new Uint32Array([1,1,1,0,1,1,0,0,2,1,0,8,0,0]).buffer)
  screen.reset()
  first.resolve(true)
  await tick()
  assert.deepEqual(log,[["rdp_native_layout","first"],["rdp_native_detach","first"]])
  assert.equal(screen.native.reserved,false)
  screen.reset(2,1,true,{...owner,controlToken:"second"})
  await tick()
  assert.ok(screen.native.active)
  await screen.bindNative()
  assert.deepEqual(log.slice(2),[["rdp_native_layout","second"],["rdp_native_detach","second"],["failed","detach"]])
})

test("directional sharing always matches the aggregate and omits new fields on legacy servers",async()=>{
  for (const to of [true,false]) for (const from of [true,false]) {
    const legacy={drive:true,fileClipboard:false,textClipboard:to||from}
    assert.deepEqual(protocol.sharingRequest(false,true,to,from),legacy)
    assert.deepEqual(protocol.sharingRequest(true,true,to,from),{...legacy,textToRemote:to,textFromRemote:from})
  }
  for(const enabled of [undefined,false,true]){
    const home=setup(false,true,enabled)
    await home.start()
    assert.deepEqual(home.calls.find(c=>c?.drive),protocol.sharingRequest(!!enabled,true,true,false))
    let body
    home.rdp.share=async(owner,sharing)=>{
      assert.equal(owner.controlToken,"old")
      body=sharing
      return {...sharing,requiresReconnect:false,disconnected:false}
    }
    home.outbound.value="clear me"
    await home.revokeText(enabled?"to":"both")
    assert.deepEqual(body,protocol.sharingRequest(!!enabled,true,false,false))
    assert.equal(home.toRemote.value,false)
    assert.equal(home.outbound.value,"")
    home.unmount()
  }
})

test("guest respects individual WS directions, missing or inconsistent grants fail closed",async()=>{
  for(const [fields,to,from] of [
    [{textToRemote:true,textFromRemote:false},true,false],
    [{textToRemote:false,textFromRemote:true},false,true],
    [{textToRemote:true},false,false],
    [{},false,false],
    [{textClipboard:false,textToRemote:true,textFromRemote:true},false,false],
  ]){
    const guest=setup(true,true,true)
    await guest.mounted()
    guest.port.onmessage({data:{sid:"sid",viewId:guest.target,generation:1,ticket:"once"}})
    guest.ws.onopen()
    guest.ws.event("ready",ready)
    guest.ack()
    guest.ws.event("ownership",{...grant,...fields},2)
    assert.deepEqual([guest.toRemote.value,guest.fromRemote.value],[to,from])
    guest.send("clipboard",{text:"out"})
    assert.equal(guest.ws.sent.at(-1).type==="clipboard",to)
    guest.ws.event("clipboard",{text:"in"},2)
    assert.equal(guest.inbound.value,from?"in":"")
    guest.ws.event("capabilities",{textClipboard:false},2)
    assert.equal(guest.inbound.value,"")
    guest.unmount()
  }
})

test("home intersects grants, remounts file panel on rotation and retries resume without DELETE",async()=>{
  const home=setup(false,true,true)
  await home.start()
  const revision=home.filesRevision.value
  home.ws.event("ownership",{active:false},2)
  home.ws.event("ready",ready,2)
  home.ack(2)
  home.ws.event("ownership",{...grant,textToRemote:true,textFromRemote:true},3)
  assert.equal(home.toRemote.value,true)
  assert.equal(home.fromRemote.value,false)
  assert.ok(home.filesRevision.value>revision)
  const rotated=home.filesRevision.value
  home.ws.onclose()
  const ticket=home.rdp.ticket
  home.rdp.ticket=async()=>{throw Error("RDP_VIEW_ACTIVE_OR_EXPIRED")}
  await home.resume()
  assert.equal(home.phase.value,"detached")
  assert.equal(home.calls.some(c=>c[0]==="delete"),false)
  home.rdp.ticket=ticket
  await home.resume()
  home.ws.onopen()
  home.ws.event("ready",size,3)
  assert.ok(home.filesRevision.value>rotated)
  assert.equal(home.control.value.controlToken,"new")
  home.unmount()
})

test("the current host protocol controls duplicate dispatch and an existing recovering tab takes priority",()=>{
  const source=readFileSync(new URL("../../composables/useTabs.ts",import.meta.url),"utf8")
  const body=["findHostNode","openHost","duplicateTab"].map(name=>{
    const start=source.indexOf("function "+name+"(")
    const indent=name==="findHostNode"?"":"  "
    return source.slice(start,source.indexOf("\n"+indent+"}",start)+indent.length+2)
  }).join("\n")
  const current={type:"host",id:12,key:"host-12",protocol:"rdp",label:"edited",port:"3389"}
  const old={hostId:12,hostKey:current.key,key:"old",kind:"ssh"}
  const tabs={value:[old]}, activated=[], refs=new Map()
  const bindings={tabs,uncheckedTabs:{value:new Set()},rdpRefs:refs,hostProtocol:protocol.hostProtocol,
    hostStore:{tree:[current],findHost:()=>current},activateTab:key=>activated.push(key),
    recordRecentHost(){},hostsPinned:{value:true}}
  const api=new Function(...Object.keys(bindings),"let tabSeq=0;"+stripTypeScriptTypes(body)+
    ";return {openHost,duplicateTab}")(...Object.values(bindings))
  api.duplicateTab(old.key)
  assert.equal(tabs.value[1].kind,"rdp")
  tabs.value.push({...tabs.value[1],key:"recovering",status:"closed"})
  refs.set("recovering",{canResume:()=>true,reopen:()=>activated.push("resume")})
  api.openHost(current)
  assert.deepEqual(activated.slice(-2),["recovering","resume"])
  assert.equal(tabs.value.length,3)
  current.protocol="telnet"
  current.port="23"
  api.duplicateTab("recovering")
  assert.equal(tabs.value.at(-1).kind,"telnet")
  assert.equal(tabs.value.at(-1).hostInfo.port,"23")
})

test("editing only infers the password prompt from explicit absence and preserves untouched credentials",()=>{
  const source=readFileSync(new URL("../../components/HostForm.vue",import.meta.url),"utf8")
  const initial=source.slice(source.indexOf("function initialAskPassword"),source.indexOf("const askPassword ="))
  const save=source.slice(source.indexOf("if (switched.value || form.password.length"),source.indexOf("if (switched.value) {"))
  const edit=new Function("props","ask","password",stripTypeScriptTypes(initial)+
    "const askPassword={value:ask??initialAskPassword()},form={password},payload={},switched={value:false};"+
    save+";return [askPassword.value,payload]")
  for(const flag of [undefined,null,0,"false",true,false]){
    const props={mode:"edit",initial:{protocol:"rdp",has_password:flag}}
    assert.deepEqual(edit(props,undefined,""),[flag===false,{}])
    assert.deepEqual(edit(props,false,"new"),[false,{password:"new"}])
    if(flag!==false)assert.deepEqual(edit(props,true,""),[true,{password:""}])
    props.initial.protocol="ssh"
    assert.deepEqual(edit(props,undefined,""),[false,{}])
  }
})

test("inactive visible canvas receives the latest same-generation shape without enabling input",async()=>{
  const ui=setup(),received=[]
  await ui.start()
  ui.screen.value.remoteCursor=p=>received.push(p.shape.kind)
  const cursor=(kind,generation=1)=>ui.ws.event("cursor",{epoch:7,position:null,shape:{kind}},generation)
  cursor("hidden")
  ui.props.active=false
  assert.equal(ui.interactive.value,false)
  cursor("default")
  cursor("hidden",2)
  ui.props.visible=false
  cursor("hidden")
  ui.props.visible=ui.props.active=true
  assert.deepEqual(received,["hidden","default"])
  ui.unmount()
})

test("reopening a detached tab resumes once and never deletes a recoverable session",async()=>{
  const ui=setup(),ticket=Promise.withResolvers()
  await ui.start()
  ui.ws.onclose()
  let requests=0
  ui.rdp.ticket=()=>{requests++;return ticket.promise}
  const first=ui.reopen()
  await ui.reopen()
  await ui.reconnect()
  assert.equal(requests,1)
  ticket.resolve({generation:1,ticket:"again"})
  await first
  assert.equal(ui.sockets.length,2)
  assert.equal(ui.calls.filter(c=>c==="login").length,1)
  assert.ok(!ui.calls.some(c=>c[0]==="delete"))
  ui.unmount()
})

test("text revocation cannot trust partial or contradictory disconnect receipts",async()=>{
  for(const directional of [true,false])for(const result of [
    {disconnected:true},{...revokedDirections,drive:undefined},{...revokedDirections,fileClipboard:undefined},
    {...revokedDirections,textFromRemote:undefined},{...revokedDirections,fileClipboardToRemote:false},
    {...revokedDirections,textToRemote:true},{...revokedDirections,requiresReconnect:false},
    {...revokedDirections,reason:"private"},{...revokedDirections,fileClipboard:true},
  ]){
    const ui=setup(false,true,directional)
    await ui.start()
    const owner=ui.control.value
    ui.rdp.share=async()=>result
    await ui.revokeText(directional?"to":"both")
    assert.equal(ui.control.value,owner)
    assert.equal(ui.toRemote.value,false)
    assert.equal(ui.notice.value,"rdp.sharingUnknown")
    await ui.disconnect()
    assert.equal(ui.phase.value,"closed")
    assert.deepEqual(ui.calls.filter(c=>c[0]==="delete"),[["delete",owner]])
    ui.unmount()
  }
})

test("explicit close needs the exact acknowledgement and keeps retry available",async()=>{
  for(const mapped of [true,false])for(const reply of [null,{},true,{closed:1},{closed:false},{closed:true,error:"private"}]){
    const ui=mapped?await mappedHome():setup()
    if(!mapped)await ui.start()
    const owner=ui.control.value,close=ui.rdp.close
    ui.rdp.close=async()=>reply
    await ui.disconnect()
    assert.equal(ui.phase.value,"revokeUnknown")
    assert.equal(ui.control.value,owner)
    assert.equal(ui.detail.value,mapped?"rdp.mappingUnknown":"rdp.closeFailed")
    ui.rdp.close=close
    await ui.disconnect()
    assert.equal(ui.phase.value,"closed")
    assert.equal(ui.control.value,undefined)
    ui.unmount()
  }
})

test("exchange warnings use fixed bilingual messages without terminating the session",async()=>{
  const ui=setup()
  await ui.start()
  for(const [code,key] of Object.entries({RDP_DRIVE_LIMIT:"quota",RDP_FILE_IO:"fileError",
    RDP_FILE_UNSAFE:"exchangeUnsafe",RDP_FILE_NOT_READY:"notReady"})){
    ui.ws.event("fileWarning",{code})
    assert.equal(ui.notice.value,"rdp."+key)
    assert.ok(zh[key] && en[key])
    for(const payload of [{code:"private"},{code:"RDP_FILE_IO",extra:"private"}]){
      ui.ws.event("fileWarning",payload)
      assert.equal(ui.notice.value,"rdp."+key)
    }
    assert.equal(ui.phase.value,"online")
    assert.equal(ui.ws.readyState,1)
  }
  ui.unmount()
})

test("revocation is fenced by socket and server disconnect never triggers another DELETE",async()=>{
  for(const stale of [false,true]){
    const home=setup(false,true,true)
    await home.start()
    const result=Promise.withResolvers()
    home.rdp.share=()=>result.promise
    const pending=home.revokeText("to")
    if(stale) home.ws.onclose()
    result.resolve(revokedDirections)
    await pending
    assert.equal(home.phase.value,stale?"detached":"closed")
    assert.equal(home.calls.some(c=>c[0]==="delete"),false)
    home.unmount()
  }
})

test("snapshot and directional update use the current control header and flat JSON",()=>{
  const source=readFileSync(new URL("../../api/rdp.ts",import.meta.url),"utf8")
    .replace(/^import .*$/gm,"").replace(/^export /gm,"")
  const api=new Function("request",stripTypeScriptTypes(source)+";return rdp")((url,options)=>({url,options}))
  const owner={sid:"sid",controlToken:"rotated"}
  const snapshot={direction:"download",fileId:"id",confirmSnapshot:true}
  const sharing=protocol.sharingRequest(true,true,false,true)
  for(const [request,method,path,body] of [
    [api.start(owner,snapshot),"POST","transfers",snapshot],
    [api.share(owner,sharing),"PUT","sharing",sharing],
  ]){
    assert.equal(request.url,"/api/rdp/sessions/sid/"+path)
    assert.equal(request.options.method,method)
    assert.equal(request.options.headers["X-RDP-Control"],"rotated")
    assert.deepEqual(request.options.json,body)
  }
})

test("control diagnostics follow only the current socket, independently of first frame, recovery or visibility",async()=>{
  const ui=setup()
  await ui.mounted()
  await ui.login()
  const old=ui.ws
  assert.equal(ui.link.value,"socketConnecting")
  old.onopen()
  assert.equal(ui.link.value,"socketOpen")
  old.event("ready",size)
  assert.equal(ui.phase.value,"waiting")
  ui.onSynced(true)
  ui.props.obstructed=true
  ui.onSynced(false)
  assert.equal(ui.link.value,"socketOpen")
  old.onclose()
  assert.equal(ui.link.value,"socketClosed")
  await ui.resume()
  assert.equal(ui.link.value,"socketConnecting")
  old.onopen()
  assert.equal(ui.link.value,"socketConnecting")
  ui.ws.onopen()
  old.onclose()
  assert.equal(ui.link.value,"socketOpen")
  assert.equal(ui.ws.sent.length,1)
  ui.unmount()
  assert.equal(ui.link.value,"socketClosed")
})

test("legacy relay guest may switch local IME without gaining controller privileges",async()=>{
  const ui=setup(true,false,true,false,{})
  let changes=0
  ui.screen.value.toggleIme=()=>changes++
  await ui.mounted()
  ui.changeRelayIme()
  ui.port.onmessage({data:{type:"size",...size}})
  ui.onSynced(true)
  ui.chooseTool("actions")
  assert.equal(ui.relayIme.value,true)
  ui.changeRelayIme()
  assert.equal(changes,1)
  assert.equal(ui.canAct.value,false)
  assert.equal(ui.control.value,undefined)
  ui.quickAction("secure")()
  ui.chooseTool("clipboard")
  assert.equal(ui.panel.value,"actions")
  ui.props.obstructed=true
  ui.changeRelayIme()
  ui.props.obstructed=false
  ui.port.onmessage({data:{type:"return"}})
  ui.changeRelayIme()
  assert.equal(changes,1)
  assert.equal(ui.sockets.length,0)
  assert.ok(ui.messages.every(m=>["return","releaseAll"].includes(m.type)))
  ui.unmount()
})

test("legacy guest observes only relay traffic and sizes, late messages cannot reopen it",async()=>{
  const ui=setup(true,false)
  await ui.mounted()
  assert.equal(ui.link.value,"relayWaiting")
  ui.port.onmessage({data:{type:"size",...size}})
  assert.equal(ui.link.value,"relayReceived")
  assert.deepEqual(ui.size.value,size)
  assert.equal(ui.sockets.length,0)
  const late=ui.port.onmessage
  late({data:{type:"return"}})
  late({data:{type:"size",width:800,height:600}})
  assert.equal(ui.link.value,"relayClosed")
  assert.deepEqual(ui.size.value,size)
})

test("unavailable capabilities never echo arbitrary reasons, identifiers or object details",async()=>{
  for(const reason of ["RDP_SECRET_ABC","token-123","/private/host","RDP_RUNTIME_UNAVAILABLE /secret",{detail:"token"}]){
    const ui=setup()
    ui.rdp.capabilities=async()=>({available:false,reason})
    await ui.mounted()
    assert.equal(ui.detail.value,"rdp.unavailable")
    assert.equal(ui.sockets.length,0)
  }
})

test("host edits keep only explicit directions and forget the prior account draft",async()=>{
  const source=readFileSync(new URL("../../components/HostForm.vue",import.meta.url),"utf8").replaceAll("\r","")
  const body=source.slice(source.indexOf("const sharing ="),source.indexOf("watch(\n",source.indexOf("const sharing =")))
  const host={id:1,protocol:"rdp",username:"first",port:"3389",addr:"example.test"}
  const form=reactive({...host,profile:{domain:""}})
  const bindings={...protocol,watch,ref:vueRef,form,props:{initial:host},preferenceKey:async h=>h.username,
    readPreferences:key=>protocol.sharingDefaults(key==="first")}
  const ui=new Function(...Object.keys(bindings),stripTypeScriptTypes(body)+
    ";return {editSharing,changes:()=>sharingChanges,sharing}")(...Object.values(bindings))
  await Promise.resolve()
  ui.editSharing("fileToRemote",false)
  assert.deepEqual(ui.changes(),{fileToRemote:false})
  form.username="second"
  assert.deepEqual(ui.changes(),{})
  ui.editSharing("toRemote",true)
  await Promise.resolve()
  assert.deepEqual(ui.sharing.value,protocol.sharingDefaults(false))
  assert.deepEqual(ui.changes(),{})
})

test("the host store waits for sharing persistence before publishing a refresh",async()=>{
  const store=readFileSync(new URL("../../stores/hosts.ts",import.meta.url),"utf8")
  const body=store.slice(store.indexOf("  const savingHost ="),store.indexOf("  async function removeHost("))
  const order=[],pending=Promise.withResolvers()
  const create=async()=>({id:1})
  const ui=new Function("ref","createHost","updateHost","refresh",
    stripTypeScriptTypes(body)+";return {savingHost,addHost,editHost}")(vueRef,create,create,async()=>order.push("publish"))
  const save=async host=>{assert.equal(host.id,1);order.push("write");await pending.promise}
  const first=ui.editHost(1,{},save)
  await Promise.resolve()
  assert.equal(ui.savingHost.value,1)
  assert.deepEqual(order,["write"])
  pending.resolve()
  await first
  await ui.addHost({},save)
  assert.equal(ui.savingHost.value,0)
  assert.deepEqual(order,["write","publish","write","publish"])
})
