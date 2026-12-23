import assert from "node:assert/strict"
import {readFileSync} from "node:fs"
import {stripTypeScriptTypes} from "node:module"
import {test} from "node:test"
import * as diagnosticsHelpers from "../rdpDiagnostics.ts"
import * as mapping from "../rdpDirectoryMapping.ts"
import * as fileClipboard from "../rdpFileClipboard.ts"
import * as native from "../rdpNative.ts"
import * as protocol from "../rdp.ts"
import {initialChannels} from "../rdpChannels.ts"
import {bounded} from "../rdpWeb.ts"
import {parseFrame} from "../rdpFrame.ts"
import {createRdpIme} from "../rdpIme.ts"

const owner={sid:"fixture",viewId:"home",controlToken:"home-only"}
const guest={sid:"fixture",viewId:"guest",controlToken:"guest-only"}
const rect={x:10,y:15,width:320,height:240}
const full={epoch:7,seq:1,backend:"DX12",full:true,cursorVersion:1}
const feedback=(revision,hideLocal=true,epoch=7)=>({epoch,revision,hideLocal})
const tick=()=>new Promise(resolve=>setImmediate(resolve))

test("view routes native feedback only from its live direct control socket and generation",()=>{
  const view=readFileSync(new URL("../../components/RdpView.vue",import.meta.url),"utf8")
    .split("</script>")[0].split('<script setup lang="ts">')[1].replace(/^import .*$/gm,"")
  const ref=value=>({value})
  const props={visible:true,active:true}
  class Socket { static OPEN=1; readyState=1 }
  const imports={
    ...diagnosticsHelpers,...mapping,...fileClipboard,...protocol,initialChannels,window:{setTimeout:()=>0},document:{hidden:false,hasFocus:()=>true},isWeb:false,WebSocket:Socket,useHostStore:()=>({}),
    useI18n:()=>({t:k=>k}),ref,shallowRef:ref,computed:get=>({get value(){return get()}}),
    defineProps:()=>props,defineEmits:()=>()=>{},watch(){},onMounted(){},onBeforeUnmount(){},defineExpose(){},
  }
  const ui=new Function(...Object.keys(imports),stripTypeScriptTypes(view)+`
    sid="fixture"; viewId="home"; generation=3
    phase.value="online"; synced.value=true
    caps.value={handover:true,renderers:["native-wgpu"]}
    control.value={sid,controlToken:"home-only"}
    return {screen,caps,preview,moved,pairing,control,connect(){attach("fixture");return socket}}
  `)(...Object.values(imports))
  const received=[]
  ui.screen.value={nativeCursor:(p,b)=>received.push([p,b])}
  const old=ui.connect(), live=ui.connect()
  const send=(ws,gen=3,viewId="home")=>ws.onmessage({
    data:protocol.rdpEnvelope("fixture",viewId,1,"nativeCursor",feedback(2),gen),
  })
  send(old)
  send(live,2)
  send(live,4)
  send(live,3,"guest")
  for(const flag of [ui.preview,ui.moved,ui.pairing]){
    flag.value=true
    send(live)
    flag.value=false
  }
  ui.caps.value.handover=false
  send(live)
  ui.caps.value.handover=true
  props.obstructed=true
  send(live)
  props.obstructed=false
  assert.deepEqual(received,[])
  send(live)
  ui.control.value=undefined
  send(live)
  assert.deepEqual(received,[[feedback(2),owner]])
})

function clock(t){
  const frames=new Map(), timers=new Map()
  let id=0
  const globals={
    requestAnimationFrame(fn){ frames.set(++id,fn); return id },
    cancelAnimationFrame(key){ frames.delete(key) },
    window:{devicePixelRatio:1.25,setTimeout(fn){ timers.set(++id,fn); return id },clearTimeout(key){ timers.delete(key) }},
  }
  for(const [key,value] of Object.entries(globals)){
    const prior=Object.getOwnPropertyDescriptor(globalThis,key)
    Object.defineProperty(globalThis,key,{value,configurable:true,writable:true})
    t.after(()=>{if(prior) Object.defineProperty(globalThis,key,prior); else delete globalThis[key]})
  }
  async function run(queue){
    const batch=[...queue.values()]
    queue.clear()
    for(const fn of batch) fn()
    await tick()
  }
  return {frames,frame:()=>run(frames),expire:()=>run(timers)}
}

function surface(binding=owner){
  const layouts=[], modes=[], hidden=[]
  const host={hit:client=>client,hideLocal:value=>hidden.push(value)}
  const bridge={
    layout:async value=>{ layouts.push(value); return true },
    detach:async()=>true,
  }
  const pane=new native.NativeSurface(bridge,mode=>modes.push(mode),host)
  const pointer=pane.pointer
  return {pane,pointer,layouts,modes,hidden,host,bridge,place:force=>pane.place(binding,rect,1.25,force)}
}

test("first layout stays legacy and pointer-only revisions coalesce without switching the renderer",async t=>{
  const {frame,frames}=clock(t)
  const {pane,pointer,layouts,modes,place,bridge}=surface()
  await place()
  const original={...owner,...rect,visible:true,revision:1}
  assert.deepEqual(layouts,[original])
  for(const version of [undefined,null,0,2,true,"1"]){
    pointer.negotiate(7,version)
    pointer.move(1,2)
    await frame()
    await place(true)
    assert.deepEqual(layouts.at(-1),{...original,revision:layouts.length})
  }
  const before=layouts.length
  const slow=Promise.withResolvers()
  bridge.layout=value=>{ layouts.push(value); return slow.promise }
  pointer.negotiate(7,1)
  for(let i=0;i<200;i++) pointer.move(i,i)
  assert.equal(frames.size,1)
  await frame()
  assert.deepEqual(layouts.at(-1),{...original,revision:before+1,cursorVersion:1,pointer:{epoch:7,x:199,y:199}})
  for(let i=0;i<40;i++){ pointer.move(i,3); await frame() }
  assert.equal(layouts.length,before+1)
  slow.resolve(true)
  await tick()
  await frame()
  assert.equal(layouts.length,before+1)
  pane.feedback(feedback(before+1))
  await tick()
  assert.equal(layouts.length,before+2)
  assert.deepEqual(layouts.at(-1).pointer,{epoch:7,x:39,y:3})
  await place()
  assert.equal(layouts.length,before+2)
  assert.deepEqual(modes,["switch","native"])
  assert.ok(pane.active)
})

test("only successful invoke AND matching present hide locally, in either order",async t=>{
  const {frame,expire}=clock(t)
  const {pane,pointer,layouts,bridge,hidden,modes,place}=surface()
  await place()
  const slow=Promise.withResolvers()
  bridge.layout=value=>{ layouts.push(value); return slow.promise }
  pointer.negotiate(7,1)
  pointer.move(0,0)
  await frame()
  pane.feedback(feedback(2))
  assert.deepEqual(hidden,[])
  slow.resolve(true)
  await tick()
  assert.deepEqual(hidden,[true])
  pointer.move(1,2)
  await frame()
  pane.feedback(feedback(2,false))
  pane.feedback(feedback(3,false,6))
  assert.deepEqual(hidden,[true])
  pane.feedback(feedback(3))
  assert.deepEqual(hidden,[true])
  pane.feedback(feedback(3,false))
  pane.feedback(feedback(3))
  assert.deepEqual(hidden,[true,false,true])
  pointer.move(3,4)
  await frame()
  await expire()
  pane.feedback(feedback(4))
  assert.deepEqual(hidden,[true,false,true,false])
  for(const result of [false,Error("invoke")]){
    bridge.layout=async value=>{
      pane.feedback(feedback(value.revision))
      if(result instanceof Error) throw result
      return result
    }
    pointer.move(5,6)
    await frame()
  }
  assert.deepEqual(hidden,[true,false,true,false])
  assert.deepEqual(modes,["switch","native"])
})

test("leave invalidates early feedback, flushes null without RAF and fences a new binding",async t=>{
  const {frame}=clock(t)
  const {pane,pointer,layouts,bridge,hidden,place}=surface()
  await place()
  const slow=Promise.withResolvers()
  bridge.layout=value=>{ layouts.push(value); return slow.promise }
  pointer.negotiate(7,1)
  pointer.move(9,8)
  await frame()
  pane.feedback(feedback(2))
  pointer.leave()
  slow.resolve(true)
  await tick()
  assert.deepEqual(layouts.at(-1),{...owner,...rect,visible:true,revision:3,cursorVersion:1,pointer:null})
  pane.feedback(feedback(3))
  assert.deepEqual(hidden,[])
  pointer.move(3,5)
  await frame()
  pane.feedback(feedback(4))
  assert.deepEqual(hidden,[true])
  pane.retire()
  pane.feedback(feedback(4))
  await pane.place(guest,rect,1.25)
  assert.deepEqual(layouts.at(-1),{...guest,...rect,visible:true,revision:6})
  assert.deepEqual(hidden,[true,false])
})

