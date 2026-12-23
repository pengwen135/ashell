import {spawn} from "node:child_process"
import {once} from "node:events"
import {join} from "node:path"
import {setTimeout as sleep} from "node:timers/promises"

const vector="中文\n再一行😀"
const replacement="新文\n再一行😀"
const maxPacket=(1<<20)+1

export function textPublishSetup(scratch,provider){
  const {SystemRoot,WINDIR}=process.env
  return {
    env:{SystemRoot,WINDIR,TEMP:scratch,TMP:scratch,ASHELL_RDP_SCRATCH:scratch,
      ASHELL_RDP_DISABLE_AVC:"1",ASHELL_RDP_CLIPBOARD_STAMP:"1",OPENSSL_MODULES:provider},
    // The marker is available for outbound-only text. Keep the Helper's
    // Windows clipboard sequence observer disabled by denying inbound text.
    clipboard:{textClipboard:true,textToRemote:true,textFromRemote:false,fileClipboard:false},
  }
}

export function requireTextPublishReady(payload){
  if(payload.textPasteV1!=="ashell-cliprdr-paste-v1")
    throw Error("Helper did not negotiate textPasteV1")
  if(payload.textClipboardSyncV1!=="ashell-cliprdr-sync-v1-stamped")
    throw Error("Helper did not negotiate stamped textClipboardSyncV1")
}

// Arm an expected receipt at the point where it becomes legal. Never record
// unexpected payloads, and fail even if a duplicate arrives during shutdown.
export function publicationReceipts(log){
  let pending
  let count=0
  return {
    expect(id,ok){
      if(pending) throw Error("Previous publication receipt still pending")
      pending={id,ok}
    },
    accept(payload){
      if(!payload || Object.keys(payload).length!==2 || !Object.hasOwn(payload,"id") ||
         !Object.hasOwn(payload,"ok") || !Number.isInteger(payload.id) ||
         payload.id<1 || payload.id>0xffffffff || typeof payload.ok!=="boolean")
        throw Error("Invalid textPublished envelope")
      if(!pending || pending.id!==payload.id || pending.ok!==payload.ok)
        throw Error(`Unexpected textPublished id=${payload.id} ok=${payload.ok}`)
      pending=undefined
      count++
      log(`textPublished id=${payload.id} ok=${payload.ok}`)
    },
    get count(){return count},
  }
}

export async function readHelperPackets(stream,onMessage,onFrame){
  let buffered=Buffer.alloc(0)
  for await(const chunk of stream){
    buffered=Buffer.concat([buffered,chunk])
    while(buffered.length>=5){
      const length=buffered.readUInt32LE()
      const kind=buffered[4]
      if(length<3 || length>maxPacket || (kind!==1 && kind!==2))
        throw Error("Invalid Helper packet header")
      if(buffered.length<length+4) break
      const body=buffered.subarray(5,length+4)
      buffered=buffered.subarray(length+4)
      if(kind===2){
        if(body.length<24 || body.readUInt32LE()!==1 || !body.readUInt32LE(8))
          throw Error("Invalid Helper frame header")
        onFrame(body.readUInt32LE(8))
        continue
      }
      let event
      try{event=JSON.parse(new TextDecoder("utf-8",{fatal:true}).decode(body))}
      catch{throw Error("Invalid Helper JSON packet")}
      if(typeof event?.type!=="string" || !event.payload || typeof event.payload!=="object" ||
         Array.isArray(event.payload)) throw Error("Invalid Helper event envelope")
      onMessage(event.type,event.payload)
    }
  }
  if(buffered.length) throw Error("Truncated Helper packet")
}

