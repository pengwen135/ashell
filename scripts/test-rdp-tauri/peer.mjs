import {execFileSync,spawn} from "node:child_process"
import {randomBytes,X509Certificate} from "node:crypto"
import {once} from "node:events"
import {mkdirSync,readFileSync,writeFileSync} from "node:fs"
import {join} from "node:path"
import {createInterface} from "node:readline"
import {fileURLToPath} from "node:url"

// One offline compilation per run. The two live peers share only executable files.
export function buildPeers(base){
  const build=fileURLToPath(new URL("../test-rdp-ui-loopback/build.py",import.meta.url))
  execFileSync("python",["-I","-B",build,base,"--repaint"],{windowsHide:true,stdio:"ignore"})
  return join(base,"bin")
}

export async function startPeer(bin,cwd){
  for(const sub of ["Local","Roaming"])mkdirSync(join(cwd,sub),{recursive:true})
  const {SystemRoot,WINDIR,RDP_UI_SDK="D:/tools/ashell-rdp-build/loopback"}=process.env
  const env={SystemRoot,WINDIR,TEMP:cwd,TMP:cwd,HOME:cwd,USERPROFILE:cwd,
    APPDATA:join(cwd,"Roaming"),LOCALAPPDATA:join(cwd,"Local"),
    OPENSSL_MODULES:join(bin,"ossl-modules"),OPENSSL_CONF:join(cwd,"empty.cnf"),
    WLOG_FILTER:"com.freerdp.*:WARN,com.winpr.*:WARN"}
  writeFileSync(env.OPENSSL_CONF,"")
  const openssl=(...args)=>execFileSync(join(RDP_UI_SDK,"ucrt64/bin/openssl.exe"),args,
    {cwd,env,windowsHide:true,stdio:"ignore"})
  openssl("req","-x509","-newkey","rsa:2048","-noenc","-days","1","-subj","/CN=AShell-Loopback",
    "-addext","subjectAltName=IP:127.0.0.1","-addext","extendedKeyUsage=serverAuth",
    "-addext","basicConstraints=CA:FALSE","-keyout","key.pem","-out","cert.pem")
  openssl("verify","-check_ss_sig","-verify_ip","127.0.0.1","-purpose","sslserver","-trusted","cert.pem","cert.pem")
  const cert=new X509Certificate(readFileSync(join(cwd,"cert.pem")))
  const child=spawn(join(bin,"peer.exe"),[],{cwd,env,windowsHide:true,stdio:["pipe","pipe","ignore"]})
  const done=once(child,"close")
  const kill=()=>child.kill()
  process.once("exit",kill)
  const close=async()=>{
    if(child.exitCode===null)kill()
    await done
    process.off("exit",kill)
  }
  let secret=randomBytes(32).toString("hex")
  child.stdin.on("error",()=>{})
  child.stdin.end(secret)
  const events=new Set()
  const paints=[]
  let timer
  try{
    const port=await new Promise((resolve,reject)=>{
      timer=setTimeout(()=>reject(Error("peer timeout")),10000)
      done.then(()=>reject(Error("early peer exit")),reject)
      createInterface({input:child.stdout}).on("line",line=>{
        if(/^PORT \d+$/.test(line))resolve(Number(line.slice(5)))
        if(["NLA","CONNECTED","PAINT","EXIT"].includes(line))events.add(line)
        if(/^REPAINT [12]$/.test(line)) paints.push(Number(line.at(-1)))
        if(/^(FAIL |OPEN_|[A-Z]+_FAILED)/.test(line))events.add("FAILED")
      })
    })
    return {port,events,paints,cert,done,close,helper:join(bin,"ashell-rdp.exe"),
      async login(fill){
        try{await fill(secret)}finally{secret=""}
      }}
  }catch(error){await close();throw error}
  finally{clearTimeout(timer)}
}