test("hit testing uses desktop pixels, exclusive edges and no hotspot offset",t=>{
  const picture={getBoundingClientRect:()=>({left:10.25,top:15.5,width:320.5,height:240.25})}
  const doc={hidden:false,hasFocus:()=>true,elementFromPoint:()=>picture}
  globalThis.document=doc
  t.after(()=>{delete globalThis.document})
  const point=(x,y)=>native.nativePoint(picture,640,480,{x,y})
  assert.deepEqual(point(10.25,15.5),{x:0,y:0})
  assert.deepEqual(point(330.74,255.74),{x:639,y:479})
  for(const p of [[10,16],[11,15],[330.75,16],[11,255.75],[NaN,16],[12,Infinity]])
    assert.equal(point(...p),undefined)
  doc.hidden=true
  assert.equal(point(30,40),undefined)
  doc.hidden=false
  doc.hasFocus=()=>false
  assert.equal(point(30,40),undefined)
  doc.hasFocus=()=>true
  doc.elementFromPoint=()=>({})
  assert.equal(point(30,40),undefined)
})

// Exercise the actual SFC handlers with a synthetic IPC boundary. No window,
// credentials or GPU required. Keep real validation and layout serialization.
const setup=readFileSync(new URL("../../components/RdpScreen.vue",import.meta.url),"utf8")
  .split("</script>")[0].split('<script setup lang="ts">')[1].replace(/^import .*$/gm,"")
  .replaceAll('import("@tauri-apps/api/core")',"Promise.resolve(core)")
async function screen(binding,first=true,nextLayout=()=>true,render=async()=>{}){
  let time=0
  const instance={},acks=[],detaches=[]
  const props={visible:true,active:true,relay:false,obstructed:false,link:"socketOpen"}
  const layouts=[], sent=[], messages=[], attributes=new Set(), watchers=[]
  let hit=rect
  const picture={
    getBoundingClientRect:()=>({...rect,left:rect.x,top:rect.y}),
    toggleAttribute(name,value){if(value) attributes.add(name); else attributes.delete(name)},
    replaceChildren(){},
  }
  const doc={hidden:false,hasFocus:()=>true,elementFromPoint:()=>picture,
    createElement:()=>({addEventListener(){}})}
  const imports={
    ...diagnosticsHelpers,presentationRate:()=>diagnosticsHelpers.presentationRate(()=>time),shallowReactive:v=>v,
    ...protocol,...native,bounded,createRdpIme,document:doc,isTauri:true,defineProps:()=>props,
    parseFrame,webPaths:["Canvas 2D"],canvasRenderer:()=>({name:"Canvas 2D",render,dispose(){}}),
    defineEmits:()=>instance.$emit,
    defineExpose(exposed){instance.$={exposed}},
    useI18n:()=>({t:k=>k}),ref:value=>({value}),computed:get=>({get value(){return get()}}),
    nextTick:fn=>Promise.resolve().then(fn),watch(get,notify){if(typeof get==="function")watchers.push({get,notify})},onMounted(){},onBeforeUnmount(){},
    nativeRect:()=>hit,
    nativePoint:(element,w,h,client)=>doc.hasFocus() && doc.elementFromPoint()===element ?
      protocol.position(element.getBoundingClientRect(),w,h,client.x,client.y,false):undefined,
    core:{invoke:async(command,args)=>{
      if(command==="rdp_native_detach"){detaches.push(args);return true}
      assert.equal(command,"rdp_native_layout")
      layouts.push(args.layout)
      return layouts.length===1 ? first : nextLayout(args.layout)
    }},
  }
  const gestures=[],drags=[]
  const crossings=[]
  instance.$emit=(name,type,payload)=>{
    if(name==="pictureDrag")drags.push(type)
    if(name==="boundary")crossings.push(type)
    if(["copying","remoteMenu","paste"].includes(name)) gestures.push(name)
    if(name!=="send")return
    sent.push(type)
    messages.push([type,payload])
    if(type==="ack")acks.push(payload.seq)
  }
  const ui=new Function(...Object.keys(imports),stripTypeScriptTypes(setup)+
    ";return {style,ime,finishComposition,layoutInput,combo,crossPicture,lostCapture,scheduleResize,pointer,key,paste,input,snapshot,sampleRate,diagnostics,statusText,reasons,place,canvas,viewport,vw,vh,reset,accept,backend,nativePresented,nativeCursor,nativeFallback,blurPicture,trackPointer,retireNative,refresh}")(...Object.values(imports))
  ui.crossings=crossings
  ui.drags=drags
  ui.detaches=detaches
  ui.canvas.value=picture
  ui.viewport.value={}
  ui.vw.value=320
  ui.vh.value=240
  ui.reset(640,480,true,binding)
  await tick()
  return {...ui,props,layouts,sent,messages,acks,instance,doc,gestures,setHit:value=>{hit=value},advance:ms=>{time+=ms;ui.sampleRate()},hidden:()=>attributes.has("data-native-pointer"),
    focus(active){
      const before=watchers.map(w=>w.get())
      props.active=active
      watchers.forEach((w,i)=>{if(typeof before[i]==="boolean" && w.get()!==before[i]) w.notify(w.get())})
    },
    enter:()=>ui.trackPointer({clientX:13,clientY:20,pointerType:"mouse"})}
}

const backends=["DX12","Metal","Vulkan"]

for(const backend of backends) test(backend+" requires the exact v1 full-frame offer and a successful current layout",async t=>{
  const {frame}=clock(t)
  const event={...full,backend}
  for(const cursorVersion of [undefined,null,0,2,"1",true,[1],{}]){
    const ui=await screen(owner)
    ui.nativePresented({...event,cursorVersion},owner)
    ui.nativePresented({...event,seq:2,full:false},owner)
    ui.enter()
    await frame()
    ui.nativeCursor(feedback(1),owner)
    assert.equal(ui.backend.value,"Native wgpu · "+backend)
    assert.deepEqual(ui.layouts,[{...owner,...rect,visible:true,revision:1}])
    assert.equal(ui.hidden(),false)
  }
  const ui=await screen(owner)
  ui.nativePresented(event,owner)
  ui.enter()
  await frame()
  assert.deepEqual(ui.layouts[1],{...owner,...rect,visible:true,revision:2,cursorVersion:1,pointer:{epoch:7,x:6,y:10}})
  assert.equal(ui.hidden(),false)
  ui.nativeCursor(feedback(2),owner)
  assert.equal(ui.hidden(),true)
  ui.nativePresented({...event,full:false,seq:2,cursorVersion:undefined},owner)
  assert.equal(ui.hidden(),true)
  ui.nativePresented({...event,seq:3,cursorVersion:undefined},owner)
  ui.nativeCursor(feedback(2),owner)
  await frame()
  assert.equal(ui.hidden(),false)
  assert.equal(ui.layouts.length,2)
  assert.deepEqual(ui.sent,[])
})

test("only validated native completions contribute perf and a covered pane promotes once on recovery",async t=>{
  clock(t)
  const ui=await screen(owner)
  ui.nativePresented({...full,perf:{queueMs:2,drawMs:1,merged:3,rttMs:13,secret:"private"}},owner)
  ui.nativePresented({...full,perf:{rttMs:800}},owner)
  ui.nativePresented({...full,seq:2,perf:{drawMs:99}},guest)
  assert.deepEqual(ui.snapshot().local.native,{queueMs:2,drawMs:1,merged:3})
  assert.deepEqual(ui.snapshot().remote,{rttMs:13})
  ui.setHit(null)
  await ui.place()
  await ui.place()
  assert.equal(ui.diagnostics.value.picture,"pictureRecovering")
  assert.deepEqual(ui.sent,[])
  await ui.accept(canvasFrame(8,2))
  await ui.accept(canvasFrame(8,3,2))
  await ui.accept(canvasFrame(8,3,2))
  assert.deepEqual(ui.acks,[2,3])
  assert.equal(ui.diagnostics.value.picture,"pictureReady")
  assert.equal(ui.diagnostics.value.path,"Canvas 2D")
  assert.equal(ui.diagnostics.value.historical,false)
  ui.setHit(rect)
  await ui.place()
  await ui.place()
  ui.nativePresented({...full,epoch:9,seq:4},owner)
  assert.equal(ui.diagnostics.value.picture,"pictureReady")
  assert.equal(ui.diagnostics.value.path,"Native wgpu · DX12")
  assert.deepEqual(ui.sent,["ack","ack"])
  assert.deepEqual(ui.snapshot().local.native,{})
})

