// Loaded by the disposable UI runner only. Observe CDP traffic without
// installing any script in Vue or touching WebSocket methods.
import assert from "node:assert/strict"
import {createHash} from "node:crypto"
import png from "pngjs"
import {parseFrame} from "../../src/utils/rdpFrame.ts"

const sizes=[[256,240],[320,252],[256,240]]
const clock=()=>Math.round(performance.now())
const hash=bytes=>createHash("sha256").update(bytes).digest("hex")
const trace=[]
export function observe(msg){
  const sent=msg.method==="Network.webSocketFrameSent"
  if(!sent && msg.method!=="Network.webSocketFrameReceived") return
  const {opcode,payloadData}=msg.params.response
  const ms=clock()
  if(opcode===2 && !sent){
    const data=Uint8Array.from(Buffer.from(payloadData,"base64")).buffer
    trace.push({type:"frame",data,ms})
    console.log(ms,"frame epoch seq base full count",...new Uint32Array(data,0,6).slice(1))
  }
  if(opcode!==1 || !payloadData.startsWith("{")) return
  const {type,payload}=JSON.parse(payloadData)
  if(!(sent?["resize","ack","refresh","attach"]:["ready","resize"]).includes(type)) return
  const event={type:sent?"send-"+type:type,ms}
  if(type==="ack") event.seq=payload.seq
  if(type==="resize" || type==="ready") event.size=[payload.width,payload.height]
  trace.push(event)
  console.log("WSS",event)
}

function reference(phase,marked){
  const [w,h]=sizes[phase], out=Buffer.alloc(w*h*4)
  for(let y=0;y<h;y++) for(let x=0;x<w;x++){
    const offset=(y*w+x)*4
    out[offset]=x<128?52:x<256?194:231
    out[offset+1]=phase?12*Math.floor(y/12)+1:122
    out[offset+2]=81+phase
    out[offset+3]=255
    if(marked && x>=w-4 && y>=h-4) out.fill(208+phase,offset,offset+3)
  }
  return out
}

// Each generation starts with full coverage, which may include the black
// unpainted suffix. Verify every intermediate frame, not just the screenshot.
function checkWire(){
  let phase=-1, cursor={epoch:0,seq:0,synced:false}, pending=0, requests=0, attaches=0
  let pixels,ref,rows,marked
  for(const event of trace){
    if(event.type==="send-attach"){attaches++;continue}
    if(event.type==="send-resize"){
      assert.ok(marked && !pending && requests===phase)
      assert.deepEqual(event.size,sizes[++requests])
      continue
    }
    if(event.type==="ready" || event.type==="resize"){
      assert.equal(event.type,phase<0?"ready":"resize")
      assert.equal(++phase,requests)
      assert.deepEqual(event.size,sizes[phase])
      ref=reference(phase,false)
      pixels=Buffer.alloc(ref.length)
      rows=0
      marked=false
      continue
    }
    if(event.type==="send-ack"){
      assert.ok(pending && event.seq===pending)
      pending=0
      continue
    }
    assert.ok(event.type==="frame" && !pending && !marked && phase===requests)
    const [w,h]=sizes[phase], frame=parseFrame(event.data,w,h,cursor)
    assert.ok(frame && frame.epoch===phase+1 && frame.seq===cursor.seq+1)
    assert.equal(frame.full,rows===0)
    cursor={epoch:frame.epoch,seq:frame.seq,synced:true}
    pending=frame.seq
    for(const p of frame.parts){
      const bytes=Buffer.from(p.bytes)
      const rgba=p.codec?png.PNG.sync.read(bytes).data:bytes
      for(let y=0;y<p.height;y++)
        rgba.copy(pixels,4*((p.y+y)*w+p.x),4*y*p.width,4*(y+1)*p.width)
    }
    if(rows===h){
      assert.ok(pixels.equals(reference(phase,true)) && !frame.full)
      marked=true
      console.log("Confirmed post-input delta",phase,frame.seq-1,"->",frame.seq)
    }else{
      let n=0
      const step=w*4*12
      while(n<ref.length && ref.subarray(n,n+step).equals(pixels.subarray(n,n+step))) n+=step
      assert.ok(n>0 && n>=rows*w*4)
      rows=n/(4*w)
      for(;n<pixels.length;n+=4) assert.equal(pixels.readUInt32BE(n),255)
    }
  }
  assert.ok(attaches===1 && requests===2 && phase===2 && marked && !pending)
}