export async function runTextPublish(peer,scratch,provider){
  const {env,clipboard}=textPublishSetup(scratch,provider)
  const child=spawn(peer.helper,[],{cwd:scratch,windowsHide:true,stdio:["pipe","pipe","ignore"],env})
  const done=once(child,"close")
  let failure, disconnected=false, closed=false, ready=false, clip=false, frame=false
  let peerExited=false
  const receipts=publicationReceipts(console.log)
  const peerOrder=[]
  const fail=error=>{failure??=error}
  child.stdin.on("error",()=>fail(Error("Helper IPC write failed")))
  done.catch(()=>fail(Error("Helper could not start")))
  peer.done.then(()=>{peerExited=true},()=>fail(Error("Peer process failed")))

  function send(type,payload={}){
    const body=Buffer.from(JSON.stringify({type,payload}))
    const header=Buffer.alloc(5)
    header.writeUInt32LE(body.length+1)
    header[4]=1
    child.stdin.write(Buffer.concat([header,body]))
  }
  const reader=readHelperPackets(child.stdout,(type,payload)=>{
    switch(type){
      case "certificate":
        if(payload.host!=="127.0.0.1" || payload.port!==peer.port ||
           payload.fingerprint!==peer.cert.fingerprint256.replaceAll(":",""))
          throw Error("Unexpected loopback certificate")
        send("certificateDecision",{accept:true,remember:false})
        break
      case "ready":
        requireTextPublishReady(payload)
        ready=true
        break
      case "capabilities":
        clip=payload.textClipboard===true && payload.textClipboardState==="allowed"
        break
      case "textPublished": receipts.accept(payload); break
      case "textPasteReady":
      case "textPasteResult": throw Error("Unexpected legacy paste event")
      case "clipboardOffer":
      case "clipboard": throw Error("Unexpected remote clipboard announcement")
      case "error": {
        const code=typeof payload.code==="string" && /^RDP_[A-Z0-9_]{1,60}$/.test(payload.code)?payload.code:"unknown"
        throw Error(`Helper error ${code}`)
      }
      case "closed":
        if(!disconnected) throw Error("Helper closed before disconnect")
        closed=true
        break
    }
  },seq=>{
    if(!disconnected) send("ack",{seq})
    frame=true
  }).then(()=>{
    if(!closed) fail(Error("Helper IPC ended before closed"))
  },fail)

  function check(){
    if(failure) throw failure
    const stage=["FORMAT_FAILED","RECEIPT_FAILED","REQUEST_FAILED","VECTOR_FAILED"].find(tag=>peer.events.has(tag))
    if(stage) throw Error(`Peer ${stage}`)
    if(peer.events.has("FAILED") || (peerExited && !disconnected)) throw Error("Peer failed during publication")
    if(peer.pasteEvents.some(row=>/^(CTRL|V)_/.test(row))) throw Error("Publication injected Ctrl or V")
    if(peer.pasteEvents.some((row,index)=>row!==peerOrder[index])) throw Error("Unexpected peer publication order")
  }
  async function wait(until,label,timeout=5000){
    const deadline=performance.now()+timeout
    for(;;){
      check()
      if(until()) return
      if(performance.now()>=deadline) throw Error(`Timed out waiting for ${label}`)
      await sleep(10)
    }
  }
  async function seen(tag){
    await wait(()=>peer.pasteEvents.length===peerOrder.length,tag)
    console.log(tag)
  }
  async function offer(id,text){
    const tag=`OFFER ${id}`
    peerOrder.push(tag)
    send("textPublish",{id,text})
    await seen(tag)
    await holdAck()
  }
  async function release(id,ok,count){
    const tag=`RECEIPT_${ok?"OK":"FAIL"} ${id}`
    peerOrder.push(tag)
    receipts.expect(id,ok)
    peer.allowReceipt(id)
    await seen(tag)
    await wait(()=>receipts.count===count,`textPublished ${id}`)
  }
  async function readText(id){
    const tag=`VECTOR_OK ${id}`
    peerOrder.push(tag)
    peer.requestPublishedText(id)
    await seen(tag)
  }
  async function holdAck(){
    // The peer cannot send this offer's ACK until released. The delay is
    // deliberately shorter than the Helper's two-second publish deadline.
    await sleep(175)
    check()
  }
  async function canary(label){
    peerOrder.push("KEY_DOWN","KEY_UP")
    for(const down of [true,false]) send("key",{scanCode:30,extended:false,down})
    await seen(label)
  }

  try{
    if(!Number.isInteger(peer.port) || peer.port<1 || peer.port>65535) throw Error("Invalid loopback port")
    await peer.login((_,password)=>send("connect",{host:"127.0.0.1",port:peer.port,
      username:"fixture",domain:"LOOP",password,width:256,height:240,
      ...clipboard}))
    await wait(()=>ready && clip && frame && ["NLA","PAINT","CLIP_READY"].every(tag=>peer.events.has(tag)),
      "Helper ready, first frame and CLIPRDR",12000)
    await canary("keyboard canary before publication")

    await offer(1,vector)
    await release(1,true,1)
    await readText(1)
    await offer(2,vector)
    await release(2,false,2)
    await offer(3,vector)

    // Supersede offer 3 while the peer still holds its anonymous ACK.
    receipts.expect(3,false)
    send("textPublish",{id:4,text:replacement})
    await wait(()=>receipts.count===3,"superseded textPublished 3",1000)
    // The next offer may arrive immediately after the old ACK. Permit its
    // wire announcement, but keep the receipt for request 4 disarmed.
    peerOrder.push("RECEIPT_OK 3","OFFER 4")
    peer.allowReceipt(3)
    await seen("late ACK 3 followed by OFFER 4")
    await holdAck()
    await release(4,true,4)
    await readText(4)
    // Let the peer consume the later keyboard packet before disconnecting.
    await canary("keyboard canary after publication")

    disconnected=true
    send("disconnect")
    await wait(()=>closed && peer.events.has("EXIT") && peerExited && child.exitCode!==null,"clean disconnect")
    const [[helperCode],[peerCode]]=await Promise.all([done,peer.done,reader])
    check()
    if(helperCode!==0 || peerCode!==0) throw Error("Nonzero loopback process exit")
    console.log("CLIPRDR text publication verified with zero Ctrl/V transitions")
  }finally{
    if(child.exitCode===null && child.signalCode===null) child.kill()
    await Promise.allSettled([done,reader])
  }
}