test("native overlay preserves DX12, cursor clipping and frame counts until another obstruction",async t=>{
  const {frame}=clock(t)
  const ui=await screen(owner)
  ui.nativePresented(full,owner)
  const overlayRect={x:200,y:15,width:130,height:240}
  ui.props.dynamic=true
  ui.props.overlayPanel={}
  ui.props.floatingTools=true
  ui.setHit({...rect,overlayRect})
  await ui.place()
  ui.enter()
  await frame()
  assert.deepEqual(ui.layouts.at(-1).overlayRect,overlayRect)
  assert.deepEqual(ui.layouts.at(-1).pointer,{epoch:7,x:6,y:10})
  assert.equal(ui.snapshot().timing.interval.count,0)
  ui.nativePresented({...full,full:false,seq:2},owner)
  ui.props.floatingTools=false
  ui.setHit(rect)
  await ui.place()
  assert.equal("overlayRect" in ui.layouts.at(-1),false)
  assert.equal(ui.diagnostics.value.path,"Native wgpu · DX12")
  assert.equal(ui.snapshot().timing.interval.count,1)
  assert.deepEqual(ui.sent,[])
  ui.props.floatingTools=true
  ui.setHit(null)
  await ui.place()
  await ui.accept(canvasFrame(8,3))
  assert.equal(ui.diagnostics.value.overlayCanvas,true)
  assert.deepEqual(ui.acks,[3])
})

test("rejected native overlay keeps Canvas live and permits unclipped DX12 on close",async t=>{
  clock(t)
  const ui=await screen(owner,true,layout=>!layout.overlayRect)
  ui.nativePresented(full,owner)
  ui.props.floatingTools=true
  ui.props.overlayPanel={}
  ui.setHit({...rect,overlayRect:{x:220,y:15,width:110,height:240}})
  await ui.place()
  await ui.place()
  assert.equal(ui.layouts.length,2)
  await ui.accept(canvasFrame(8,2))
  assert.equal(ui.diagnostics.value.path,"Canvas 2D")
  assert.deepEqual(ui.sent,["ack"])
  ui.props.floatingTools=false
  ui.setHit(rect)
  await ui.place()
  ui.nativePresented({...full,epoch:9,seq:3},owner)
  assert.equal(ui.diagnostics.value.path,"Native wgpu · DX12")
})

test("overlay fallback before or after IPC permits recovery and late notices spare restored DX12",async t=>{
  clock(t)
  for(const order of ["event-first","ipc-first","late","event-only"]){
    const gate=Promise.withResolvers()
    const ui=await screen(owner,true,layout=>layout.overlayRect?gate.promise:true)
    ui.nativePresented(full,owner)
    ui.props.floatingTools=true
    ui.props.overlayPanel={}
    ui.setHit({...rect,overlayRect:{x:220,y:15,width:110,height:240}})
    const pending=ui.place()
    await tick()
    assert.ok(ui.layouts.at(-1).overlayRect)
    if(order==="event-first")ui.nativeFallback("overlay")
    gate.resolve(order==="event-only")
    await pending
    if(order==="ipc-first" || order==="event-only")ui.nativeFallback("overlay")
    await tick()
    await ui.place()
    await ui.accept(canvasFrame(8,2))
    assert.equal(ui.diagnostics.value.path,"Canvas 2D",order)
    assert.deepEqual(ui.acks,[2])
    assert.equal(ui.layouts.length,2)
    ui.props.floatingTools=false
    ui.setHit(rect)
    await ui.place()
    ui.nativePresented({...full,epoch:9,seq:3},owner)
    ui.nativeFallback("overlay")
    await ui.place()
    assert.equal(ui.diagnostics.value.path,"Native wgpu · DX12",order)
    assert.equal(ui.layouts.length,3)
    ui.nativeFallback("device_lost")
    await tick()
    await ui.place()
    await ui.accept(canvasFrame(10,4))
    assert.equal(ui.diagnostics.value.path,"Canvas 2D")
    assert.equal(ui.layouts.length,3)
  }
})

test("closing during a pending overlay layout retires stale rejection and fallback",async t=>{
  clock(t)
  for(const early of [true,false]){
    const gate=Promise.withResolvers()
    const ui=await screen(owner,true,layout=>layout.overlayRect?gate.promise:true)
    ui.nativePresented(full,owner)
    ui.props.floatingTools=true
    ui.props.overlayPanel={}
    ui.setHit({...rect,overlayRect:{x:220,y:15,width:110,height:240}})
    const opening=ui.place()
    await tick()
    if(early)ui.nativeFallback("overlay")
    ui.props.floatingTools=false
    ui.setHit(rect)
    const closing=ui.place()
    if(!early)ui.nativeFallback("overlay")
    gate.resolve(false)
    await Promise.all([opening,closing])
    ui.nativePresented({...full,epoch:9,seq:3},owner)
    assert.equal(ui.layouts.length,3)
    assert.equal(ui.layouts.at(-1).overlayRect,undefined)
    assert.equal(ui.diagnostics.value.path,"Native wgpu · DX12")
    assert.deepEqual(ui.sent,[])
  }
})

test("picture drag crosses revealed fullscreen exit until final up or capture loss",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.props.transientOverlay=true
  ui.canvas.value.setPointerCapture=()=>{}
  ui.input.value=ui.doc.activeElement={focus(){}}
  ui.doc.elementFromPoint=x=>x===200 || (x===170 && !ui.drags.at(-1))?{}:ui.canvas.value
  const mouse=(clientX,type="pointermove",buttons=1)=>ui.pointer({
    type,clientX,clientY:25,button:0,buttons,pointerId:4,preventDefault(){}})
  mouse(170,"pointerdown")
  assert.deepEqual(ui.drags,[])
  mouse(40,"pointerdown")
  mouse(170)
  mouse(170,"pointerup",0)
  mouse(170,"pointerdown")
  assert.deepEqual(ui.drags,[true,false])
  assert.deepEqual(ui.messages.map(([type,p])=>p.flags??type),["ack",0x9000,0x800,0x1000])
  mouse(40,"pointerdown")
  ui.lostCapture({pointerId:4})
  assert.deepEqual(ui.drags,[true,false,true,false])
  mouse(40,"pointerdown")
  mouse(200)
  assert.deepEqual(ui.drags,[true,false,true,false,true,false])
  assert.equal(ui.sent.filter(type=>type==="releaseAll").length,2)
})

test("fullscreen exit preserves picture scale, blocks covered input and suppresses pending resize",async t=>{
  const {expire}=clock(t)
  const ui=await screen(owner)
  ui.nativePresented(full,owner)
  ui.props.dynamic=true
  ui.props.original=true
  const before=ui.style.value
  assert.deepEqual(before,{width:"640px",height:"480px"})
  ui.scheduleResize()
  ui.props.freezeSize=ui.props.transientOverlay=true
  await expire()
  ui.setHit(null)
  await ui.place()
  await ui.accept(canvasFrame(8,2))
  await ui.accept(canvasFrame(8,3,2))
  ui.doc.elementFromPoint=(x,y)=>x>=145 && x<=195 && y<45?{}:ui.canvas.value
  const wheel=x=>ui.pointer({clientX:x,clientY:25,deltaX:0,deltaY:120})
  wheel(170)
  wheel(90)
  assert.deepEqual(ui.sent,["ack","ack","mouse"])
  ui.props.transientOverlay=false
  assert.deepEqual(ui.style.value,before)
  ui.setHit(rect)
  await ui.place()
  ui.nativePresented({...full,epoch:9,seq:4},owner)
  ui.props.freezeSize=false
  ui.scheduleResize()
  await expire()
  assert.deepEqual(ui.style.value,before)
  assert.equal(ui.props.original,true)
  assert.equal(ui.diagnostics.value.path,"Native wgpu · DX12")
  assert.deepEqual(ui.sent,["ack","ack","mouse"])
})

