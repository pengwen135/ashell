// Loopback-only synthetic HTTP + WebSocket peer for test-rdp-ui.mjs.
// No helper, native sessions or real credentials.
import assert from "node:assert/strict"
import { createHash, randomUUID } from "node:crypto"
import { setTimeout as sleep } from "node:timers/promises"
import { matchesHost, pasteFixture, textLimit } from "./test-rdp-ui-contract.mjs"

function upgrade(req, socket, head, receive) {
  const accept = createHash("sha1").update(req.headers["sec-websocket-key"] +
    "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64")
  socket.write(["HTTP/1.1 101 Switching Protocols","Connection: Upgrade","Upgrade: websocket",
    "Sec-WebSocket-Accept: "+accept,"",""].join("\r\n"))
  let data=Buffer.alloc(0)
  let fragments=[], bytes=0
  const limit=6*textLimit+4096
  socket.on("error",()=>socket.destroy())
  function read(chunk){
    data=Buffer.concat([data,chunk])
    while(data.length>=2){
      if(data[0]===136) return socket.end(Buffer.from([136,0]))
      const fin=!!(data[0]&128), opcode=data[0]&15
      if((data[0]&112) || !(data[1]&128) || opcode!==(fragments.length?0:1)) return socket.destroy()
      const size=data[1]&127
      const offset=size===127?10:size===126?4:2
      if(data.length<offset+4) return
      if(offset===10 && data.readUInt32BE(2)!==0) return socket.destroy()
      const length=offset===10?data.readUInt32BE(6):offset===4?data.readUInt16BE(2):size
      if(bytes+length>limit || fragments.length>=128) return socket.destroy()
      if(data.length<offset+4+length) return
      const payload=data.subarray(offset+4,offset+4+length)
      for(let i=0;i<length;i++) payload[i]^=data[offset+i%4]
      data=data.subarray(offset+4+length)
      fragments.push(payload)
      bytes+=length
      if(fin){
        receive(Buffer.concat(fragments,bytes))
        fragments=[]
        bytes=0
      }
    }
  }
  socket.on("data",read)
  if(head.length) queueMicrotask(()=>read(head))
  return value=>{
    const binary=Buffer.isBuffer(value)
    const body=binary?value:Buffer.from(JSON.stringify(value))
    const head=Buffer.alloc(body.length<126?2:body.length<=65535?4:10)
    head[0]=binary?130:129
    head[1]=head.length===2?body.length:head.length===4?126:127
    if(head.length===4) head.writeUInt16BE(body.length,2)
    if(head.length===10) head.writeUInt32BE(body.length,6)
    socket.write(Buffer.concat([head,body]))
  }
}

