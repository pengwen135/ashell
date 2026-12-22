import assert from "node:assert/strict"
import {toolbar} from "./test-rdp-ui-toolbar.mjs"

export async function configure(call,state,args){
  state.backend=args.includes("--2d")?"Canvas 2D":args.includes("--gl")?"WebGL2":"WebGPU"
  await call("Page.addScriptToEvaluateOnNewDocument",{source:`
    Object.defineProperty(navigator,"clipboard",{value:undefined})
    document.execCommand=()=>false
    ${state.backend!=="WebGPU"?'Object.defineProperty(navigator,"gpu",{value:undefined})':""}
    ${state.backend==="Canvas 2D"?'Object.defineProperty(window,"WebGL2RenderingContext",{value:undefined})':""}
  `})
}

export async function flow({en,wait,find,click,fill,shot,size,evaluate,call,state,sleep,select,home}){
  const visible=(selector,text)=>wait(()=>evaluate("!!("+find(selector,text)+")"),selector+" "+text,15000)
  const {action:bar,diagnostics}=toolbar({en,evaluate,find,click})
  const renderer=async expected=>{
    await diagnostics()
    await visible(".rdp-view aside dl",expected)
    await click(".rdp-view aside .dismiss")
  }
  const box=selector=>evaluate(find(selector)+".getBoundingClientRect().toJSON()")
  const move=(x,y)=>call("Input.dispatchMouseEvent",{type:"mouseMoved",x,y})
  const status=()=>evaluate(`(()=>{
    const p=document.querySelector(".picture"), c=p.querySelector(".remote-cursor")
    return [getComputedStyle(p).cursor==="none",!!c?.getClientRects().length]
  })()`)
  async function check(hidden,shown){
    await wait(async()=>{
      const [css,layer]=await status()
      return css===hidden && layer===shown
    },"local hidden "+hidden+" overlay "+shown)
  }
  const pixel=(image,x,y)=>image.data.readUIntBE(4*(image.width*Math.floor(y)+Math.floor(x)),3)
  await fill(".rdp-view form input[type=password]","fixture")
  await click(".rdp-view form button.primary")
  await visible(".card","CN=rdp.invalid")
  await click(".card button",en?"Trust once":"仅本次信任")
  await wait(()=>state.acks.length===1,"first ACK",20000)
  await renderer(state.backend)
  const session=state.sessions[0]
  const report=()=>console.log(state.backend,"desktop",session.seq,"ACK",state.acks.length)
  report()
  const shape=(color="ff0088ff")=>{
    const bytes=Buffer.alloc(32*24*4,color,"hex")
    bytes.fill(0,0,4*32*4)
    return {kind:"rgba",width:32,height:24,hotX:8,hotY:12,pixels:bytes.toString("base64")}
  }
  const send=(shape,position=null,epoch=session.seq)=>session.owner.event("cursor",{epoch,shape,position})
  const rect=await box(".picture")
  const scale=rect.width/session.size.width
  const client=(x,y)=>[rect.left+x*scale,rect.top+y*scale]
  const local=client(240,160), remote=client(420,220)
  await move(...local)
  await wait(()=>state.inputs.some(m=>m.type==="mouse"),"pointer input")
  const inputs=state.inputs.length
  send(shape())
  await check(true,true)
  const overlay=await box(".remote-cursor")
  assert.ok(Math.abs(overlay.x+8*scale-local[0])<2 && Math.abs(overlay.y+12*scale-local[1])<2)
  assert.ok(Math.abs(overlay.width-32*scale)<0.1 && Math.abs(overlay.height-24*scale)<0.1)
  const first=await shot("cursor-local")
  assert.equal(pixel(first,...local),0xff0088)
  assert.equal(pixel(first,overlay.x+overlay.width/2,overlay.y+1),0x0c5688)
  assert.ok(await evaluate(`document.elementFromPoint(${local}).classList.contains("picture")`))
  send(shape("00ff00ff"),{x:420,y:220})
  await wait(()=>evaluate(`(()=>{
    const canvas=document.querySelector(".remote-cursor canvas,canvas.remote-cursor")
    const rgba=canvas?.getContext("2d")?.getImageData(8,12,1,1).data
    const box=canvas?.getBoundingClientRect()
    return rgba?.[0]===0 && rgba[1]===255 && rgba[2]===0 && !!box &&
      Math.abs(box.x+8*${scale}-${remote[0]})<2 && Math.abs(box.y+12*${scale}-${remote[1]})<2
  })()`),"server hint positions only the cursor layer")
  const second=await shot("cursor-hint")
  assert.equal(pixel(second,...remote),0x00ff00)
  assert.equal(pixel(second,...local),0x0c5688)
  send(shape(),null)
  const third=await shot("cursor-null")
  assert.equal(pixel(third,...local),0xff0088)
  assert.equal(pixel(third,...remote),0x0c5688)
  send({kind:"hidden"})
  await check(true,false)
  send({kind:"default"})
  await check(false,false)
  send(shape())
  await check(true,true)
  send({kind:"hidden"},null,session.seq+1)
  await sleep(120)
  assert.deepEqual(await status(),[true,true])
  send({...shape(),pixels:"broken"})
  await check(false,false)
  assert.equal(state.inputs.length,inputs)
  assert.equal(state.acks.length,1)
  assert.equal(session.seq,1)
  console.log("Stationary desktop, local hot spot, server hint, transparency, null, hidden, default and malformed PASS")
  send(shape())
  await check(true,true)
  await move(...remote)
  assert.equal(pixel(await shot("cursor-moved"),...remote),0xff0088)
  await evaluate("window.dispatchEvent(new Event('blur'))")
  await check(false,false)
  await move(local[0]+1,local[1])
  await check(true,true)
  await diagnostics()
  await move(...local)
  await check(false,false)
  await click(".rdp-view aside .dismiss")
  await size(740,780)
  const fit=await box(".picture"), viewport=await box(".viewport")
  assert.ok(fit.top-viewport.top>20)
  await move(fit.left+60,fit.top+1)
  await check(true,true)
  const edge=await shot("cursor-edge")
  assert.equal(pixel(edge,fit.left+60,fit.top+2),0xff0088)
  assert.equal(pixel(edge,fit.left+60,fit.top-2),0x08090b)
  await move(fit.left+60,fit.top-3)
  await check(false,false)
  await bar(en?"Actual size":"原尺寸")
  await move(viewport.left+120,viewport.top+100)
  await check(true,true)
  await evaluate("document.querySelector('.viewport').scrollTo(220,60)")
  await sleep(150)
  const scrolled=await box(".remote-cursor")
  assert.ok(Math.abs(scrolled.x+8-viewport.left-120)<2)
  assert.ok(Math.abs(scrolled.y+12-viewport.top-100)<2)
  assert.ok((await box(".picture")).left<viewport.left-200)
  assert.equal(state.acks.length,1)
  assert.equal(session.seq,1)
  console.log("Blur, panel, clipped edge, black bars and original-size scroll PASS")
  await size(1280,850)
  await bar(en?"Move to window":"移到独立窗口")
  await wait(()=>state.owners.includes(2),"handover",15000)
  await check(false,false)
  const guest=(await call("Target.getTargets")).targetInfos.find(t=>t.url.includes("kind=rdp"))
  await select((await call("Target.attachToTarget",{targetId:guest.targetId,flatten:true})).sessionId)
  await visible(".rdp-view .bar .status",en?"Connected":"已连接")
  const guestBox=await box(".picture")
  await move(guestBox.left+40,guestBox.top+40)
  await check(false,false)
  send(shape())
  await check(true,true)
  await bar(en?"Return to tab":"收回到标签页")
  await wait(()=>state.owners.includes(3),"reclaim",15000)
  await select(home)
  await renderer(state.backend)
  const back=await box(".viewport")
  await move(back.left+110,back.top+160)
  await check(false,false)
  send(shape())
  await check(true,true)
  send({kind:"hidden"},null,1)
  await sleep(150)
  assert.deepEqual(await status(),[true,true])
  assert.deepEqual(state.acks.map(a=>a[3]),["active","preview","preview"])
  report()
  if(state.backend==="WebGPU"){
    // Exercise the product's context-loss hooks, first rebuilding in place,
    // then falling back. Only the loss event may request a new desktop.
    for(const backend of ["WebGPU","WebGL2","WebGL2","Canvas 2D"]){
      const before=session.seq
      await evaluate(`document.querySelector(".picture canvas:first-child").dispatchEvent(new Event("contextlost"))`)
      await wait(()=>state.acks.length===before+1,"rebuilt desktop ACK",15000)
      await renderer(backend)
      await check(false,false)
      send(shape(),null,before)
      await sleep(100)
      assert.deepEqual(await status(),[false,false])
      send(shape())
      await check(true,true)
      assert.equal(session.seq,before+1)
      assert.equal(state.acks.length,before+1)
      console.log("Restored cursor after context loss",backend,session.seq)
    }
  }
  session.owner.event("closed",{})
  await check(false,false)
  console.log("Ownership, old epoch and disconnect PASS")
}