test("floating tools switch DX12 to live Canvas without resizing and restore native on close",async t=>{
  const {expire}=clock(t)
  const ui=await screen(owner)
  ui.nativePresented(full,owner)
  ui.props.dynamic=true
  ui.props.floatingTools=true
  // The native geometry probe still reports an unobstructed rect.
  await ui.place()
  await ui.place()
  await ui.accept(canvasFrame(8,2))
  await ui.accept(canvasFrame(8,3,2))
  assert.equal(ui.diagnostics.value.path,"Canvas 2D")
  assert.deepEqual(ui.acks,[2,3])
  ui.doc.elementFromPoint=x=>x<160?ui.canvas.value:{}
  for(const x of [190,40])ui.pointer({clientX:x,clientY:30,deltaX:0,deltaY:120})
  ui.scheduleResize()
  await expire()
  assert.deepEqual(ui.sent,["ack","ack","mouse"])
  ui.props.floatingTools=false
  await ui.place()
  ui.nativePresented({...full,epoch:9,seq:4},owner)
  await expire()
  assert.equal(ui.diagnostics.value.path,"Native wgpu · DX12")
  assert.deepEqual(ui.sent,["ack","ack","mouse"])
  ui.vw.value=350
  ui.scheduleResize()
  await expire()
  assert.equal(ui.sent.at(-1),"resize")
})

test("remote IME starts with physical keys, no local commits and a clean switch back to local input",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  const api=ui.instance.$.exposed
  const field=ui.input.value=ui.doc.activeElement={value:"",readOnly:true}
  assert.equal(api.localIme.value,false)
  const key=(type,code,key=code)=>ui.key({type,code,key,keyCode:229,isTrusted:true,preventDefault(){}})
  for(const code of ["KeyN","KeyI","ArrowLeft","Enter","Tab"]){
    key("keydown",code)
    key("keyup",code)
  }
  ui.ime.start()
  ui.finishComposition({data:"你"})
  assert.deepEqual(ui.messages.slice(1),["KeyN","KeyI","ArrowLeft","Enter","Tab"]
    .flatMap(code=>[true,false].map(down=>["key",protocol.scan(code,down)])))
  key("keydown","ShiftLeft")
  api.toggleIme()
  assert.equal(field.readOnly,false)
  assert.equal(ui.sent.at(-1),"releaseAll")
  ui.ime.start()
  assert.equal(ui.ime.composing,true)
  api.toggleIme()
  ui.finishComposition({data:"late"})
  key("keyup","ShiftLeft")
  assert.equal(field.readOnly,true)
  assert.equal(ui.sent.at(-1),"releaseAll")
  assert.equal(ui.sent.includes("text"),false)
})

test("file paste waits for publication and balances Ctrl even after V and Ctrl are released",async t=>{
  clock(t)
  for(const mode of ["held","released","blur","switch","edit"]){
    const ui=await screen(undefined)
    await ui.accept(canvasFrame(1,1))
    ui.input.value=ui.doc.activeElement={value:""}
    let resume,valid
    ui.props.deferPaste=(fn,current)=>{resume=fn;valid=current;return true}
    const key=(type,code)=>ui.key({type,code,key:code,ctrlKey:true,isTrusted:true,preventDefault(){}})
    key("keydown","ControlLeft")
    key("keydown","KeyV")
    key("keyup","KeyV")
    assert.deepEqual(ui.sent,["ack","key"])
    if(mode!=="held")key("keyup","ControlLeft")
    if(mode==="blur")ui.blurPicture()
    if(mode==="switch")ui.instance.$.exposed.toggleIme()
    if(mode==="edit")key("keydown","KeyA")
    assert.equal(valid(),mode==="held"||mode==="released")
    resume()
    assert.equal(valid(),false)
    resume()
    if(mode==="held")key("keyup","ControlLeft")
    const keys=ui.messages.filter(([type])=>type==="key").map(([,p])=>[p.scanCode,p.down])
    if(mode==="held"||mode==="released")assert.deepEqual(keys.slice(-4),[[29,true],[47,true],[47,false],[29,false]])
    else assert.equal(keys.some(([code])=>code===47),false)
  }
})

test("IME position is set before focus, follows layout and scrolling, never follows hover or drag",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  const focuses=[],style={}
  ui.instance.$.exposed.toggleIme()
  const field={style,value:"",focus(options){
    focuses.push({...style,...options})
    ui.doc.activeElement=field
  }}
  ui.input.value=field
  let box={left:10,top:15,width:320,height:240}
  const view={left:5,top:10,width:340,height:260}
  ui.viewport.value={getBoundingClientRect:()=>view,clientWidth:340,clientHeight:260}
  ui.canvas.value.getBoundingClientRect=()=>box
  ui.canvas.value.setPointerCapture=()=>{}
  const mouse=(type,x,y,buttons=0)=>ui.pointer({type,clientX:x,clientY:y,isTrusted:true,button:0,buttons,pointerId:3,preventDefault(){}})
  const click=(x,y)=>{mouse("pointerdown",x,y,1);mouse("pointerup",x,y)}
  click(90,135)
  assert.deepEqual(focuses,[{left:"85px",top:"125px",preventScroll:true}])
  mouse("pointermove",220,110)
  mouse("pointerdown",70,60,1)
  mouse("pointermove",210,120,1)
  mouse("pointerup",70,60)
  ui.doc.elementFromPoint=()=>({})
  click(170,200)
  ui.doc.elementFromPoint=()=>ui.canvas.value
  assert.deepEqual(style,{left:"85px",top:"125px"})
  ui.ime.start()
  click(180,110)
  box={left:25,top:30,width:160,height:120}
  ui.layoutInput()
  assert.deepEqual(style,{left:"60px",top:"80px"})
  assert.equal(ui.ime.composing,true)
  assert.equal(focuses.length,1)
  ui.ime.end("")
  box={left:-245,top:10,width:640,height:480}
  ui.viewport.value.clientHeight=170
  ui.layoutInput()
  assert.deepEqual(style,{left:"0px",top:"169px"})
  assert.equal(focuses.length,1)
  click(75,85)
  assert.deepEqual(style,{left:"70px",top:"75px"})
})

test("dynamic resolution waits for composition to finish and uses the latest dock width",async t=>{
  const {expire}=clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.instance.$.exposed.toggleIme()
  ui.input.value=ui.doc.activeElement={value:"pin"}
  ui.props.dynamic=true
  ui.ime.start()
  ui.scheduleResize()
  await expire()
  assert.equal(ui.ime.composing,true)
  assert.equal(ui.input.value.value,"pin")
  assert.equal(ui.sent.includes("resize"),false)
  ui.vw.value=300
  ui.finishComposition({data:""})
  await expire()
  assert.deepEqual(ui.messages.filter(([type])=>type==="resize"),[["resize",{width:300,height:240}]])
})

test("lock and secure attention send balanced remote scan codes only while enabled",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.combo("lock")
  ui.combo("secure")
  ui.props.obstructed=true
  ui.combo("lock")
  ui.props.obstructed=false
  ui.props.nativePaused=true
  ui.combo("secure")
  const expected=[]
  for(const chord of [["MetaLeft","KeyL"],["ControlLeft","AltLeft","Delete"]]){
    expected.push(...chord.map(k=>protocol.scan(k,true)),...chord.reverse().map(k=>protocol.scan(k,false)))
  }
  assert.deepEqual(ui.messages.filter(([type])=>type==="key").map(([,p])=>p),expected)
})

test("picture crossings ignore internal overlays and exclude drag, focus loss and synthetic events",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.viewport.value.getBoundingClientRect=()=>({left:0,top:0,width:400,height:300})
  ui.props.boundaryEnabled=true
  const pointer={clientX:25,clientY:25,isTrusted:true,isPrimary:true,pointerType:"mouse",buttons:0}
  ui.crossPicture({...pointer,isTrusted:false},true)
  ui.crossPicture(pointer,true)
  ui.doc.elementFromPoint=()=>({})
  ui.crossPicture(pointer,false)
  ui.crossPicture(pointer,true)
  ui.crossPicture({...pointer,clientX:5},false)
  ui.crossPicture({...pointer,buttons:1},true)
  ui.doc.hasFocus=()=>false
  ui.crossPicture({...pointer,clientX:5},false)
  assert.deepEqual(ui.crossings,["enter","leave","cancel","cancel"])
})

test("crossing the floating tools cancels clipboard work even at the edge of the picture",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.viewport.value.getBoundingClientRect=()=>({left:0,top:0,width:400,height:300})
  ui.props.boundaryEnabled=ui.props.floatingTools=true
  const event={clientX:25,clientY:25,isTrusted:true,isPrimary:true,pointerType:"mouse",buttons:0}
  const panel={closest:selector=>selector==="[data-rdp-tools]"}
  ui.crossPicture(event,true)
  ui.crossPicture({...event,clientX:340,relatedTarget:panel},false)
  ui.crossPicture({...event,relatedTarget:panel},true)
  assert.deepEqual(ui.crossings,["enter","cancel","cancel"])
})