export function fixture(server,archive,{input:inputScenario,shortcuts,old,legacyPaste}={}){
  const state={hosts:[],errors:[],sessions:[],acks:[],inputs:[],owners:[],tasks:[],access:[],creates:[],shares:[],
    hostReads:0,rejectedHosts:0,pastes:[],commits:[],pasteCancels:[],remotePastes:0,wasm:0}
  const tickets=new Map()
  const sockets=new Set()
  function issue(session,viewId){
    const ticket=randomUUID().replaceAll("-","")
    tickets.set(ticket,{session,viewId})
    return {ticket,expiresIn:15,generation:session.generation}
  }
  function frame(s,target){
    const {width,height}=s.size
    const seq=++s.seq
    const pixels=Buffer.alloc(48+width*height*4)
    ;[1,seq,seq,0,1,1,0,0,width,height,0,width*height*4].forEach((n,i)=>pixels.writeUInt32LE(n,4*i))
    for(let y=0;y<height;y++) {
      const row=48+y*width*4
      pixels.fill(y<height/2?"0c5688ff":"094364ff",row,row+width*2,"hex")
      pixels.fill(y<height/2?"29b19bff":"eaa23eff",row+width*2,row+width*4,"hex")
    }
    target.seq=seq
    target.write(pixels)
  }
  function capabilities(target){
    target.event("capabilities",{textClipboard:true,textClipboardState:"allowed",
      fileTransfer:true,fileTransferState:"allowed",dynamicResolution:false,dynamicResolutionState:"unknown"})
  }
  function ready(s,target,preview=false){
    if(preview) s.preview=target
    target.event("ready",{...s.size,...(preview?{preview:true}:{})})
    capabilities(target)
    frame(s,target)
  }
  server.on("upgrade",(req,socket,head)=>{
    if(req.url!=="/api/rdp/stream" || req.headers.origin!=="https://"+req.headers.host) return socket.destroy()
    let s
    sockets.add(socket)
    const peer={write:upgrade(req,socket,head,body=>{
      try {handle(JSON.parse(body.toString("utf8")))} catch {state.errors.push("Unexpected fixture WS message");socket.destroy()}
    })}
    socket.on("close",()=>{
      sockets.delete(socket)
      if(s?.owner===peer) s.paste.reset()
    })
    function handle(msg){
      const {type,viewId,payload}=msg
      if(!s){
        assert.deepEqual(Object.keys(msg).sort(),["ticket","type","viewId"])
        assert.equal(type,"attach")
        const grant=tickets.get(msg.ticket)
        assert.ok(grant && (!grant.viewId || grant.viewId===viewId))
        tickets.delete(msg.ticket)
        s=grant.session
        peer.id=viewId
        peer.event=(type,payload)=>peer.write({version:1,type,sid:s.sid,viewId,generation:s.generation,requestId:randomUUID(),payload})
        if(grant.viewId) ready(s,peer,true)
        else {
          s.home=s.owner=peer
          peer.event("certificate",{host:"rdp.invalid",port:3389,subject:"CN=rdp.invalid",issuer:"Local UI fixture",
            fingerprint:"12:34:56:78:".repeat(7)+"12:34:56:78",changed:true})
        }
        return
      }
      assert.equal(msg.version,1)
      assert.equal(msg.sid,s.sid)
      assert.equal(viewId,peer.id)
      assert.equal(msg.generation,s.generation)
      if(peer===s.preview){
        assert.equal(type,"ack")
        assert.equal(payload.seq,peer.seq)
        state.acks.push([s.sid,s.generation,peer.seq,"preview"])
        const old=s.owner
        s.paste.reset()
        s.owner=peer
        s.preview=null
        s.generation++
        s.controlToken=randomUUID()
        old.event("ownership",{active:false})
        const {drive,textClipboard,textToRemote,textFromRemote}=s.sharing
        peer.event("ownership",{active:true,controlToken:s.controlToken,drive,textClipboard,textToRemote,textFromRemote})
        capabilities(peer)
        state.owners.push(s.generation)
        return
      }
      if(type==="reclaim"){assert.ok(peer===s.home && peer!==s.owner);return ready(s,s.home,true)}
      assert.ok(peer===s.owner)
      if(type==="certificateDecision"){
        assert.deepEqual(payload,{accept:true,remember:false})
        return ready(s,peer)
      }
      if(type==="return"){assert.ok(peer!==s.home);return ready(s,s.home,true)}
      if(type==="refresh"){capabilities(peer);return frame(s,peer)}
      if(type==="ack") {state.acks.push([s.sid,s.generation,payload.seq,"active"]);return}
      const reportPaste=event=>{
        if(!event) return
        if(event.type==="textPasteResult" && event.payload.ok) state.remotePastes++
        peer.event(event.type,event.payload)
      }
      if(type==="textPaste"){
        assert.ok(shortcuts && !old && !legacyPaste && s.sharing.textToRemote && payload.confirm===true)
        const {id,text}=payload
        assert.ok(text===state.expectedPaste,"unexpected clipboard vector")
        state.expectedPaste=undefined
        const accepted=s.paste.begin(payload,peer,s.generation)
        state.pastes.push({id,bytes:typeof text==="string"?Buffer.byteLength(text):0,accepted})
        assert.ok(accepted,"invalid confirmed paste request")
        s.receipt=ok=>{
          reportPaste(s.paste.receipt(id,ok,s.owner,s.generation,s.sharing.textToRemote))
        }
        return
      }
      if(type==="textPasteCommit" || type==="textPasteCancel"){
        assert.ok(shortcuts && !old && !legacyPaste)
        assert.deepEqual(Object.keys(payload),["id"])
        const event=type==="textPasteCommit"
          ? s.paste.commit(payload,peer,s.generation,s.sharing.textToRemote)
          : s.paste.cancel(payload,peer,s.generation)
        assert.ok(event,"unexpected paste commit or cancellation")
        ;(type==="textPasteCommit"?state.commits:state.pasteCancels).push(payload.id)
        reportPaste(event)
        return
      }
      if(type==="clipboard") assert.ok(s.sharing.textToRemote)
      state.inputs.push({generation:s.generation,type,payload})
    }
  })
  async function api(req,res,path){
    const parts=[]
    for await(const part of req) parts.push(part)
    const data=Buffer.concat(parts)
    const input=data.length && req.method==="POST"?JSON.parse(data):{}
    function reply(value,status=200,message=""){
      res.writeHead(status,{"content-type":"application/json","cache-control":"no-store"})
      res.end(JSON.stringify({code:status===200?0:status,message,data:value}))
    }
    if(path==="/api/auth/login") return reply({token:"local-fixture"})
    if(path==="/api/hosts" && req.method==="POST"){
      assert.equal(input.protocol,"rdp")
      assert.equal(input.port,"3389")
      assert.equal(input.username,"alice")
      assert.deepEqual(input.rdp_profile,{domain:"LAB",width:1280,height:720,scale:"fit",dynamic_resolution:true})
      const {password,...saved}=input
      state.hosts.push({...saved,id:1,has_password:!!password})
      return reply(state.hosts[0])
    }
    if(path==="/api/hosts") return reply(state.hosts)
    if(path==="/api/hosts/1"){state.hostReads++;return reply(state.hosts[0])}
    if(path==="/api/ai-engines") return reply({engines:[]})
    if(!path.startsWith("/api/rdp/")) return reply([])
    if(path==="/api/rdp/capabilities") return reply({available:true,handover:true,renderers:["canvas2d"],
      textClipboard:true,clipboardDirections:true,fileTransfer:true,directoryDownload:true,
      ...(shortcuts && !old?{hostIdentityCheck:true,textPasteV1:true}:{}),
      ...(shortcuts && !old && !legacyPaste?{textPasteConfirmV1:true}:{})})
    if(path==="/api/rdp/sessions" && req.method==="POST"){
      assert.equal(input.hostId,1)
      state.beforeCreate?.()
      if(shortcuts && !old && !matchesHost(state.hosts[0],input.expectedHost)){
        state.rejectedHosts++
        return reply(null,409,"RDP_HOST_CHANGED")
      }
      if(!shortcuts || old) assert.ok(!Object.hasOwn(input,"expectedHost"))
      assert.equal(input.password,state.hosts[0].has_password?undefined:"fixture")
      if(inputScenario && !state.creates.length) assert.deepEqual(input.sharing,
        {drive:true,textClipboard:true,textToRemote:true,textFromRemote:false,fileClipboard:false})
      const {expectedHost,password,...summary}=input
      state.creates.push({...summary,suppliedPassword:password!==undefined,identityChecked:expectedHost!==undefined})
      const s={sid:randomUUID(),controlToken:randomUUID(),generation:1,seq:0,
        size:{width:input.width,height:input.height},sharing:input.sharing,paste:pasteFixture()}
      s.end=()=>{s.paste.reset();s.owner?.event("closed",{})}
      state.sessions.push(s)
      return reply({sid:s.sid,controlToken:s.controlToken,ticket:issue(s).ticket})
    }
    const [sid,action,id,content]=path.slice("/api/rdp/sessions/".length).split("/")
    const s=state.sessions.find(s=>s.sid===sid)
    assert.ok(s && req.headers["x-rdp-control"]===s.controlToken,"invalid or stale control header")
    state.access.push([s.generation,action])
    if(!action && req.method==="DELETE"){s.paste.reset();return reply({closed:true,cleanupPending:false})}
    if(action==="sharing"){
      const patch=JSON.parse(data)
      state.shares.push(patch)
      Object.assign(s.sharing,patch)
      return reply({...s.sharing,requiresReconnect:false,disconnected:false})
    }
    if(action==="tickets"){
      assert.equal(input.purpose,"handover")
      assert.equal(input.generation,s.generation)
      return reply(issue(s,input.viewId))
    }
    if(action==="files") return reply([{fileId:"dir",name:"资料",directory:true,size:3,ready:true},
      {fileId:"busy",name:"busy.txt",size:5,ready:false}])
    assert.equal(action,"transfers")
    if(req.method==="DELETE"){
      const task=state.tasks.find(t=>t.transferId===id)
      assert.ok(task && task.status==="queued")
      task.status="canceled"
      return reply(task)
    }
    if(content==="content"){
      const task=state.tasks.find(t=>t.transferId===id)
      assert.ok(task && task.status==="queued")
      if(task.direction==="upload"){
        assert.equal(req.method,"PUT")
        assert.equal(req.headers["content-type"],"application/octet-stream")
        assert.equal(data.toString(),"sample")
        return reply(Object.assign(task,{status:"completed",stage:"placed",bytesDone:data.length}))
      }
      assert.equal(req.method,"GET")
      Object.assign(task,{status:"completed",stage:"sentToBrowser",bytesDone:archive.length})
      res.writeHead(200,{"content-type":"application/octet-stream","content-disposition":"attachment","content-length":archive.length})
      return res.end(archive)
    }
    if(req.method==="POST"){
      if(input.direction==="upload"){
        assert.deepEqual(input,{direction:"upload",name:"上传.txt",relativePath:"上传.txt",size:6})
        const upload={sid,transferId:randomUUID(),direction:"upload",status:"queued",stage:"upload",bytesDone:0,bytesTotal:6}
        state.tasks.push(upload)
        return reply(upload)
      }
      assert.deepEqual(input,{direction:"download",fileId:"dir",confirmSnapshot:true})
      const task={sid,transferId:randomUUID(),direction:"download",status:"running",stage:"snapshot",bytesDone:0,bytesTotal:null}
      state.tasks.push(task)
      await sleep(state.tasks.length===1?1500:350)
      Object.assign(task,{status:"queued",stage:"download",bytesTotal:archive.length})
      return reply(task)
    }
    return reply(state.tasks.filter(t=>t.sid===sid))
  }
  return {state,api,close:()=>{for(const socket of sockets) socket.destroy()}}
}
