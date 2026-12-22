import {spawn} from "node:child_process"
import {createHash} from "node:crypto"
import {once} from "node:events"
import {setTimeout as delay} from "node:timers/promises"
import {lstatSync,realpathSync,mkdtempSync,readFileSync,readdirSync,rmSync,writeFileSync,mkdirSync,existsSync} from "node:fs"
import {basename,dirname,join,resolve} from "node:path"
import {fileURLToPath} from "node:url"
import {createInterface} from "node:readline"
import assert from "node:assert/strict"
import {buildPeers,startPeer} from "./peer.mjs"
import {verify} from "./verify.mjs"

const work=resolve(process.env.RDP_TAURI_TMP)
assert.equal(readFileSync(join(work,"probe-root"),"utf8"),resolve(fileURLToPath(new URL("../..",import.meta.url))))
assert.match(basename(work),/^rdp-tauri-[a-zA-Z0-9-]+$/)
const physicalWork=realpathSync.native(work)
const exe=join(work,"target/debug/rdp-probe.exe")
const cycle=process.env.PROBE_NATIVE_CYCLE==="1"
if(cycle){
  const {runCycle}=await import("./feature-cycle.mjs")
  await runCycle(work,probe)
}else await probe()

// WebView2 can keep handles open after the host and both peers have closed.
// Retry only the directory allocated by this invocation, never an old trace.
function checkTree(path){
  for(const entry of readdirSync(path,{withFileTypes:true})){
    assert.ok(entry.isFile() || entry.isDirectory(),"unexpected link in session")
    if(entry.isDirectory()) checkTree(join(path,entry.name))
  }
}

async function cleanSession(dir,created){
  assert.equal(dirname(dir),work)
  assert.match(basename(dir),/^session-[A-Za-z0-9]{6}$/)
  const deadline=performance.now()+45000
  let waiting=false
  for(;;){
    try{
      const current=lstatSync(dir,{bigint:true})
      assert.ok(current.isDirectory() && current.dev===created.dev && current.ino===created.ino &&
        current.birthtimeNs===created.birthtimeNs,"session directory replaced")
      assert.equal(realpathSync.native(dir),join(physicalWork,basename(dir)),"session redirected")
      checkTree(dir)
      rmSync(dir,{recursive:true,maxRetries:0})
      assert.equal(lstatSync(dir,{throwIfNoEntry:false}),undefined,"session remained after cleanup")
      return
    }catch(error){
      if(!["EPERM","EACCES","EBUSY","ENOTEMPTY","ENOENT"].includes(error.code))throw error
      if(performance.now()>=deadline)throw Error("Session cleanup timed out: "+error.code)
      if(!waiting)console.log("Waiting for private session handles",error.code)
      waiting=true
      await delay(500)
    }
  }
}