test("movement drains before buttons, wheel and keys, and Ctrl+V never sends a stale remote V",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.canvas.value.setPointerCapture=()=>{}
  ui.input.value=ui.doc.activeElement={focus(){}}
  const pointer=(type,x,other={})=>ui.pointer({type,clientX:x,clientY:25,button:0,pointerId:1,preventDefault(){},...other})
  pointer("pointermove",20)
  pointer("pointermove",21)
  pointer("pointerdown",22)
  pointer("pointermove",23)
  pointer("wheel",24,{deltaY:-1,deltaX:0})
  pointer("pointermove",25)
  pointer("pointerup",26)
  pointer("pointermove",27)
  const key=(type,code)=>ui.key({type,code,key:code,ctrlKey:true,isTrusted:true,preventDefault(){}})
  key("keydown","ControlLeft")
  ui.props.pasteText=true
  key("keydown","KeyV")
  key("keyup","KeyV")
  key("keyup","ControlLeft")
  assert.deepEqual(ui.messages.filter(([type])=>type==="mouse").map(([,p])=>[p.x,p.flags]),[
    [20,0x800],[22,0x800],[24,0x9000],[26,0x800],[28,0x278],[30,0x800],[32,0x1000],[34,0x800],
  ])
  assert.deepEqual(ui.messages.slice(-2).map(([type,p])=>[type,p.down]),[["key",true],["key",false]])
  assert.equal(ui.snapshot().local.input.count,10)
  assert.equal(ui.snapshot().local.userDispatch.count,2)
  for(const mode of [{pasteText:false,remotePaste:false},{pasteText:true,remotePaste:true},{pasteText:true,remotePaste:()=>true}]){
    Object.assign(ui.props,mode)
    key("keydown","ControlLeft")
    key("keydown","KeyV")
    key("keyup","KeyV")
    key("keyup","ControlLeft")
    assert.deepEqual(ui.messages.slice(-4).map(([,p])=>[p.scanCode,p.down]),[[29,true],[47,true],[47,false],[29,false]])
  }
})

test("copy, cut and context menus route the next Ctrl+V remotely even without a notification",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.canvas.value.setPointerCapture=()=>{}
  ui.input.value=ui.doc.activeElement={focus(){}}
  ui.props.pasteText=true
  ui.props.remotePaste=()=>ui.gestures.length>0
  const tap=(code,ctrlKey=true,shiftKey=false)=>{
    for(const type of ["keydown","keyup"])
      ui.key({code,key:code,type,ctrlKey,shiftKey,isTrusted:true,preventDefault(){}})
  }
  for(const code of ["KeyC","KeyX","Insert","ContextMenu","F10","rightClick"]){
    ui.gestures.length=0
    const copy=["KeyC","KeyX","Insert"].includes(code)
    if(code==="rightClick"){
      for(const type of ["pointerdown","pointerup"])
        ui.pointer({type,button:2,buttons:type==="pointerdown"?2:0,pointerId:7,
          clientX:40,clientY:30,isTrusted:true,preventDefault(){}})
    }else{
      tap(code,copy,code==="F10")
      assert.deepEqual(ui.messages.slice(-2).map(([,p])=>p),[protocol.scan(code,true),protocol.scan(code,false)])
    }
    tap("KeyV")
    ui.paste({isTrusted:true,get clipboardData(){assert.fail("local paste")}})
    assert.deepEqual(ui.gestures,[copy?"copying":"remoteMenu"])
    assert.deepEqual(ui.messages.slice(-2).map(([,p])=>[p.scanCode,p.down]),[[47,true],[47,false]])
  }
})

test("unknown identifiers stay out of path labels and cannot inherit a known cursor",async t=>{
  const {frame}=clock(t)
  for(const backend of ["dx12","Metal ","VULKAN","Vulkan/Metal","DX12\n", "x".repeat(4096),{},null,""]){
    const ui=await screen(owner)
    ui.nativePresented(full,owner)
    ui.enter()
    await frame()
    ui.nativeCursor(feedback(2),owner)
    assert.ok(ui.hidden())
    ui.nativePresented({...full,backend,seq:2},owner)
    if(typeof backend==="string" && backend) assert.equal(ui.backend.value,"rdp.nativeUnknown")
    ui.nativeCursor(feedback(2),owner)
    ui.enter()
    await frame()
    assert.equal(ui.hidden(),false)
    assert.equal(ui.layouts.length,2)
  }
})

test("backend transitions require a new full frame, revision, successful invoke and fresh receipt",async t=>{
  const {frame}=clock(t)
  for(const [from,to,delta] of [["DX12","Metal",false],["Metal","Vulkan",true],["Vulkan","DX12",true]]){
    const slow=Promise.withResolvers()
    const ui=await screen(owner,true,layout=>layout.revision===3?slow.promise:true)
    ui.nativePresented({...full,backend:from},owner)
    ui.enter()
    await frame()
    ui.nativeCursor(feedback(2),owner)
    assert.ok(ui.hidden())
    if(delta){
      ui.nativePresented({...full,seq:2,backend:to,full:false},owner)
      ui.nativeCursor(feedback(2),owner)
      ui.enter()
      await frame()
      assert.equal(ui.hidden(),false)
      assert.equal(ui.layouts.length,2)
    }
    ui.nativePresented({...full,seq:3,backend:to},owner)
    assert.equal(ui.hidden(),false)
    assert.equal(ui.backend.value,"Native wgpu · "+to)
    ui.nativeCursor(feedback(2),owner)
    await frame()
    assert.equal(ui.layouts[2].revision,3)
    assert.deepEqual(ui.layouts[2].pointer,{epoch:7,x:6,y:10})
    ui.nativeCursor(feedback(3),owner)
    assert.equal(ui.hidden(),false)
    slow.resolve(true)
    await tick()
    assert.ok(ui.hidden())
    ui.nativeCursor(feedback(2,false),owner)
    assert.ok(ui.hidden())
    assert.deepEqual(ui.sent,[])
  }
})

test("retired backend's early feedback and late invoke cannot hide on its successor",async t=>{
  const {frame}=clock(t)
  const slow=Promise.withResolvers()
  const ui=await screen(owner,true,layout=>layout.revision===2?slow.promise:true)
  ui.nativePresented({...full,backend:"Metal"},owner)
  ui.enter()
  await frame()
  ui.nativeCursor(feedback(2),owner)
  ui.nativePresented({...full,backend:"Vulkan",seq:2},owner)
  await frame()
  slow.resolve(true)
  await tick()
  await frame()
  ui.nativeCursor(feedback(2),owner)
  assert.equal(ui.hidden(),false)
  ui.nativeCursor(feedback(3),owner)
  assert.ok(ui.hidden())
  ui.nativePresented({...full,backend:"Metal",epoch:6,seq:3},owner)
  ui.nativeCursor(feedback(3),owner)
  assert.equal(ui.hidden(),false)
  assert.equal(ui.backend.value,"Native wgpu · Vulkan")
})

test("waiting for active rechecks the offer, and paused or unauthorized frames cannot grant it",async t=>{
  const {frame}=clock(t)
  for(const mode of ["paused","inactive","activate","foreign","missing","retired"]){
    const ui=await screen(owner)
    ui.props.nativePaused=mode==="paused"
    ui.props.active=!["inactive","activate","retired"].includes(mode)
    ui.nativePresented({...full,backend:"Vulkan"},mode==="foreign"?guest:mode==="missing"?undefined:owner)
    if(mode==="retired") ui.retireNative()
    if(mode==="activate" || mode==="retired") ui.props.active=true
    ui.props.nativePaused=false
    await tick()
    ui.enter()
    await frame()
    assert.equal(ui.layouts.length,mode==="activate"?2:1)
    assert.equal(ui.hidden(),false)
  }
})

test("a visible split pane resumes only the latest valid native offer with fresh feedback",async t=>{
  const {frame}=clock(t)
  for(const mode of ["delta","replacement","withdrawn"]){
    const ui=await screen(owner)
    ui.nativePresented(full,owner)
    ui.enter()
    await frame()
    ui.nativeCursor(feedback(2),owner)
    assert.equal(ui.hidden(),true)
    ui.focus(false)
    await tick()
    assert.equal(ui.hidden(),false)
    const epoch=mode==="replacement"?8:7
    ui.nativePresented({...full,epoch,seq:2,full:mode!=="delta",cursorVersion:mode==="replacement"?1:undefined},owner)
    await tick()
    ui.enter()
    assert.equal(ui.hidden(),false)
    ui.focus(true)
    await frame()
    ui.nativeCursor(feedback(2),owner)
    assert.equal(ui.hidden(),false)
    const last=ui.layouts.at(-1)
    if(mode==="withdrawn") assert.ok(!last.pointer)
    else {
      assert.equal(last.pointer.epoch,epoch)
      assert.ok(last.revision>2)
      ui.nativeCursor(feedback(last.revision,true,epoch),owner)
      assert.equal(ui.hidden(),true)
    }
  }
})

