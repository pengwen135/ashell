import {createApp,h,ref,nextTick} from "vue"
import {createPinia} from "pinia"
import {createI18n} from "vue-i18n"
import {invoke} from "@tauri-apps/api/core"
import RdpView from "@/components/RdpView.vue"
import RdpScreen from "@/components/RdpScreen.vue"
import {createHost} from "@/api/hosts"
import {rdp} from "@/api/rdp"
import {defaultProfile} from "@/utils/rdp"
import {nativeRect} from "@/utils/rdpNative"
import {rdpRendezvous} from "@/utils/newWindow"
import {getCurrentWebviewWindow} from "@tauri-apps/api/webviewWindow"
import strings from "@/locales/en-US/rdp"
import {observeCursor} from "./cursor-page.mjs"

const guest=new URLSearchParams(location.search).get("kind")==="rdp"
const marker=(code,a=0,b=0)=>invoke("marker",{code,a,b})
let stage=0
async function step(n){stage=n;await marker(n)}
const sleep=ms=>new Promise(resolve=>setTimeout(resolve,ms))
async function until(test,ms=10000){
  const limit=performance.now()+ms
  do{
    const found=await test()
    if(found) return found
    await sleep(60)
  }while(performance.now()<limit)
  throw Error("timeout")
}
const $=s=>document.querySelector(s)
const cursor=import.meta.env.VITE_RDP_PROBE_CURSOR==="1" && !location.search.includes("probe=invalid")
  ? observeCursor({guest,marker,until,sleep}) : undefined
const button=label=>[...document.querySelectorAll("button")].find(b=>b.offsetWidth && b.innerText.trim()===label)
const click=async text=>(await until(()=>button(text))).click()
const native=()=>$(".tools")?.innerText.includes("Native wgpu") && $(".tools").innerText.includes("Connected")
const check=value=>{if(!value)throw Error("check")}
let cert, owner=false, sent=0, binary=0, lastNative=0, decisions=0, lastAck=0
let guestControl
let secondPort,secondCert,secondNative=0,secondDecisions=0
let canvasOnly=false,splitPane
const drawn=[0,0]
function canvasBackend(root=document){
  const canvas=root.querySelector(".picture canvas")
  check(canvas && canvas.width===256 && canvas.height===240)
  const backend=canvas.getContext("2d")?1:canvas.getContext("webgl2")?2:canvas.getContext("webgpu")?3:0
  check(backend)
  return backend
}
// Observe genuine messages at the socket boundary without modifying traffic.
const Socket=window.WebSocket
window.WebSocket=class extends Socket {
  constructor(...args){
    super(...args)
    if(!this.url.endsWith("/api/rdp/stream"))return
    this.second=false
    this.addEventListener("message",e=>{
      if(typeof e.data!=="string"){
        if(!this.second)binary++
        const header=new DataView(e.data)
        this.fullSeq=header.getUint32(16,true)===1?header.getUint32(8,true):0
        void marker(this.second?79:78,header.getUint32(4,true),header.getUint32(8,true))
        return
      }
      const message=JSON.parse(e.data)
      const {type,payload:p,sid,viewId}=message
      if(canvasOnly && (type.startsWith("native") || type==="error" || type==="handoverFailed"))
        void marker(98)
      if(type==="certificate")this.second=!!secondPort && p.port===secondPort
      cursor?.receive(this,message)
      if(this.second){
        if(type==="certificate")secondCert=p
        if(type==="nativePresented" && p.backend==="DX12"){
          secondNative=p.seq
          void marker(96,p.epoch,p.seq)
        }
        if(type==="nativeFallback")void marker(91)
        return
      }
      if(type==="certificate")cert=p
      if(type==="ownership"){
        owner=p.active
        if(guest)guestControl=owner?{sid,controlToken:p.controlToken,viewId}:undefined
        void marker(61,Number(owner),Number(!!p.controlToken))
      }
      if(type==="nativePresented" && p.backend==="DX12"){
        lastNative=p.seq
        void marker(90,p.epoch,p.seq)
      }
      if(type==="nativeFallback")void marker(guest && owner && p.reason==="handover"?65:91)
      if(type==="error" && /^RDP_[A-Z_]+$/.test(p?.code))void marker(92)
    })
  }
  send(data){
    if(typeof data==="string" && data.startsWith("{")){
      const {type,payload:p,viewId}=JSON.parse(data)
      if(canvasOnly && type==="refresh")void marker(35,this.second?2:1,drawn[Number(this.second)])
      if(type==="attach")cursor?.attach(this,viewId)
      if(guest && type==="attach"){
        const id=rdpRendezvous(location.search)
        check(viewId===id && getCurrentWebviewWindow().label==="ashell-rdp-"+id)
        void marker(83,1,1)
      }
      if(type==="ack"){
        if(canvasOnly && this.fullSeq===p.seq){
          const index=Number(this.second)
          const backend=canvasBackend(this.second?splitPane:$("#app"))
          drawn[index]=p.seq
          void marker(30+index,backend,p.seq)
        }
        if(!this.second)lastAck=p.seq
        if(guest && !owner){
          check(this.fullSeq===p.seq)
          void marker(60,canvasBackend(),p.seq)
        }
        void marker(62,this.second?2:1,p.seq)
      }
      if(type==="certificateDecision"){
        if(this.second)secondDecisions++
        else decisions++
      }
      if(["mouse","key","text"].includes(type))sent++
    }
    return super.send(data)
  }
}