async function probe(pair){
  const dir=mkdtempSync(join(work,"session-"))
  const created=lstatSync(dir,{bigint:true})
  const evidence=dir+".json"
  const options={overlap:process.env.PROBE_OVERLAP==="1",requireNative:process.env.PROBE_REQUIRE_NATIVE==="1",
    requireCursor:process.env.PROBE_CURSOR==="1"}
  const disabled=pair?.phase==="off"
  const feature=pair && {id:pair.id,phase:pair.phase,trace:dir.slice(-6),peerExits:[]}
  if(disabled)Object.assign(options,{requireNative:false,requireCursor:false,nativeOff:true})
  else options.requireCurrentTrace=true
  console.log("Trace",dir.slice(-6))
  let peer,second,child,done,timeout,exit,kill
  const lines=[]
  const sha256={}
  let residue
  const digest=file=>createHash("sha256").update(readFileSync(file)).digest("hex")
  try{
    sha256.host=digest(exe)
    sha256.bundle=digest(join(work,"dist","probe.js"))
    sha256.observedNative=digest(join(work,"src-tauri/src/service/rdp/native.rs"))
    sha256.observedWin=digest(join(work,"src-tauri/src/service/rdp/native/win.rs"))
    if(options.requireCursor || disabled){
      sha256.observedCursor=digest(join(work,"src-tauri/src/service/rdp/native/cursor.rs"))
      sha256.cursorVerifier=digest(fileURLToPath(new URL("./cursor-verify.mjs",import.meta.url)))
    }
    for(const name of ["wv","Local","Roaming"])mkdirSync(join(dir,name))
    const bin=pair?.bin ?? buildPeers(join(dir,"loop"))
    if(pair)Object.assign(sha256,pair.snapshot())
    sha256.helper=digest(join(bin,"ashell-rdp.exe"))
    sha256.peer=digest(join(bin,"peer.exe"))
    peer=await startPeer(bin,join(dir,"left"))
    second=await startPeer(bin,join(dir,"right"))
    assert.notEqual(peer.port,second.port)
    const {SystemRoot,WINDIR}=process.env
    const env={SystemRoot,WINDIR,PATH:join(SystemRoot,"System32"),TEMP:dir,TMP:dir,HOME:dir,
      USERPROFILE:dir,APPDATA:join(dir,"Roaming"),LOCALAPPDATA:join(dir,"Local"),
      WEBVIEW2_USER_DATA_FOLDER:join(dir,"wv"),UI_DATA:dir,ASHELL_RDP_HELPER:peer.helper,
      ASHELL_RDP_ALLOWED_TARGETS:[peer,second].map(p=>"127.0.0.1:"+p.port).join(",")}
    if(options.overlap)env.PROBE_OVERLAP="1"
    if(disabled)env.ASHELL_RDP_NATIVE="0"
    if(feature)feature.native=env.ASHELL_RDP_NATIVE??null
    child=spawn(exe,[],{cwd:dir,env,windowsHide:true,stdio:["pipe","pipe","ignore"]})
    kill=()=>child.kill()
    process.once("exit",kill)
    done=once(child,"close")
    timeout=setTimeout(kill,88000)
    createInterface({input:child.stdout}).on("line",line=>{
      if(/^T [A-Z_]{1,24}(?: \d+){0,7}$/.test(line)){
        lines.push(line.slice(2))
        console.log(line)
      }
    })
    child.stdin.on("error",()=>{})
    for(const p of [peer,second])
      await p.login(async secret=>child.stdin.write(p.port+" "+p.cert.fingerprint256.replaceAll(":","")+" "+secret+"\n"))
    child.stdin.end()
    ;[exit]=await done
    for(const p of [peer,second])if(p.events.has("CONNECTED")){
      const result=await Promise.race([p.done,delay(3500,[],{ref:false})])
      if(feature)feature.peerExits.push(result[0])
      assert.equal(result[0],0,"peer did not exit cleanly")
    }
    if(pair) assert.deepEqual(pair.snapshot(),sha256,"fixture changed during session")
    const leaks=prefix=>readdirSync(dir).filter(name=>name.startsWith(prefix)).length
    const leases=join(dir,"rdp-leases")
    residue=[leaks("ashell-rdp-"),leaks("ashell-helper-"),existsSync(leases)?readdirSync(leases).length:0]
    if(feature)feature.resourcesClear=residue.every(n=>n===0)
    assert.ok(residue.every(n=>n===0),"lease or scratch residue")
    assert.deepEqual(peer.paints,lines.includes("JS 2 84 1 1")?[1]:[],"left peer repaint count")
    assert.deepEqual(second.paints,options.overlap && !disabled?[1,2]:[],"right peer repaint count")
    if(disabled)pair.verifyOff(lines,peer.events,exit,second.events)
    else verify(lines,peer.events,exit,second.events,options)
    if(feature)feature.checked=true
  }catch(error){
    // Preserve the raw numeric trace without exposing process arguments or paths.
    const reason=error instanceof assert.AssertionError?error.message.split("\n")[0]:"probe execution failed"
    console.error("FAIL",reason)
    process.exitCode=1
  }finally{
    clearTimeout(timeout)
    if(child && child.exitCode===null && !child.signalCode)child.kill()
    if(done)await done.catch(()=>{})
    if(kill)process.off("exit",kill)
    const stopped=await Promise.allSettled([peer?.close(),second?.close()])
    const closeFailures=stopped.filter(result=>result.status==="rejected").length
    if(closeFailures){
      console.error("FAIL peer shutdown",closeFailures)
      process.exitCode=1
    }
    const record={options,sha256,exit,lines,cleaned:false,events:[...peer?.events??[]],right:[...second?.events??[]],
      residue,closeFailures,paints:{left:peer?.paints,right:second?.paints},feature}
    // Only this run's freshly created private profile, not the build tree.
    try{
      await cleanSession(dir,created)
      record.cleaned=true
      if(feature)feature.cleaned=true
    }finally{
      writeFileSync(evidence,JSON.stringify(record,null,2),{flag:"wx"})
    }
  }
  if(!process.exitCode && !pair)console.log("PASS")
  return evidence
}