export async function desktop({peer,en,wait,find,click,shot,evaluate,call,state,sleep,bar,visible,observed,stage}){
  // Like the original display fixture, constrain only the available CSS
  // viewport. Its size now follows actual browser metrics via vw and vh.
  await evaluate('document.querySelector(".rdp-view .viewport").style.cssText="flex:none;width:calc(100vw - 1024px);height:calc(100vh - 610px)"')
  const viewport=()=>evaluate(find(".rdp-view .viewport")+".getBoundingClientRect().toJSON()")
  const measured=async(w,h)=>{
    const r=await viewport()
    assert.deepEqual([r.width,r.height],[w,h])
    console.log(clock(),"viewport",w,h)
  }
  const metrics=async(w,h)=>{
    await call("Emulation.setDeviceMetricsOverride",{width:w+1024,height:h+610,deviceScaleFactor:1,mobile:false})
    await measured(w,h)
  }
  const screenshot=async(p,marked)=>{
    const [w,h]=sizes[p], ref=reference(p,marked)
    const name="resize-"+p+(marked?"-input":"-desktop")
    return wait(async()=>{
      const r=await evaluate("(()=>{const c=document.querySelector('.picture canvas');if(!c)return null;return [c.width,c.height,c.getBoundingClientRect().toJSON()]})()")
      if(!r || r[0]!==w || r[1]!==h || r[2].width!==w || r[2].height!==h) return false
      const im=await shot(name), bytes=Buffer.alloc(w*h*4)
      const x=Math.round(r[2].x), y=Math.round(r[2].y)
      assert.ok(x>=0 && y>=0 && x+w<=im.width && y+h<=im.height)
      for(let i=0;i<h;i++){
        const off=4*((i+y)*im.width+x)
        im.data.copy(bytes,i*w*4,off,off+w*4)
      }
      if(!ref.equals(bytes)) return false
      console.log(clock(),name,w*h,"RGBA",hash(bytes))
      return r[2]
    },name,12000)
  }
  await measured(...sizes[0])
  await observed("NLA","CONNECTED")
  await wait(()=>state.snapshots.at(-1)?.dynamicResolutionState==="allowed" &&
    state.snapshots.at(-1).dynamicResolution===true,"DISP allowed")
  await click(".tools input[type=checkbox]")
  assert.equal(await evaluate(find(".tools input[type=checkbox]")+".checked"),false)
  const expected=[]
  for(let p=0;p<3;p++){
    const [w,h]=sizes[p]
    if(p){
      stage("DISP "+p)
      if(p===1){
        await bar(en?"Display":"显示")
        await visible('[data-display="allowed"]',"")
        await click(".rdp-view aside input[type=checkbox]")
        assert.ok(await evaluate(find(".rdp-view aside input[type=checkbox]")+".checked"))
        await click(".rdp-view aside .dismiss")
        await sleep(750)
        assert.equal(state.resizes.length,0)
        // The intermediate viewport is observed but must not survive debounce.
        await metrics(288,246)
        await sleep(55)
      }
      const t=clock()
      await metrics(w,h)
      expected.push({width:w,height:h})
      await wait(()=>state.resizes.length>=p,"resize request")
      assert.deepEqual(state.resizes,expected)
      await observed("LAYOUT "+p+" "+w+" "+h)
      await wait(()=>trace.filter(e=>e.type==="resize").length>=p,"resize response")
      const request=trace.filter(e=>e.type==="send-resize")[p-1]
      const response=trace.filter(e=>e.type==="resize")[p-1]
      console.log("observed ms metrics-to-request",request.ms-t,"request-to-resize",response.ms-request.ms)
    }
    stage("pixels "+p)
    await observed("PAINTED "+p+" "+w+" "+h)
    const rect=await screenshot(p,false)
    const tools=await evaluate(find(".tools")+".innerText")
    const backend=tools.match(/WebGPU|WebGL2/)?.[0]
    assert.ok(backend && tools.includes(w+"×"+h))
    console.log("renderer",backend)
    stage("corner "+p)
    for(const type of ["mousePressed","mouseReleased"])
      await call("Input.dispatchMouseEvent",{type,x:rect.right-0.5,y:rect.bottom-0.5,button:"left",clickCount:1})
    await observed("INPUT "+p+" 0","INPUT "+p+" 1")
    const key="asd"[p]
    for(const type of ["rawKeyDown","keyUp"])
      await call("Input.dispatchKeyEvent",{type,key,code:"Key"+key.toUpperCase(),windowsVirtualKeyCode:key.toUpperCase().charCodeAt(0)})
    await observed("INPUT "+p+" 2","INPUT "+p+" 3")
    await screenshot(p,true)
    await sleep(850)
    assert.deepEqual(state.resizes,expected)
  }
  stage("disconnect")
  state.confirm=true
  await bar(en?"Disconnect":"断开")
  await wait(()=>state.closed===1,"disconnect")
  await observed("EXIT")
  assert.equal((await peer.done)[0],0)
  assert.ok(!peer.events.has("FAILED") && state.wasm && state.streams===1)
  assert.equal(state.certs.length,1)
  assert.equal(state.decisions.length,1)
  checkWire()
  console.log("One NLA, WSS, certificate and ready. Two layouts and resizes, no repeated requests.")
}
