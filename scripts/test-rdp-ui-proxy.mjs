import { request } from "node:http"
import { fileURLToPath } from "node:url"
import { execFileSync, spawn } from "node:child_process"
import { once } from "node:events"
import { createHash, randomUUID } from "node:crypto"
import { copyFileSync, readFileSync, existsSync, mkdirSync, writeFileSync, readdirSync } from "node:fs"
import { dirname, join } from "node:path"
import { createInterface } from "node:readline"

export async function connectRouter(server, binary, dir, peer) {
  const helper=peer?.helper
  mkdirSync(dir)
  const exe = join(dir,process.platform==="win32"?"ui-router.exe":"ui-router")
  copyFileSync(binary,exe)
  if(process.platform==="win32") for(const dll of ["conpty.dll","winpty.dll"])
    copyFileSync(join(dirname(binary),dll),join(dir,dll))
  if(peer && !helper) throw Error("Missing real loopback Helper")
  if(process.platform==="win32"){
    const sha=path=>createHash("sha256").update(readFileSync(path)).digest("hex")
    if(helper){
      // The peer builder owns its separate Go runtime. Never re-sign it.
      const meta=JSON.parse(readFileSync(join(dirname(helper),"rdp-manifest.json"),"utf8"))
      const identity=sha(helper)
      if(dirname(helper)===dir || meta.fixture!=="loopback Go/cgo non-SSPI" ||
         identity!==meta.files["ashell-rdp.exe"] || identity===sha(exe))
        throw Error("Unexpected loopback Helper identity")
    }else{
      const stage=fileURLToPath(new URL("./test-rdp-ui-loopback/build.py",import.meta.url))
      execFileSync("python",["-I","-B",stage,"--synthetic",dir,"web",sha(binary)],
        {windowsHide:true,stdio:"inherit",timeout:30000})
    }
  }
  const token = randomUUID()
  const {SystemRoot,WINDIR,PATH} = process.env
  const child = spawn(exe,[],{cwd:dir,windowsHide:true,stdio:["pipe","pipe",peer?"ignore":"inherit"],
    env:{SystemRoot,WINDIR,PATH,TEMP:dir,TMP:dir,TMPDIR:dir,ASHHELL_FORCE_KEY_FILE:"1",
      ...(process.platform==="win32" && {USERPROFILE:dir,HOME:dir,APPDATA:dir,LOCALAPPDATA:dir}),
      ASHELL_RDP_ALLOWED_TARGETS:peer?"127.0.0.1:"+peer.port:"rdp.invalid:3389",
      UI_DATA:dir,ASHELL_RDP_HELPER:helper??exe,ASHELL_RDP_TRUSTED_PROXY:"127.0.0.1"}})
  child.stdin.end(token+"\n")
  const uploadDir=()=>join(readFileSync(join(dir,"drive"),"utf8"),"上传")
  const state = {errors:[],wasm:0,owners:[],certs:[],decisions:[],tasks:new Map(),starts:0,streams:0,
    puts:[],history:[],cancels:[],rotate:enabled=>writeFileSync(join(dir,"rotate"),enabled?"yes":"no"),
    omitDates:()=>writeFileSync(join(dir,"omit-dates"),""),
    channel:n=>writeFileSync(join(dir,"channel-"+n),""),
    certificateCase:name=>writeFileSync(join(dir,"certificate-case"),name),
    events:()=>existsSync(join(dir,"events"))?readFileSync(join(dir,"events"),"utf8"):"",
    uploads:()=>readdirSync(uploadDir()).sort(),
    uploaded:(name="上传.txt")=>readFileSync(join(uploadDir(),name))}
  const sockets = new Set()
  const exited = once(child,"exit")
  const stop = async()=>{
    for(const socket of sockets) socket.destroy()
    if(child.exitCode===null && !child.signalCode) child.kill()
    await exited
  }
  const onExit = ()=>child.kill()
  process.once("exit",onExit)
  let port
  try {
    port = await new Promise((ok,fail)=>{
      const timer=setTimeout(()=>fail(Error("Axum startup timeout")),15000)
      timer.unref()
      exited.then(([code])=>fail(Error("Axum exited "+code)),fail)
      createInterface({input:child.stdout}).on("line",line=>{
        const match=/^UI_PORT (\d+)$/.exec(line)
        if(match){clearTimeout(timer);ok(Number(match[1]))}
      })
    })
  } catch(e){await stop();throw e}
  console.log("Axum listening on 127.0.0.1",port)
  function upstream(req){
    return request({host:"127.0.0.1",port,path:req.url,method:req.method,
      headers:{...req.headers,"x-forwarded-proto":"https","accept-encoding":"identity"}})
  }
  server.on("upgrade",(req,socket,head)=>{
    const dst=upstream(req)
    dst.on("error",()=>socket.destroy())
    dst.on("response",res=>{state.errors.push("Upgrade rejected "+res.statusCode);res.resume();socket.destroy()})
    dst.on("upgrade",(res,peer,tail)=>{
      if(req.url==="/api/rdp/stream"){
        state.login?.upgrade(res.statusCode)
        state.streams++
        state.fileProbe?.stream(state.streams,socket,peer)
        state.detach=()=>socket.destroy()
      }
      for(const s of [socket,peer]){
        sockets.add(s)
        s.on("error",()=>s.destroy())
        s.on("close",()=>{sockets.delete(s);socket.destroy();peer.destroy()})
      }
      socket.write("HTTP/1.1 101 "+res.statusMessage+"\r\n")
      for(let i=0;i<res.rawHeaders.length;i+=2)
        socket.write(res.rawHeaders[i]+": "+res.rawHeaders[i+1]+"\r\n")
      socket.write("\r\n")
      if(tail.length) socket.write(tail)
      if(head.length) peer.write(head)
      peer.pipe(socket).pipe(peer)
    })
    if(state.fileProbe && req.url==="/api/rdp/stream" && state.streams===1){
      state.fileProbe.deferUpgrade(()=>dst.end())
      return
    }
    dst.end()
  })
  async function api(req,res,path){
    const dst=upstream(req)
    const phase=state.login?.request(req.method,path)
    const transfer=path.includes("/transfers")
    const generation=state.owners.at(-1)??1
    const put=transfer && req.method==="PUT" && path.endsWith("/content")
    const gate=put && state.nextUpload
    if(put){
      const id=path.split("/").at(-2)
      state.puts.push(id)
      if(gate){
        state.nextUpload=undefined
        gate.id=id
        if(Number(req.headers["content-length"])!==gate.size) throw Error("Unexpected PUT size")
      }
    }
    if(transfer && req.method==="DELETE") state.cancels.push({generation,id:path.split("/").at(-1)})
    dst.on("error",err=>{phase?.fail();res.destroy(err)})
    res.on("close",()=>{if(!res.writableFinished) dst.destroy()})
    dst.on("response",reply=>{
      if(phase){
        const body=[]
        reply.on("data",chunk=>body.push(chunk))
        reply.once("error",()=>phase.fail())
        reply.once("end",()=>phase.finish(reply.statusCode,Buffer.concat(body)))
      }
      if(gate){
        gate.status=reply.statusCode
        gate.resume?.()
      }
      const canceled=reply.statusCode===409 && gate?.cancel &&
        state.cancels.some(c=>c.id===gate.id && c.generation>generation)
      const publication=put && state.publications
      const conflict=publication && reply.statusCode===409 && state.expectConflict
      if(conflict) state.expectConflict=false
      if(reply.statusCode>=400 && !canceled && !conflict){
        const reason=[req.method,path.replace(/sessions\/.*/,"sessions/…"),reply.statusCode].join(" ")
        if(path.startsWith("/api/rdp/")) state.errors.push(reason)
        else console.warn(reason)
      }
      const disconnect=req.method==="DELETE" && /^\/api\/rdp\/sessions\/[^/]+$/.test(path)
      const chunks=[]
      if(disconnect || publication || (transfer && !path.endsWith("/content"))) {
        reply.on("data",chunk=>chunks.push(chunk))
        reply.on("end",()=>{
          try{
            const {data,message,code}=JSON.parse(Buffer.concat(chunks))
            if(disconnect){
              if(reply.statusCode===200 && code===0 && data?.closed===true) state.closed=(state.closed||0)+1
              else state.errors.push("Session DELETE did not confirm closure")
              return
            }
            if(publication){
              if(conflict && !message?.includes("RDP_FILE_NAME_CONFLICT")) state.errors.push("Unexpected conflict")
              publication.set(path.split("/").at(-2),{status:reply.statusCode,data})
              return
            }
            if(req.method==="GET" && Array.isArray(data)) state.history.push({generation,data})
            for(const task of [data].flat()) if(task?.transferId) state.tasks.set(task.transferId,task)
          }catch{state.errors.push("Invalid Axum transfer or close response")}
        })
      }
      const forward=()=>{res.writeHead(reply.statusCode,reply.headers);reply.pipe(res)}
      // Hold the first real snapshot response until the user cancels. No
      // fabricated status or content, even when the small ZIP is already ready.
      if(transfer && req.method==="POST" && ++state.starts===1 && !helper && !state.publications){
        reply.pause()
        state.release=forward
      } else if(transfer && req.method==="GET" && path.endsWith("/content") && state.pauseDownload){
        reply.pause()
        state.pauseDownload=false
        state.continueDownload=forward
      } else forward()
    })
    if(!gate) return void req.pipe(dst)
    // Keep a single genuine PUT open. The browser may already have handed all
    // bytes to TLS, so only a new owner's Rust task list can prove progress.
    let sent=0
    const stops=gate.stops?.slice() ?? [Math.floor(gate.size/4),Math.floor(gate.size/2)]
    if(!Number.isSafeInteger(gate.size) || stops.some((n,i)=>!Number.isSafeInteger(n) ||
      n<=(stops[i-1]??0) || n>=gate.size)) throw Error("Invalid PUT boundaries")
    for await(const chunk of req){
      let offset=0
      while(offset<chunk.length && !gate.status){
        const n=Math.min(chunk.length-offset,(stops[0]??Infinity)-sent)
        const writable=dst.write(chunk.subarray(offset,offset+n))
        sent+=n
        offset+=n
        if(!writable) await once(dst,"drain")
        if(sent===stops[0]){
          stops.shift()
          if(!gate.released && !gate.status) await new Promise(resolve=>{gate.resume=resolve;gate.paused=sent})
          gate.paused=0
        }
      }
    }
    if(!gate.status) dst.end()
  }
  return {state,api,token,close:async()=>{await stop();process.off("exit",onExit)}}
}
