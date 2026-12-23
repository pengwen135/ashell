import {execFileSync,spawn} from "node:child_process"
import {createHash,randomBytes,X509Certificate} from "node:crypto"
import {once} from "node:events"
import {mkdirSync,readFileSync,writeFileSync} from "node:fs"
import {join} from "node:path"
import {createInterface} from "node:readline"
import {fileURLToPath} from "node:url"
import {copyPinnedPeer} from "../test-rdp-ui-reuse.mjs"

export async function startPeer(base,scenario){
  const files=scenario==="files"
  const paste=scenario==="paste"
  const textPublish=scenario==="text-publish"
  const clipboardGated=paste || textPublish
  const build=fileURLToPath(new URL("build.py",import.meta.url))
  if(process.env.RDP_UI_PEER_BIN && !clipboardGated){
    if(scenario!=="display") throw Error("Pinned display peer reuse requires the display scenario")
    copyPinnedPeer(process.env.RDP_UI_PEER_BIN,process.env.RDP_UI_PEER_PINS,join(base,"bin"))
    for(const name of ["peer/AppData/Roaming","peer/AppData/Local"]) mkdirSync(join(base,name),{recursive:true})
  }else execFileSync("python",["-I","-B",build,base,...(files?["--files"]:clipboardGated?["--"+scenario]:[])],
    {windowsHide:true,stdio:"inherit"})
  const vectors=fileURLToPath(new URL("files.py",import.meta.url))
  const inspect=(...args)=>execFileSync("python",["-I","-B","-X","utf8",vectors,base,...args],
    {windowsHide:true,stdio:"inherit"})
  if(files){
    for(const name of ["ashell-rdp.exe","peer.exe"])
      console.log(name,createHash("sha256").update(readFileSync(join(base,"bin",name))).digest("hex"))
    inspect("prepare")
  }
  const tool=process.env.RDP_UI_SDK || "D:/tools/ashell-rdp-build/loopback"
  const cwd=join(base,"peer")
  const {SystemRoot,WINDIR}=process.env
  const env={SystemRoot,WINDIR,TEMP:cwd,TMP:cwd,HOME:cwd,USERPROFILE:cwd,
    APPDATA:join(cwd,"AppData/Roaming"),LOCALAPPDATA:join(cwd,"AppData/Local"),
    OPENSSL_MODULES:join(base,"bin/ossl-modules"),OPENSSL_CONF:join(cwd,"empty.cnf"),
    WLOG_FILTER:"com.freerdp.*:WARN,com.winpr.*:WARN"}
  writeFileSync(env.OPENSSL_CONF,"")
  const openssl=(...args)=>execFileSync(join(tool,"ucrt64/bin/openssl.exe"),args,
    {cwd,env,windowsHide:true,stdio:"ignore"})
  openssl("req","-x509","-newkey","rsa:2048","-noenc","-days","1","-subj","/CN=AShell-Loopback",
    "-addext","subjectAltName=IP:127.0.0.1","-addext","extendedKeyUsage=serverAuth",
    "-addext","basicConstraints=CA:FALSE","-keyout","key.pem","-out","cert.pem")
  openssl("verify","-check_ss_sig","-verify_ip","127.0.0.1","-purpose","sslserver","-trusted","cert.pem","cert.pem")
  const cert=new X509Certificate(readFileSync(join(cwd,"cert.pem")))
  if(scenario==="display" || files || paste)env.ASHELL_FIXTURE_DISP="1"
  if(scenario==="drive-denied")env.ASHELL_FIXTURE_DENY_DRIVE="1"
  if(scenario==="silent")env.ASHELL_FIXTURE_SILENT_CHANNELS="1"
  const child=spawn(join(base,"bin/peer.exe"),[],{cwd,env,windowsHide:true,stdio:["pipe","pipe","ignore"]})
  const done=once(child,"close")
  const kill=()=>child.kill()
  process.once("exit",kill)
  const close=async()=>{
    if(child.exitCode===null) kill()
    await done
    process.off("exit",kill)
  }
  let secret=randomBytes(32).toString("hex")
  child.stdin.on("error",()=>{})
  child.stdin.end(secret)
  const events=new Set()
  const reports=[]
  const pasteEvents=[]
  const allowed=new Set("NLA CONNECTED PAINT CLIP_JOINED DRIVE_JOINED CLIP_READY DRIVE_READY DRIVE_DENIED DISP_LAYOUT KEY_DOWN KEY_UP MOUSE_DOWN MOUSE_UP UNICODE CLIP_IN FILE_IN FILE_OUT EXIT".split(" "))
  try{
    const port=await new Promise((ok,fail)=>{
      const timer=setTimeout(()=>fail(Error("Peer startup timeout")),10000)
      timer.unref()
      done.then(()=>fail(Error("Peer exited during startup")),fail)
      createInterface({input:child.stdout}).on("line",line=>{
        if(/^PORT [0-9]+$/.test(line)){clearTimeout(timer);ok(Number(line.slice(5)))}
        if(allowed.has(line)) events.add(line)
        if(clipboardGated && /^(OFFER [1-9]\d*|RECEIPT_(OK|FAIL) [1-9]\d*|CTRL_(DOWN|UP)|V_(DOWN|UP)|VECTOR_OK(?: [1-9]\d*)?)$/.test(line))
          pasteEvents.push(line)
        if(textPublish && /^(KEY_DOWN|KEY_UP)$/.test(line)) pasteEvents.push(line)
        if(textPublish && /^(FORMAT|RECEIPT|REQUEST|VECTOR)_FAILED$/.test(line)) events.add(line)
        if(files && /^IO_DONE \d+ \d+ \d+$/.test(line)){
          reports.push(line.split(" ").slice(1).map(Number))
          console.log(line)
        }
        if(files && /^FAIL_IO [a-z]+ \d+ \d+ [a-f0-9]{8}$/.test(line)){
          events.add("FAILED")
          console.error(line)
        }
        if(/^(FAIL |OPEN_|[A-Z]+_FAILED)/.test(line)) events.add("FAILED")
      })
    })
    return {port,cert,events,close,done,scenario,stage:"host",helper:join(base,"bin/ashell-rdp.exe"),
      ...(files && {reports,source:join(base,"sources"),
        verify:downloads=>inspect("verify",downloads,JSON.stringify(reports))}),
      ...(clipboardGated && {pasteEvents,allowReceipt(id){
        if(!Number.isInteger(id) || id<1 || id>(textPublish?4:3) || !pasteEvents.includes("OFFER "+id))
          throw Error("Unexpected paste fixture receipt")
        writeFileSync(join(cwd,"receipt-"+id),"",{flag:"wx"})
      }}),
      ...(textPublish && {requestPublishedText(id){
        if((id!==1 && id!==4) || !pasteEvents.includes("RECEIPT_OK "+id))
          throw Error("Unexpected fixture text request")
        writeFileSync(join(cwd,"read-"+id),"",{flag:"wx"})
      }}),
      uploaded:()=>writeFileSync(join(cwd,"uploaded"),""),
      async login(fill){
        try{await fill(".rdp-view form input[type=password]",secret)}
        finally{secret=""}
      }}
  }catch(e){await close();throw e}
}
