// Both harnesses talk to their own Chromium child over inherited handles only.
import {spawn} from "node:child_process"
import {mkdirSync} from "node:fs"
import {join} from "node:path"
import {setTimeout as sleep} from "node:timers/promises"

export function browserPipe(browser,flags,profile,observe){
  flags.push("--remote-debugging-pipe","--no-proxy-server","--disable-breakpad",
    "--user-data-dir="+join(profile,"browser"))
  let browserEnv
  if(process.platform==="win32"){
    flags.push("--disable-default-apps","--disable-domain-reliability","--disable-quic",
      "--disable-client-side-phishing-detection","--disable-component-extensions-with-background-pages")
    const {SystemRoot,WINDIR}=process.env
    browserEnv={SystemRoot,WINDIR,PATH:join(SystemRoot,"System32"),TEMP:profile,TMP:profile,
      HOME:profile,USERPROFILE:profile,HOMEDRIVE:profile.slice(0,2),HOMEPATH:profile.slice(2),
      APPDATA:join(profile,"AppData/Roaming"),LOCALAPPDATA:join(profile,"AppData/Local")}
    for(const path of [join(profile,"browser"),browserEnv.APPDATA,browserEnv.LOCALAPPDATA])
      mkdirSync(path,{recursive:true})
  }
  const proc=spawn(browser,[...flags,"about:blank"],{windowsHide:true,env:browserEnv,
    stdio:["ignore","ignore","ignore","pipe","pipe"]})
  const [writer,reader]=proc.stdio?.slice(3) ?? []
  const exited=new Promise(resolve=>proc.once("close",()=>resolve(true)))
  const pending=new Map()
  let seq=0, buffer="", failure
  function fail(error){
    failure??=error
    for(const request of pending.values()) request.reject(failure)
    pending.clear()
  }
  proc.once("error",fail)
  proc.once("exit",()=>fail(Error("Browser exited")))
  writer?.on("error",fail)
  reader?.on("error",fail)
  reader?.on("end",()=>fail(Error("CDP pipe closed")))
  reader?.setEncoding("utf8").on("data",chunk=>{
    buffer+=chunk
    let i
    while((i=buffer.indexOf("\0"))>=0){
      const data=buffer.slice(0,i)
      buffer=buffer.slice(i+1)
      try{
        const msg=observe(data)
        const request=pending.get(msg.id)
        if(!request) continue
        pending.delete(msg.id)
        if(msg.error) request.reject(Error(JSON.stringify(msg.error)))
        else request.resolve(msg.result)
      }catch(error){fail(error);return}
    }
  })
  async function send(method,params={},sessionId){
    if(failure) throw failure
    const id=++seq
    // Cold Windows starts can exceed the normal per-command deadline.
    const ms=method==="Browser.getVersion" && process.platform==="win32" ? 60000 :
      method==="Browser.close" ? 2500 : 26000
    let timer
    try{
      return await new Promise((resolve,reject)=>{
        timer=setTimeout(()=>reject(Error("CDP timeout "+method)),ms)
        pending.set(id,{resolve,reject})
        writer.write(JSON.stringify({id,method,params,sessionId})+"\0")
      })
    }finally{
      clearTimeout(timer)
      pending.delete(id)
    }
  }
  async function close(){
    await send("Browser.close").catch(()=>{})
    writer?.end()
    if(!await Promise.race([exited,sleep(2500,false,{ref:false})]) &&
      proc.exitCode===null && !proc.signalCode) proc.kill()
    await exited
  }
  return {send,close,check(){if(failure) throw failure}}
}