test("handover reverts to legacy layout and acknowledges the backend refresh once",async t=>{
  const {frame}=clock(t)
  const ui=await screen(owner)
  ui.nativePresented({...full,backend:"Metal"},owner)
  ui.enter()
  await frame()
  ui.nativeCursor(feedback(2),owner)
  assert.ok(ui.hidden())
  ui.retireNative()
  ui.reset(640,480,true,guest)
  await tick()
  const initial=ui.layouts.at(-1)
  assert.deepEqual(initial,{...guest,...rect,visible:true,revision:initial.revision})
  ui.nativePresented(full,owner)
  ui.nativeCursor(feedback(2),owner)
  assert.equal(ui.hidden(),false)
  ui.nativePresented({...full,backend:"Vulkan"},guest)
  ui.enter()
  await frame()
  const current=feedback(ui.layouts.at(-1).revision)
  ui.nativeCursor(current,owner)
  assert.equal(ui.hidden(),false)
  ui.nativeCursor(current,guest)
  assert.ok(ui.hidden())
  ui.nativeFallback("device_lost")
  await tick()
  ui.nativeCursor(current,guest)
  assert.equal(ui.hidden(),false)
  assert.deepEqual(ui.sent,[])
  const pixels=new Uint32Array(12+640*480)
  pixels.set([1,8,2,0,1,1,0,0,640,480,0,640*480*4])
  await ui.accept(pixels.buffer)
  ui.nativePresented({...full,seq:3,epoch:9},guest)
  ui.nativeCursor(current,guest)
  assert.equal(ui.backend.value,"Canvas 2D")
  assert.equal(ui.hidden(),false)
  assert.deepEqual(ui.sent,["ack"])
})

test("deltas arriving before the first invoke resolves preserve only a continuous backend",async t=>{
  const {frame}=clock(t)
  for(const paths of [["Metal"],["Vulkan"],["Vulkan","Metal"]]){
    const slow=Promise.withResolvers()
    const ui=await screen(owner,slow.promise)
    ui.nativePresented({...full,backend:"Metal"},owner)
    ui.enter()
    paths.forEach((backend,i)=>ui.nativePresented({backend,seq:i+2,epoch:7,full:false},owner))
    await frame()
    assert.equal(ui.layouts.length,1)
    slow.resolve(true)
    await tick()
    await frame()
    assert.equal(ui.backend.value,"Native wgpu · "+paths.at(-1))
    assert.equal(ui.layouts.length,paths.includes("Vulkan")?1:2)
    assert.deepEqual(ui.sent,[])
  }
})

test("only a committed full DX12 frame opts in, even when it arrives before layout resolves",async t=>{
  const {frame}=clock(t)
  const slow=Promise.withResolvers()
  const ui=await screen(owner,slow.promise)
  ui.nativePresented(full,owner)
  ui.enter()
  await frame()
  assert.equal(ui.layouts.length,1)
  slow.resolve(true)
  await tick()
  await frame()
  assert.deepEqual(ui.layouts[1].pointer,{epoch:7,x:6,y:10})
  ui.nativeCursor(feedback(2),owner)
  assert.ok(ui.hidden())
  ui.nativePresented({...full,epoch:8,seq:2},owner)
  assert.equal(ui.hidden(),false)
  ui.nativeCursor(feedback(2),owner)
  await frame()
  assert.equal(ui.hidden(),false)
  assert.equal(ui.layouts[2].pointer.epoch,8)
  ui.nativeCursor(feedback(3,true,8),owner)
  assert.ok(ui.hidden())
  assert.deepEqual(ui.sent,[])
})

test("legacy, malformed, delta, preview and foreign presentations cannot enable cursor layouts",async t=>{
  const {frame}=clock(t)
  for(const patch of [{cursorVersion:undefined},{cursorVersion:"1"},{epoch:0},{seq:0},{full:false},{backend:"other"}]){
    const ui=await screen(owner)
    ui.nativePresented({...full,...patch},owner)
    ui.nativePresented({...full,seq:2,full:false},owner)
    ui.enter()
    await frame()
    assert.equal(ui.layouts.length,1)
    assert.equal(ui.hidden(),false)
  }
  const ui=await screen(owner)
  ui.nativePresented(full,guest)
  ui.enter()
  await frame()
  assert.equal(ui.layouts.length,1)
  ui.reset(640,480,true,undefined,true)
  ui.nativePresented(full,owner)
  ui.enter()
  await frame()
  assert.equal(ui.layouts.length,1)
})

test("two windows with identical revisions cannot hide each other's local pointer",async t=>{
  const {frame}=clock(t)
  const home=await screen(owner), other=await screen(guest)
  for(const [ui,binding] of [[home,owner],[other,guest]]){
    ui.nativePresented(full,binding)
    ui.enter()
  }
  await frame()
  for(const wrong of [guest,{...owner,controlToken:"retired"},{...owner,sid:"other"}])
    home.nativeCursor(feedback(2),wrong)
  for(const invalid of [null,{},feedback(0),feedback(2,true,8),feedback("2"),feedback(2.5)])
    home.nativeCursor(invalid,owner)
  assert.equal(home.hidden(),false)
  home.nativeCursor(feedback(2),owner)
  assert.ok(home.hidden())
  assert.equal(other.hidden(),false)
  home.nativeCursor(feedback(2,"yes"),owner)
  assert.equal(home.hidden(),false)
  for(const args of [["fixture","home",2],["fixture","guest",3],["other","home",3]])
    assert.throws(()=>protocol.readEvent(protocol.rdpEnvelope("fixture","home",1,"nativeCursor",feedback(2),3),...args))
})

test("loss of focus, hit, binding, visibility or authority restores local cursor and rejects late feedback",async t=>{
  const {frame}=clock(t)
  for(const stop of [
    ui=>ui.blurPicture(),ui=>ui.refresh(),ui=>ui.retireNative(),ui=>ui.nativeFallback("device_lost"),
    ui=>ui.reset(),ui=>{ui.doc.hasFocus=()=>false},ui=>{ui.doc.elementFromPoint=()=>null},
    ...["nativePaused","relay","obstructed","active","visible"].map(name=>ui=>{ui.props[name]=!ui.props[name]}),
  ]){
    const ui=await screen(owner)
    ui.nativePresented(full,owner)
    ui.enter()
    await frame()
    ui.nativeCursor(feedback(2),owner)
    assert.ok(ui.hidden())
    stop(ui)
    ui.nativeCursor(feedback(2),owner)
    assert.equal(ui.hidden(),false)
    await tick()
    ui.nativeCursor(feedback(2),owner)
    assert.equal(ui.hidden(),false)
  }
})

test("a blocking dialog releases input but switches diagnostics to live canvas after the full frame",async t=>{
  clock(t)
  const ui=await screen(owner)
  assert.equal(ui.diagnostics.value.picture,"firstFrame")
  ui.nativePresented(full,owner)
  ui.nativePresented(full,owner)
  ui.nativePresented({...full,seq:2},guest)
  ui.nativeCursor(feedback(1),owner)
  ui.nativePresented({...full,seq:2,full:false},owner)
  ui.advance(1250)
  assert.equal(ui.diagnostics.value.fps,1.6)
  assert.equal(ui.diagnostics.value.picture,"pictureReady")
  assert.match(ui.statusText.value,/Native wgpu · DX12.*socketConnected/)
  assert.deepEqual(ui.sent,[])
  ui.props.obstructed=true
  await ui.place()
  assert.equal(ui.diagnostics.value.picture,"nativePaused")
  assert.equal(ui.diagnostics.value.historical,true)
  const pixels=new Uint32Array(12+640*480)
  pixels.set([1,8,3,0,1,1,0,0,640,480,0,640*480*4])
  await ui.accept(pixels.buffer)
  ui.advance(1500)
  assert.equal(ui.backend.value,"Canvas 2D")
  assert.equal(ui.diagnostics.value.path,"Canvas 2D")
  assert.equal(ui.diagnostics.value.historical,false)
  assert.equal(ui.diagnostics.value.picture,"pictureReady")
  await ui.accept(canvasFrame(8,4,3))
  ui.pointer({clientX:40,clientY:30,deltaX:0,deltaY:120})
  assert.deepEqual(ui.reasons.value,[])
  assert.deepEqual(ui.sent,["ack","ack"])
  ui.props.obstructed=false
  await ui.place()
  assert.equal(ui.diagnostics.value.picture,"pictureRecovering")
  assert.equal(ui.diagnostics.value.fps,undefined)
  ui.reset(640,480,true,guest)
  assert.equal(ui.diagnostics.value.path,"")
  assert.equal(ui.diagnostics.value.picture,"firstFrame")
})

