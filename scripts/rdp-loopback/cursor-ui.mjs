// Only CDP observations, no script injection into the product socket.
import assert from "node:assert/strict"
import {createHash} from "node:crypto"
import {parseFrame} from "../../src/utils/rdpFrame.ts"

export const trace=[]
export function observe(msg){
  const sent=msg.method==="Network.webSocketFrameSent"
  if(!sent && msg.method!=="Network.webSocketFrameReceived") return
  const source={session:msg.sessionId,socket:msg.params.requestId,sent}
  const {opcode,payloadData}=msg.params.response
  if(opcode===2 && !sent){
    const data=Uint8Array.from(Buffer.from(payloadData,"base64")).buffer
    trace.push({...source,type:"frame",data})
  }
  if(opcode!==1 || !payloadData.startsWith("{")) return
  const {type,version,generation,payload}=JSON.parse(payloadData)
  if(type==="cursor") trace.push({...source,type,version,generation,payload})
  if(sent && type==="mouse" && payload?.flags===0x800)
    trace.push({...source,type,generation,x:payload.x,y:payload.y})
  if(sent && ["ack","refresh","attach"].includes(type)) trace.push({...source,type,generation,seq:payload?.seq})
  if(!sent && type==="ready" && payload?.preview) trace.push({...source,type:"preview",generation})
  if(!sent && type==="ownership") trace.push({...source,type,generation,active:payload.active})
}

function wire(){
  let pending=0,frames=0,acks=0,attaches=0
  let cursor={epoch:0,seq:0,synced:false}
  const updates=[]
  for(const event of trace){
    if(event.type==="attach") attaches++
    if(event.type==="refresh") assert.fail("unexpected refresh")
    if(event.type==="frame"){
      assert.equal(pending,0)
      const batch=parseFrame(event.data,256,240,cursor)
      assert.ok(batch && batch.full===(frames===0))
      cursor={epoch:batch.epoch,seq:batch.seq,synced:true}
      pending=batch.seq
      frames++
    }
    if(event.type==="ack"){
      assert.ok(pending && pending===event.seq)
      pending=0
      acks++
    }
    if(event.type==="cursor"){
      assert.ok(acks>0 && !event.sent && event.version===1 && event.generation===1)
      assert.equal(event.payload.epoch,cursor.epoch)
      updates.push(event.payload)
    }
  }
  assert.equal(attaches,1)
  return {frames,acks,updates,epoch:cursor.epoch}
}

export function rgba(){
  const pixels=Buffer.alloc(16*16*4)
  for(let y=1;y<15;y++) for(let x=1;x<15;x++){
    pixels.set([x===3 && y===5?255:96,32+x,128+y,y===14?128:255],4*(16*y+x))
  }
  console.log("RGBA8 sha256",createHash("sha256").update(pixels).digest("hex"))
  return {kind:"rgba",width:16,height:16,hotX:3,hotY:5,pixels:pixels.toString("base64")}
}

export async function desktop({peer,wait,shot,evaluate,call,state,sleep,bar,en,stage,observed,x,y}){
  const local={x:51,y:62},hint={x:171,y:93}
  const image=rgba()
  await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:x+local.x+.5,y:y+local.y+.5})
  await sleep(350)
  const baseline=wire()
  assert.ok(baseline.frames===baseline.acks && baseline.acks>0)
  const epoch=baseline.epoch
  for(const update of baseline.updates) assert.deepEqual(update,{epoch,shape:{kind:"default"},position:null})
  console.log("Desktop frames and ACKs",baseline.frames,baseline.acks)
  let index=baseline.updates.length
  for(const [name,shape,position] of [
    ["new",image,null],["position",image,hint],["hidden",{kind:"hidden"},hint],
    ["default",{kind:"default"},hint],["cached",image,hint],
  ]){
    stage("cursor-"+name)
    peer.trigger(name)
    await observed("cursor-"+name)
    await wait(()=>wire().updates.length>index,"cursor "+name,12000)
    assert.deepEqual(wire().updates[index++],{epoch,shape,position})
    const visible=shape.kind==="rgba"
    await wait(()=>evaluate(`(()=>{
      const p=document.querySelector(".picture"), c=p.querySelector(".remote-cursor")
      return (getComputedStyle(p).cursor==="none")===${shape.kind!=="default"} &&
        !!c?.getClientRects().length===${visible}
    })()`),"Vue "+name)
    const screen=await shot("cursor-"+name)
    const hot=position??local
    composite(screen,x,y,hot,visible,name)
    console.log("Verified",name,shape.kind,position,"61440 pixels")
  }
  await sleep(350)
  stage("disconnect")
  state.confirm=true
  await bar(en?"Disconnect":"断开")
  await wait(()=>state.closed===1,"disconnect")
  await observed("EXIT")
  assert.equal((await peer.done)[0],0)
  assert.ok(!peer.events.has("FAILED"))
  assert.equal(state.streams,1)
  assert.equal(state.certs.length,1)
  assert.equal(state.decisions.length,1)
  const final=wire()
  assert.equal(final.updates.length,index)
  assert.equal(final.frames,baseline.frames)
  assert.equal(final.acks,baseline.acks)
  console.log("PASS real cursor WSS + Vue, single login, cursor-only frames/ACKs 0/0")
}

export function composite(screen,x,y,hot,visible,name){
  // Compare the entire composed desktop. Only alpha rounding may differ
  // by one channel value on the translucent row.
  for(let j=0;j<240;j++) for(let i=0;i<256;i++){
    const offset=4*((Math.round(y)+j)*screen.width+Math.round(x)+i)
    const u=i-hot.x+3,v=j-hot.y+5
    const bg=[i<128?52:194,122,81]
    const inside=visible && u>=1 && u<15 && v>=1 && v<15
    const fg=inside?[u===3 && v===5?255:96,32+u,128+v]:bg
    const alpha=inside && v===14?128:255
    for(let k=0;k<3;k++){
      const expected=Math.round((fg[k]*alpha+bg[k]*(255-alpha))/255)
      assert.ok(Math.abs(screen.data[offset+k]-expected)<=(alpha===255?0:1),"composite "+name+" "+i+","+j)
    }
  }
}