function wheel(){
  const picture=$(".picture")
  const r=picture.getBoundingClientRect()
  picture.dispatchEvent(new WheelEvent("wheel",{bubbles:true,cancelable:true,
    clientX:r.x+r.width/2,clientY:r.y+r.height/2,deltaY:120}))
}
async function input(blocked){
  const initial=sent
  let gate
  window.addEventListener("probe-gate",e=>{gate=e.detail},{once:true})
  wheel()
  await sleep(180)
  check(gate)
  const [covered,obstructed,active,shown,ready,enabled]=gate
  await marker(95,Number(covered)+2*Number(obstructed),Number(enabled))
  if(blocked)check((covered || obstructed) && !enabled)
  else check(active && shown && ready && !covered && !obstructed)
  await marker(blocked?94:93,Number(document.hasFocus()),sent-initial)
  if(blocked)check(sent===initial)
  else if(enabled)check(sent>initial)
}
async function prepare(second){
  const [port,password]=await invoke("fixture",{second})
  const host=await createHost({gid:0,protocol:"rdp",addr:"127.0.0.1",port:String(port),username:"fixture",
    name:second?"Split probe":"Local probe",rdp_profile:{...defaultProfile(),width:256,height:240,domain:"LOOP"}})
  check(host.id>0)
  return {port,password,hostId:host.id}
}
function mount(hostId,mounted,element,onScreen){
  const app=createApp({render:()=>mounted.value?h(RdpView,{hostId,active:true,visible:true,standalone:guest}):null})
  app.use(createPinia()).use(createI18n({legacy:false,locale:"en",messages:{en:{rdp:strings}},missingWarn:false,fallbackWarn:false}))
  if(onScreen)app.mixin({mounted(){if(this.$.type===RdpScreen)onScreen(this)}})
  app.mount(element)
  return app
}
async function connectSplit(){
  const pane=document.createElement("div")
  splitPane=pane
  pane.style.cssText="position:fixed;right:0;top:0;width:54vw;height:100vh"
  document.body.append(pane)
  const find=text=>[...pane.querySelectorAll("button")].find(b=>b.innerText.trim()===text)
  const data=await prepare(true)
  secondPort=data.port
  let screen
  const app=mount(data.hostId,ref(true),pane,value=>{screen=value})
  const field=await until(()=>pane.querySelector("input[type=password]"))
  field.value=data.password
  data.password=""
  field.dispatchEvent(new Event("input",{bubbles:true}))
  pane.querySelector("form button.primary").click()
  await until(()=>secondCert && find("Trust once"))
  check(secondCert.host==="127.0.0.1" && secondCert.port===data.port && !secondCert.changed && !secondDecisions)
  check(await invoke("matches_peer",{fingerprint:secondCert.fingerprint,second:true}))
  find("Trust once").click()
  return {pane,find,get screen(){return screen},app}
}
async function split(overlap){
  const other=await connectSplit()
  const {pane,find,app}=other
  await until(()=>secondNative || pane.querySelector(".picture canvas"))
  const picture=pane.querySelector(".picture"),view=pane.querySelector(".viewport")
  const r=picture.getBoundingClientRect(),v=view.getBoundingClientRect()
  const area=nativeRect(picture,view)
  await marker(70,area?1:area===null?2:0,innerWidth)
  const hits=(xs,ys)=>xs.flatMap(x=>ys.map(y=>picture.contains(document.elementFromPoint(x,y))))
    .reduce((mask,hit,i)=>mask+(hit?1<<i:0),0)
  const xs=[r.left+.5,r.left+r.width/2,r.right-.5],ys=[r.top+.5,r.top+r.height/2,r.bottom-.5]
  await marker(77,hits(xs,ys),hits(xs.map(x=>Math.min(innerWidth-1,x)),ys))
  for(const [i,k] of ["left","top","right","bottom","width","height"].entries())
    await marker(71+i,Math.round(r[k]*10000),Math.round(v[k]*10000))
  await until(()=>secondNative && pane.querySelector(".tools")?.innerText.includes("Connected"))
  check(secondDecisions===1 && native() && nativeRect(picture,view))
  const left=$(".picture").getBoundingClientRect(),right=pane.querySelector(".picture").getBoundingClientRect()
  check(left.right<=right.left)
  await marker(97,Math.ceil(left.right),Math.floor(right.left))
  if(cursor)await cursor.settle(2)
  if(overlap){
    const refresh=async code=>{
      const before=secondNative
      await step(code)
      other.screen.$emit("send","refresh",{})
      await until(()=>secondNative>before)
      await marker(63,before,secondNative)
      if(cursor)await cursor.settle(2)
    }
    await step(20)
    await click("Move to window")
    await until(async()=>!owner && (await invoke("probe_state"))[1],24000)
    await refresh(21)
    await step(22)
    const prior=lastNative
    await click("Return to tab")
    await until(async()=>owner && lastNative>prior && native() && (await invoke("probe_state"))[2],24000)
    if(cursor)await cursor.settle(1)
    await refresh(23)
    check(secondDecisions===1 && decisions===1)
  }
  await step(18)
  find("Disconnect").click()
  await until(()=>find("Reconnect"))
  app.unmount()
  pane.remove()
  await sleep(350)
  check(native())
}
const randomControl=()=>({sid:crypto.randomUUID(),controlToken:crypto.randomUUID(),viewId:crypto.randomUUID()})
// Only entered on a cursor-observed build with actual canvas-only capabilities.
async function refreshCanvas(screen,index,code){
  const before=drawn[index]
  check(before>0 && !document.hasFocus())
  await step(code)
  // The mixin captures the component proxy. Use its exposed canvas action so
  // an in-flight delta is invalidated before the new epoch can arrive.
  screen.$.exposed.refresh()
  await until(()=>drawn[index]>before)
  await marker(38+index,before,drawn[index])
}
async function canvasOverlap(screen){
  await until(()=>drawn[0] && $(".tools")?.innerText.includes("Connected"))
  await refreshCanvas(screen,0,32)
  $("#app").style.width="45vw"
  await step(17)
  const other=await connectSplit()
  await until(()=>drawn[1] && other.pane.querySelector(".tools")?.innerText.includes("Connected"))
  check(secondDecisions===1 && decisions===1)
  await step(20)
  await click("Move to window")
  await until(async()=>!owner && (await invoke("probe_state"))[1],24000)
  await refreshCanvas(other.screen,1,21)
  await step(22)
  await click("Return to tab")
  await until(async()=>owner && (await invoke("probe_state"))[2],24000)
  await refreshCanvas(screen,0,33)
  await refreshCanvas(other.screen,1,23)
  await step(18)
  other.find("Disconnect").click()
  await until(()=>other.find("Reconnect"))
  other.app.unmount()
  other.pane.remove()
  check(secondDecisions===1 && decisions===1 && !lastNative && !secondNative)
}
async function rejectLayout(control){
  const layout={...control,revision:1,visible:true,x:0,y:0,width:256,height:240}
  check(await invoke("rdp_native_layout",{layout})===false)
}
async function rejectBoth(control){
  await rejectLayout(control)
  check(await invoke("rdp_native_detach",control)===false)
}
async function test(){
  if(new URLSearchParams(location.search).get("probe")==="invalid"){
    await rejectBoth(randomControl())
    await marker(66)
    await invoke("finish",{ok:true})
    return
  }
  await step(1)
  if(cursor)await cursor.start()
  check(location.hostname==="tauri.localhost")
  if(!guest)await until(async()=>(await invoke("probe_state"))[3])
  const caps=await rdp.capabilities()
  const [overlap]=await invoke("probe_state")
  await marker(64,Number(overlap),Number(caps.nativeWindow===true))
  await marker(80,Number(caps.available),Number(caps.renderers.includes("native-wgpu")))
  check(caps.available)
  if(cursor && !caps.renderers.includes("native-wgpu")){
    check(overlap && !Object.hasOwn(caps,"nativeWindow") && caps.available===true && caps.dynamicResolution===true &&
      caps.handover===true && caps.fileTransfer===true && caps.textClipboard===true &&
      caps.renderers.length===1 && caps.renderers[0]==="canvas2d")
    canvasOnly=true
    await marker(29,1,1)
  }
  let password="",hostId=0,port=0
  if(!guest){
    await step(2)
    ;({port,password,hostId}=await prepare(false))
  }
  await step(3)
  const mounted=ref(true)
  let screen
  const app=mount(hostId,mounted,"#app",value=>{screen=value})
  if(guest){
    check(caps.handover===true)
    await marker(84,Number(caps.nativeWindow===true),Number(caps.handover===true))
    if(caps.nativeWindow===true){
      check(caps.renderers.includes("native-wgpu"))
      await until(()=>owner && lastAck && lastNative && native(),16000)
      if(cursor)await cursor.settle(1)
    }else{
      await until(()=>owner && lastAck && binary && $(".picture canvas"),16000)
      const before=lastAck
      if(canvasOnly)await refreshCanvas(screen,0,34)
      else screen.$emit("send","refresh",{})
      await until(()=>owner && lastAck>before && $(".picture canvas"))
      check(!lastNative)
      await marker(81,canvasBackend(),lastAck)
    }
    await rejectLayout(randomControl())
    if(caps.nativeWindow===true){
      check(guestControl?.controlToken && guestControl.viewId===rdpRendezvous(location.search))
      const wrong=crypto.randomUUID()
      check(wrong!==guestControl.viewId)
      const prior=lastNative
      await rejectBoth({...guestControl,viewId:wrong})
      guestControl=undefined
      await marker(67)
      screen.$emit("send","refresh",{})
      await until(()=>owner && lastNative>prior && native())
      await marker(68,prior,lastNative)
      if(cursor)await cursor.settle(1)
    }
    await step(4)
    if(!overlap)await click("Return to tab")
    return
  }
  const inputField=await until(()=>$(".rdp-view input[type=password]"))
  inputField.value=password
  password=""
  inputField.dispatchEvent(new Event("input",{bubbles:true}))
  $(".rdp-view form button.primary").click()
  await step(5)
  await until(()=>cert && button("Trust once"))
  check(cert.host==="127.0.0.1" && cert.port===port && !cert.changed && decisions===0)
  check(await invoke("matches_peer",{fingerprint:cert.fingerprint,second:false}))
  await click("Trust once")
  await step(6)
  await until(()=>lastNative || lastAck,15000)
  if(canvasOnly){
    await canvasOverlap(screen)
    return finish(mounted,app)
  }
  async function measure(){
    const picture=$(".picture"),view=$(".viewport")
    const r=picture.getBoundingClientRect(),v=view.getBoundingClientRect()
    const size=x=>Math.round(x*64)
    await marker(84,size(r.width),size(r.height))
    await marker(85,size(v.width),size(v.height))
    await marker(86,size(view.clientWidth),size(view.clientHeight))
    const area=nativeRect(picture,view)
    await marker(87,area?1:area===null?2:0,Number(!!$(".picture canvas")))
  }
  await measure()
  await until(()=>lastNative && native(),15000)
  check(decisions===1)
  await marker(82,binary,lastAck)
  if(cursor)await cursor.settle(1)
  await input(false)
  const rect=()=>$(".picture").getBoundingClientRect()
  await step(7)
  let prev=lastNative
  const old=rect().width
  await invoke("resize_probe")
  await until(()=>Math.abs(rect().width-old)>30)
  await sleep(360)
  await until(()=>lastNative>prev && native())
  if(cursor)await cursor.settle(1)
  await step(8)
  prev=lastNative
  const width=rect().width
  $("#app").style.width="45vw"
  await until(()=>rect().width<width)
  await sleep(350)
  await until(()=>lastNative>prev && native())
  await sleep(1450)
  check(native())
  if(cursor)await cursor.settle(1)
  await step(17)
  await split(overlap)
  await step(16)
  prev=lastNative
  $("#app").style.width="100vw"
  await sleep(400)
  await until(()=>lastNative>prev && native())
  if(cursor)await cursor.settle(1)
  await step(9)
  const menu=document.createElement("div")
  menu.setAttribute("role","menu")
  menu.style.cssText="position:fixed;inset:30%;background:black;z-index:100"
  const prior=lastNative
  document.body.append(menu)
  await until(()=>$(".picture canvas") && lastAck>prior)
  await input(true)
  await step(10)
  menu.remove()
  await until(()=>lastNative>prior && native())
  if(cursor)await cursor.settle(1)
  await input(false)
  await step(11)
  const before=lastNative
  await click("Files")
  await until(()=>$(".rdp-view aside") && lastAck>before)
  await input(true)
  await step(15)
  $(".rdp-view aside .dismiss").click()
  await until(()=>lastNative>before && native())
  if(cursor)await cursor.settle(1)
  await input(false)
  await step(12)
  if(!overlap){
    const oldNative=lastNative
    await click("Move to window")
    await until(()=>owner && lastNative>oldNative && native(),24000)
    if(cursor)await cursor.settle(1)
  }
  await finish(mounted,app)
}
async function finish(mounted,app){
  await step(13)
  await click("Disconnect")
  await until(()=>button("Reconnect"))
  mounted.value=false
  await nextTick()
  app.unmount()
  await sleep(600)
  await step(14)
  await invoke("finish",{ok:true})
}
test().catch(async()=>{
  await marker(99,stage,Number(document.hidden))
  if(!guest) await invoke("finish",{ok:false})
})