test("native fallback diagnostics are local and handover never reports a hardware failure",async t=>{
  clock(t)
  for(const [detail,key] of [["handover",null],["device_lost","nativeLost"],["shared_mapping","sharedMapping"],
    ["window_hidden","nativeHidden"],["timeout","nativeTimeout"],["secret-ABC","nativeFailed"],["/private","nativeFailed"]]){
    const ui=await screen(owner)
    ui.nativePresented(full,owner)
    ui.nativeFallback(detail)
    await tick()
    assert.deepEqual(ui.reasons.value,key?["rdp."+key]:[])
    assert.deepEqual(ui.sent,[])
    assert.equal(ui.diagnostics.value.picture,"pictureRecovering")
  }
})

function canvasFrame(epoch,seq,base=0){
  const w=base?1:640,h=base?1:480
  const pixels=new Uint32Array(12+w*h)
  pixels.set([1,epoch,seq,base,Number(!base),1,0,0,w,h,0,w*h*4])
  return pixels.buffer
}

test("canvas probe requests once across a pending delta and ACKs only the new complete epoch",async t=>{
  clock(t)
  const page=readFileSync(new URL("../../../scripts/test-rdp-tauri/page.mjs",import.meta.url),"utf8")
  const action=page.slice(page.indexOf("async function refreshCanvas("),page.indexOf("async function canvasOverlap("))
  const old=Promise.withResolvers(),renders=[],reports=[]
  const ui=await screen(undefined,true,undefined,async frame=>{
    renders.push([frame.epoch,frame.seq])
    if(frame.seq===2)await old.promise
  })
  await ui.accept(canvasFrame(1,1))
  const drawn=[ui.acks.at(-1)]
  let pending
  const step=code=>{
    assert.equal(code,32)
    pending=ui.accept(canvasFrame(1,2,1))
  }
  const until=async done=>{
    assert.deepEqual(renders,[[1,1],[1,2]])
    assert.deepEqual(ui.sent,["ack","refresh"])
    await ui.accept(canvasFrame(2,3))
    drawn[0]=ui.acks.at(-1)
    assert.ok(done())
  }
  const run=new Function("drawn","document","check","step","until","marker",action+";return refreshCanvas")(
    drawn,{hasFocus:()=>false},assert.ok,step,until,(...args)=>reports.push(args))
  try { await run(ui.instance,0,32) }
  finally { old.resolve();await pending }
  await ui.accept(canvasFrame(2,3))
  assert.deepEqual(renders,[[1,1],[1,2],[2,3]])
  assert.deepEqual(reports,[[38,1,3]])
  assert.deepEqual(ui.sent,["ack","refresh","ack"])
  assert.deepEqual(ui.acks,[1,3])
})

test("late old delta is stale after refresh, but a real gap and renderer failure still recover",async t=>{
  clock(t)
  const ui=await screen(undefined,true,undefined,async frame=>{
    if(frame.seq===6)throw Error("device lost")
  })
  await ui.accept(canvasFrame(1,1))
  ui.refresh()
  await ui.accept(canvasFrame(1,2,1))
  await ui.accept(canvasFrame(2,3))
  assert.deepEqual(ui.sent,["ack","refresh","ack"])
  await ui.accept(canvasFrame(2,5,4))
  assert.deepEqual(ui.sent,["ack","refresh","ack","refresh"])
  await ui.accept(canvasFrame(3,6))
  await ui.accept(canvasFrame(4,7))
  assert.deepEqual(ui.sent,["ack","refresh","ack","refresh","refresh","ack"])
  assert.deepEqual(ui.acks,[1,3,7])
})

test("canvas publishes count once, ACK, duplicate frames and stale native events never add samples",async t=>{
  clock(t)
  const ui=await screen(undefined)
  const pixels=new Uint32Array(12+640*480)
  pixels.set([1,1,1,0,1,1,0,0,640,480,0,640*480*4])
  await ui.accept(pixels.buffer)
  await ui.accept(pixels.buffer)
  pixels[2]=2
  await ui.accept(pixels.buffer)
  ui.nativePresented({...full,seq:4},owner)
  ui.advance(1000)
  assert.equal(ui.diagnostics.value.path,"Canvas 2D")
  assert.equal(ui.diagnostics.value.fps,2)
  assert.deepEqual(ui.sent,["ack","ack"])
  ui.advance(1000)
  assert.equal(ui.diagnostics.value.fps,0)
  assert.equal(ui.diagnostics.value.picture,"pictureReady")
  assert.match(ui.statusText.value,/0 FPS.*socketConnected/)
  ui.refresh()
  assert.equal(ui.diagnostics.value.picture,"pictureRecovering")
  assert.equal(ui.diagnostics.value.fps,undefined)
  await ui.accept(pixels.buffer)
  assert.deepEqual(ui.sent,["ack","ack","refresh"])
  ui.reset()
  assert.equal(ui.diagnostics.value.path,"")
})

test("button chords, immediate drag dispatch and loss of capture keep exact order",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.canvas.value.setPointerCapture=()=>{}
  ui.input.value=ui.doc.activeElement={focus(){}}
  const mouse=(buttons,type="pointermove")=>ui.pointer({type,clientX:40,clientY:30,button:0,buttons,pointerId:4,preventDefault(){}})
  mouse(1,"pointerdown")
  for(let i=0;i<120;i++) mouse(1)
  assert.equal(ui.messages.filter(([,p])=>p.flags===0x800).length,120)
  assert.equal(ui.snapshot().local.moveDispatch.count,120)
  assert.equal(ui.snapshot().local.moveWait.count,120)
  for(const mask of [3,7,5,4]) mouse(mask)
  ui.lostCapture({pointerId:9})
  ui.lostCapture({pointerId:4})
  ui.lostCapture({pointerId:4})
  assert.deepEqual(ui.messages.slice(-5).map(([type,p])=>p.flags??type),[0xa000,0xc000,0x2000,0x1000,"releaseAll"])
})

test("fit waits for Vue during fractional resize, but a real overlay detaches immediately",async t=>{
  clock(t)
  const ui=await screen(owner)
  ui.nativePresented(full,owner)
  ui.viewport.value.getBoundingClientRect=()=>({width:307.2,height:240})
  ui.setHit(undefined)
  const pending=ui.place()
  ui.setHit({...rect,width:307.2})
  await pending
  assert.equal(ui.vw.value,307.2)
  assert.equal(ui.layouts.at(-1).width,307.2)
  assert.equal(ui.diagnostics.value.picture,"pictureReady")
  ui.setHit(null)
  const detached=ui.place()
  assert.equal(ui.diagnostics.value.picture,"pictureRecovering")
  await ui.accept(canvasFrame(8,2))
  await detached
  await tick()
  assert.deepEqual(ui.sent,["ack"])
})

test("a complete frame arriving before bind failure is preserved without another refresh",async t=>{
  clock(t)
  const bind=Promise.withResolvers()
  const ui=await screen(owner,bind.promise)
  await ui.accept(canvasFrame(1,1))
  bind.resolve(false)
  await tick()
  assert.deepEqual(ui.sent,["ack"])
})

test("server resize retires identical native geometry and fences late layout and presentation",async t=>{
  clock(t)
  for(const stale of [false,true]){
    const gate=Promise.withResolvers()
    const ui=await screen(owner,true,layout=>layout.width===310?gate.promise:true)
    ui.nativePresented(full,owner)
    if(stale){
      ui.setHit({...rect,width:310})
      void ui.place()
      await tick()
      ui.setHit(rect)
    }
    ui.reset(640,480,false,{...owner})
    await tick()
    gate.resolve(false)
    await tick()
    await ui.place()
    assert.equal(ui.layouts.length,stale?3:2)
    assert.equal(ui.layouts.at(-1).width,rect.width)
    assert.ok(ui.layouts.at(-1).revision>ui.layouts.at(-2).revision)
    assert.deepEqual(ui.detaches,[])
    ui.nativePresented({...full,seq:2},owner)
    assert.equal(ui.diagnostics.value.picture,"pictureRecovering")
    ui.nativePresented({...full,epoch:8,seq:3},owner)
    assert.equal(ui.diagnostics.value.path,"Native wgpu · DX12")
    assert.deepEqual(ui.sent,[])
  }
})

test("same-size resize fallback requests one full Canvas frame unless already received",async t=>{
  clock(t)
  for(const mode of ["rejected","early","covered"]){
    const gate=Promise.withResolvers()
    const ui=await screen(owner,true,()=>gate.promise)
    ui.nativePresented(full,owner)
    if(mode==="covered")ui.setHit(null)
    ui.reset(640,480,false,owner)
    await tick()
    assert.equal(ui.layouts.length,mode==="covered"?1:2)
    if(mode==="early")await ui.accept(canvasFrame(8,2))
    gate.resolve(false)
    await tick()
    await ui.place()
    await ui.place()
    assert.deepEqual(ui.sent,mode==="early"?["ack"]:["refresh"],mode)
    assert.equal(ui.detaches.length,mode==="covered"?0:1)
    await ui.accept(canvasFrame(7,1))
    if(mode!=="early")await ui.accept(canvasFrame(8,2))
    assert.deepEqual(ui.acks,[2])
    assert.equal(ui.diagnostics.value.path,"Canvas 2D")
    assert.deepEqual(ui.sent,mode==="early"?["ack"]:["refresh","ack"])
  }
})

test("resize fences an in-flight Canvas draw before the new epoch can ACK",async t=>{
  clock(t)
  const slow=Promise.withResolvers(),started=Promise.withResolvers()
  const ui=await screen(undefined,true,undefined,async frame=>{
    if(frame.seq===1){started.resolve();await slow.promise}
  })
  const old=ui.accept(canvasFrame(1,1))
  await started.promise
  ui.reset(640,480,false)
  await tick()
  await ui.accept(canvasFrame(2,2))
  slow.resolve()
  await old
  assert.deepEqual(ui.acks,[2])
  assert.deepEqual(ui.sent,["ack"])
})

test("unbound native failure requests one canvas frame",async t=>{
  clock(t)
  const ui=await screen(owner,false)
  await ui.place()
  assert.deepEqual(ui.sent,["refresh"])
  await ui.accept(canvasFrame(1,1))
  assert.deepEqual(ui.sent,["refresh","ack"])
})

test("slow GPU drops stale feedback and sends the last queued hit",async t=>{
  const {frame,expire}=clock(t)
  const {pane,pointer,layouts,hidden,place}=surface()
  await place()
  pointer.negotiate(7,1)
  pointer.move(1,2)
  await frame()
  pane.feedback(feedback(2))
  pointer.move(3,4)
  await tick()
  pointer.move(5,6)
  await expire()
  pane.feedback(feedback(3))
  assert.deepEqual(hidden,[true,false])
  assert.deepEqual(layouts.at(-1).pointer,{epoch:7,x:5,y:6})
  pane.feedback(feedback(4))
  assert.deepEqual(hidden,[true,false,true])
})

test("first stable calibration uses drag rounding and DPI layout once, including a matching desktop",async t=>{
  const {expire}=clock(t)
  for(const same of [true,false]){
    window.devicePixelRatio=1.25
    const ui=await screen(owner)
    ui.nativePresented(full,owner)
    ui.props.dynamic=true
    ui.vw.value=same?640:400.6
    ui.vh.value=same?480:300.25
    ui.props.freezeSize=true
    ui.scheduleResize()
    ui.props.freezeSize=false
    window.devicePixelRatio=1.5
    ui.instance.$.exposed.calibrate(same?640:401,same?480:300)
    await tick()
    await expire()
    assert.deepEqual(ui.sent,same?[]:["resize"])
    if(!same)assert.deepEqual(ui.messages[0][1],{width:401,height:300})
    assert.equal(ui.layouts.length,2)
    assert.deepEqual(ui.detaches,[])
    ui.scheduleResize()
    await expire()
    assert.deepEqual(ui.sent,same?[]:["resize"])
    assert.equal(ui.diagnostics.value.path,"Native wgpu · DX12")
  }
})

test("geometry preserves committed epoch, resize refusal is deduplicated and stale ACKs cannot restore it",async t=>{
  const {expire}=clock(t)
  const ui=await screen(owner)
  ui.nativePresented(full,owner)
  ui.setHit({...rect,width:310})
  await ui.place()
  ui.nativePresented({...full,seq:2,full:false},owner)
  assert.equal(ui.diagnostics.value.picture,"pictureReady")
  ui.props.dynamic=true
  for(let i=0;i<3;i++){ui.scheduleResize();await expire()}
  assert.deepEqual(ui.sent,["resize"])
  ui.vw.value=350
  ui.scheduleResize()
  await expire()
  assert.deepEqual(ui.sent,["resize","resize"])
  ui.refresh()
  ui.nativePresented({...full,seq:3,full:false},owner)
  assert.equal(ui.diagnostics.value.picture,"pictureRecovering")
})

test("web and clipped Canvas continue across overlays with no refresh on removal",async t=>{
  clock(t)
  for(const hit of [undefined,rect]){
    const ui=await screen(undefined)
    await ui.accept(canvasFrame(1,1))
    ui.setHit(null)
    await ui.place()
    await ui.accept(canvasFrame(1,2,1))
    assert.deepEqual(ui.acks,[1,2])
    ui.setHit(hit)
    await ui.place()
    await ui.place()
    assert.deepEqual(ui.sent,["ack","ack"])
    await ui.accept(canvasFrame(1,3,2))
    assert.deepEqual(ui.acks,[1,2,3])
  }
})

test("partial overlays block covered hits including pointer capture, without disabling exposed pixels",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.setHit(null)
  await ui.place()
  ui.canvas.value.setPointerCapture=()=>{}
  ui.input.value=ui.doc.activeElement={focus(){}}
  ui.doc.elementFromPoint=x=>x<160?ui.canvas.value:{}
  const wheel=x=>ui.pointer({clientX:x,clientY:30,deltaX:0,deltaY:120})
  const mouse=(type,x)=>ui.pointer({type,clientX:x,clientY:30,pointerId:4,buttons:1,button:0,preventDefault(){}})
  wheel(170)
  mouse("pointerdown",180)
  wheel(40)
  mouse("pointerdown",40)
  mouse("pointermove",175)
  mouse("pointerup",175)
  assert.deepEqual(ui.sent,["ack","mouse","mouse","releaseAll"])
  for(const name of ["panelOpen","obstructed","nativePaused","relay"]){
    ui.props[name]=true
    wheel(40)
    ui.props[name]=false
  }
  ui.doc.hasFocus=()=>false
  wheel(40)
  assert.equal(ui.sent.length,4)
})

test("a congested movement rechecks the hit before sending",async t=>{
  const {expire}=clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.props.congested=()=>true
  ui.pointer({type:"pointermove",clientX:40,clientY:30,buttons:0,pointerId:3})
  ui.doc.elementFromPoint=()=>({})
  ui.props.congested=()=>false
  await expire()
  assert.deepEqual(ui.sent,["ack"])
})

test("a modal blocks even uncovered hits, while Canvas keeps publishing behind it",async t=>{
  clock(t)
  const ui=await screen(undefined)
  await ui.accept(canvasFrame(1,1))
  ui.input.value=ui.doc.activeElement={focus(){}}
  const key=()=>ui.key({type:"keydown",key:"Control",code:"ControlLeft",ctrlKey:true,preventDefault(){}})
  key()
  const prior=globalThis.getComputedStyle
  globalThis.getComputedStyle=()=>({visibility:"visible"})
  t.after(()=>{if(prior)globalThis.getComputedStyle=prior;else delete globalThis.getComputedStyle})
  const mask={contains:()=>false,getClientRects:()=>[rect]}
  ui.canvas.value.ownerDocument={querySelectorAll:()=>[mask]}
  await ui.place()
  key()
  const wheel=()=>ui.pointer({clientX:40,clientY:30,deltaX:0,deltaY:120})
  wheel()
  await ui.accept(canvasFrame(1,2,1))
  assert.deepEqual(ui.sent,["ack","key","releaseAll","ack"])
  ui.canvas.value.ownerDocument.querySelectorAll=()=>[]
  await ui.place()
  wheel()
  assert.deepEqual(ui.sent,["ack","key","releaseAll","ack","mouse"])
})
