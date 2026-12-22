// Node 24, installed Chrome/Edge (RDP_BROWSER), Git OpenSSL (OPENSSL).
// node scripts/test-rdp-ui.mjs <rdp-wasm directory> [--en]
// Add --axum for real HTTP/WS and SQLite, with a synthetic IPC process only.
// --axum --placement checks AT-07/09 collisions and ownership transfer.
// --cursor [--gl | --2d] uses the synthetic WSS peer for independent cursor updates.
// --input uses page-local synthetic DOM events and checks the WSS uplink.
// Windows --axum uses the same non-SSPI RDP_UI_SDK as --loopback.
// RDP_UI_RUNTIME selects its isolated ucrt64/lib provider copy (required for placement).
// --loopback uses RDP_UI_SDK (offline loopback root), Python 3.13+ and Go.
// Optional --drive-denied or --silent selects a negative peer scenario.
// --loopback --files runs the AT-07 picker, RDPDR and browser ZIP round trip.
// Add --file-handover [--en] to move and reclaim the last running PUT.
// --loopback --strict-loopback enables private browser paths and router
// cleanup assertions for positive display adapters (cursor and resize).
// Load scripts/rdp-env.ps1 first, set RDP_UI_TMP outside the repo and shared
// tool directories. Python 3 checks the ZIP. Default mode uses mock APIs.
// $env:RDP_UI_TMP = 'D:\'
// node scripts/test-rdp-ui.mjs D:/tools/ashell-rdp-build/ops/latest/public/rdp-wasm --axum
// node scripts/test-rdp-ui.mjs D:/tools/ashell-rdp-build/ops/latest/public/rdp-wasm --loopback
// Optional RDP_UI_TARGET points to a prior isolated build's target for incremental runs.
import { createServer } from "node:https"
import { execFileSync } from "node:child_process"
import { browserPipe } from "./test-rdp-ui-pipe.mjs"
import { writeFileSync, mkdirSync, readdirSync } from "node:fs"
import { build } from "vite"
import { fixture } from "./test-rdp-ui-fixture.mjs"
import { once } from "node:events"
import { mkdtempSync, readFileSync, realpathSync, existsSync } from "node:fs"
import { tmpdir } from "node:os"
import { fileURLToPath } from "node:url"
import { isAbsolute, join, relative, resolve, sep } from "node:path"

import { createHash, X509Certificate } from "node:crypto"
import { setTimeout as sleep } from "node:timers/promises"
import assert from "node:assert/strict"
import png from "pngjs"
import { privateProfile } from "./test-rdp-ui-cleanup.mjs"
import { pinnedBinary } from "./test-rdp-ui-reuse.mjs"
import { rejectLoopbackError } from "./test-rdp-ui-contract.mjs"

const root = fileURLToPath(new URL("../",import.meta.url))
const args = process.argv.slice(2)
const dir = resolve(args.find(arg => !arg.startsWith("--")) ?? join(root,"public/rdp-wasm"))
const browser = process.env.RDP_BROWSER ?? [
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
  "/usr/bin/google-chrome","/usr/bin/chromium",
].find(path => existsSync(path))
if (!browser) throw Error("Set RDP_BROWSER to the installed Chromium executable")

const en=args.includes("--en")
const exceptions=[]
const loopback=args.includes("--loopback")
const strictLoopback=args.includes("--strict-loopback")
const pasteLoopback=args.includes("--paste-loopback")
if(strictLoopback && (!loopback || args.some(a=>a.startsWith("--") &&
  !["--loopback","--strict-loopback","--paste-loopback","--en"].includes(a))))
  throw Error("--strict-loopback requires --loopback and a supported scenario")
if(pasteLoopback && !strictLoopback) throw Error("--paste-loopback requires --strict-loopback")
const files=args.includes("--files")
const fileHandover=args.includes("--file-handover")
if(fileHandover && (!loopback || !files || args.some(a=>a.startsWith("-") &&
  !["--loopback","--files","--file-handover","--en"].includes(a))))
  throw Error("--file-handover requires --loopback --files and only supports --en")
const cursor=args.includes("--cursor")
const input=args.includes("--input")
const experience=args.includes("--experience")
const shortcuts=args.includes("--shortcuts")
const saved=args.includes("--saved")
const old=args.includes("--old-capabilities")
const legacyPaste=args.includes("--legacy-paste-capability")
if((experience || shortcuts) && (!process.env.RDP_UI_TMP || args.some(a=>a.startsWith("--") &&
  !(experience?["--experience","--saved","--en"]:["--shortcuts","--old-capabilities","--legacy-paste-capability","--en"]).includes(a))))
  throw Error("Experience and shortcut flows require a private RDP_UI_TMP and one scenario")
if((saved && !experience) || ((old || legacyPaste) && !shortcuts) || old && legacyPaste) throw Error("Unexpected scenario flag")
if(input && (!process.env.RDP_UI_TMP || args.some(a=>a.startsWith("--") && !["--input","--en"].includes(a))))
  throw Error("--input requires a private RDP_UI_TMP and only supports --en")
if(cursor && (loopback || args.includes("--axum") || !process.env.RDP_UI_TMP))
  throw Error("--cursor requires a private RDP_UI_TMP and synthetic peer")
const placement=args.includes("--placement")
if(placement && (!args.includes("--axum") || loopback)) throw Error("--placement requires --axum")
if(placement && process.platform==="win32" && (!process.env.RDP_UI_TMP || !process.env.RDP_UI_RUNTIME))
  throw Error("Set RDP_UI_TMP and RDP_UI_RUNTIME (isolated copy of loopback ucrt64/lib)")
if(files && (!loopback || args.includes("--drive-denied") || args.includes("--silent")))
  throw Error("--files requires --loopback with the positive peer")
const real=loopback||args.includes("--axum")
if(real && process.platform==="win32" && !process.env.RDP_UI_TMP)
  throw Error("Set a private RDP_UI_TMP outside the repository")
if(loopback && args.includes("--axum")) throw Error("Choose one helper mode")
if(loopback && process.platform!=="win32") throw Error("Windows loopback only")
const outputRoot=realpathSync.native(resolve(process.env.RDP_UI_TMP || tmpdir()))
const fromRepo=relative(realpathSync.native(root),outputRoot)
assert.ok(isAbsolute(fromRepo) || fromRepo===".." || fromRepo.startsWith(".."+sep),"Use a temporary root outside the repository")
const out=mkdtempSync(join(outputRoot,"ashell-rdp-ui-"))
console.log("Evidence",out)
const profile=join(out,"private")
if(process.platform==="win32") execFileSync("python",["-I","-B","-c","import os,sys;os.mkdir(sys.argv[1],0o700)",profile],{windowsHide:true})
else mkdirSync(profile)
const removeProfile=privateProfile(profile,{browser})
let peer, pipe, router, server
async function exercise(){
  const downloads=join(out,"downloads")
  mkdirSync(downloads)
  const wasm=readFileSync(join(dir,"rdp_web_bg.wasm"))
  const archive=Buffer.from("UEsDBBQAAAAAAG0MlV3CQSQ1AwAAAAMAAAAMAAAAZm9sZGVyL2EudHh0YWJjUEsBAhQAFAAAAAAAbQyVXcJBJDUDAAAAAwAAAAwAAAAAAAAAAAAAAIABAAAAAGZvbGRlci9hLnR4dFBLBQYAAAAAAQABADoAAAAtAAAAAAA=","base64")
  const assets=new Map()
  // Simulate the trusted shortcut boundary only in this isolated bundle.
  // JS-generated events never trigger a browser/system clipboard shortcut.
  let gestureHooks=0
  const gesturePlugin={name:"rdp-fixture-gestures",enforce:"pre",transform(source,id) {
    if(!id.replaceAll("\\","/").endsWith("/src/components/RdpScreen.vue")) return
    for(const [anchor,event] of [
      ['&& e.isTrusted) {',"e"],
      ['&& e.isTrusted && !e.repeat) emit("copying")',"e"],
      ['if (event.isTrusted && props.pasteText',"event"],
    ]){
      assert.equal(source.split(anchor).length,2,"Shortcut gesture hook changed")
      source=source.replace(anchor,anchor.replace(event+".isTrusted",
        "("+event+".isTrusted || (window as any).__rdpFixtureGestures?.has("+event+"))"))
      gestureHooks++
    }
    return source
  }}
  const built=await build({root,configLoader:"runner",cacheDir:join(profile,"vite"),logLevel:"error",
    plugins:shortcuts || pasteLoopback?[gesturePlugin]:[],
    build:{write:false,copyPublicDir:false}})
  if(shortcuts || pasteLoopback) assert.equal(gestureHooks,3)
  for(const bundle of [built].flat()) for(const file of bundle.output)
    assets.set("/"+file.fileName,file.type==="chunk"?file.code:file.source)
  const clipboardGuard=`
    (() => {
      const clip=window.clip={value:"",reads:0,writes:[],denied:false,fallback:0,
        localFormats:["text/plain","image/png"]}
      ${shortcuts || pasteLoopback?"window.__rdpFixtureGestures=new WeakSet()":""}
      Object.defineProperty(navigator,"clipboard",{value:${input || experience || shortcuts || placement || pasteLoopback ? `Object.freeze({
        readText(){clip.reads++;return clip.denied?Promise.reject(new Error("isolated denial")):Promise.resolve(clip.value)},
        writeText(value){if(clip.denied)return Promise.reject(new Error("isolated denial"));
          clip.localFormats=["text/plain"];clip.writes.push(value);return Promise.resolve()}
      })` : "undefined"}})
      document.execCommand=()=>{clip.fallback++;return false}
    })()
  `
  const html=Buffer.from(assets.get("/index.html")).toString("utf8")
  assert.equal(html.split("<head>").length,2,"isolated clipboard guard must precede the application")
  assets.set("/index.html",html.replace("<head>","<head><script>"+clipboardGuard+"</script>"))
  assets.set("/rdp-wasm/rdp_web_bg.wasm",wasm)
  assets.set("/rdp-wasm/rdp_web.js",readFileSync(join(dir,"rdp_web.js")))
  for(const icon of ["icon.png","icon-nobg.png"]) assets.set("/"+icon,readFileSync(join(root,"public",icon)))
  const openssl=process.env.OPENSSL || (existsSync("C:/Program Files/Git/usr/bin/openssl.exe")?"C:/Program Files/Git/usr/bin/openssl.exe":"openssl")
  execFileSync(openssl,["req","-x509","-newkey","rsa:2048","-nodes","-days","1","-subj","/CN=127.0.0.1",
    "-addext","subjectAltName=IP:127.0.0.1","-keyout","key.pem","-out","cert.pem"],{cwd:profile,windowsHide:true,stdio:"ignore"})
  const cert=readFileSync(join(profile,"cert.pem"))
  const pin=createHash("sha256").update(new X509Certificate(cert).publicKey.export({type:"spki",format:"der"})).digest("base64")
  server=createServer({key:readFileSync(join(profile,"key.pem")),cert},(req,res)=>{
    const path=req.url.split("?")[0]
    if(path.startsWith("/api/") || (real && path==="/health"))
      return api(req,res,path).catch(()=>{state.errors.push("Fixture HTTP request failed");res.destroy()})
    const file=path==="/"?"/index.html":path
    if(!assets.has(file)) return res.writeHead(404).end()
    if(file.endsWith(".wasm")) state.wasm++
    const types={html:"text/html; charset=utf-8",css:"text/css",js:"text/javascript",wasm:"application/wasm",woff2:"font/woff2",png:"image/png",svg:"image/svg+xml"}
    res.writeHead(200,{"content-type":types[file.split(".").at(-1)]||"application/octet-stream"})
    res.end(assets.get(file))
  })
  async function backend(){
    if(!real) return fixture(server,archive,{input,shortcuts,old,legacyPaste})
    const {compile}=await import("./test-rdp-ui-rust.mjs")
    const {connectRouter}=await import("./test-rdp-ui-proxy.mjs")
    const binary=process.env.RDP_UI_ROUTER
      ? pinnedBinary(process.env.RDP_UI_ROUTER,process.env.RDP_UI_ROUTER_PINS,["ui-router.exe","conpty.dll","winpty.dll"])
      : compile(root)
    if(loopback){
      const {startPeer}=await import("./test-rdp-ui-loopback/peer.mjs")
      peer=await startPeer(join(profile,"loop"),pasteLoopback?"paste":files?"files":
        args.includes("--drive-denied")?"drive-denied":args.includes("--silent")?"silent":"display")
    }
    return connectRouter(server,binary,join(profile,"router"),peer)
  }
  const fileObserver=fileHandover?await import("./test-rdp-ui-loopback/file-handover.mjs"):undefined
  router=await backend()
  const {state,api}=router
  if(fileObserver) state.fileProbe=fileObserver.observeFiles(peer)
  if(placement) state.publications=new Map()
  if(files){
    state.gets=[]
    // Observe only. The existing router forwards every body and response.
    server.prependListener("request",req=>{
      const match=/^\/api\/rdp\/sessions\/[^/]+\/transfers\/([^/]+)\/content$/.exec(req.url)
      if(req.method==="GET" && match) state.gets.push(match[1])
    })
  }
  state.snapshots=[]
  state.resizes=[]
  if(pasteLoopback) state.pasteWire=[]
  const pasteObserver=pasteLoopback?await import("./test-rdp-ui-loopback/paste.mjs"):undefined
  let pasteSocket
  function observePaste(direction,id,event){
    assert.ok(pasteSocket===undefined || pasteSocket===id)
    pasteSocket=id
    pasteObserver.observePaste(state.pasteWire,direction,event)
  }
  server.listen(0,"127.0.0.1")
  await once(server,"listening")
  const base="https://127.0.0.1:"+server.address().port
  const flags = ["--headless=new","--no-first-run","--no-default-browser-check","--disable-sync",
    "--disable-background-networking","--disable-component-update","--disable-extensions",
    "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
    "--force-color-profile=srgb","--force-device-scale-factor=1","--enable-gpu"]
  flags.push("--ignore-certificate-errors-spki-list="+pin,"--disable-background-timer-throttling","--disable-renderer-backgrounding")
  flags.push("--incognito","--disable-features=PasswordManagerOnboarding,PasswordLeakDetection")
  let sessionId
  pipe=browserPipe(browser,flags,profile,data=>{
    const msg=JSON.parse(data)
    if(pasteLoopback && msg.method?.startsWith("Network.webSocket") && msg.sessionId!==sessionId)
      state.errors.push("Unexpected paste loopback target")
    state.fileProbe?.observe(msg)
    if(peer && msg.method==="Network.webSocketFrameReceived" && msg.params.response.opcode===2)
      state.firstFrame??=Uint8Array.from(Buffer.from(msg.params.response.payloadData,"base64")).buffer
    if(real && msg.method==="Network.webSocketFrameSent" && msg.params.response.opcode===1 &&
      msg.params.response.payloadData.startsWith("{")){
      const event=JSON.parse(msg.params.response.payloadData)
      state.login?.sent(msg.params.requestId,event)
      if(peer && event.type==="ack") state.firstAck??=event.payload.seq
      if(pasteLoopback && ["textPaste","textPasteCommit","textPasteCancel"].includes(event.type)){
        try {observePaste("out",msg.params.requestId,event)}
        catch {state.errors.push("Invalid outgoing paste message")}
      }
      if(event.type==="resize") state.resizes.push(event.payload)
      if(event.type==="certificateDecision") state.decisions.push(event.payload)
    }
    if(real && msg.method==="Network.webSocketFrameReceived" && msg.params.response.opcode===1 &&
      msg.params.response.payloadData.startsWith("{")){
      const event=JSON.parse(msg.params.response.payloadData)
      state.login?.received(msg.params.requestId,event)
      if(pasteLoopback && ["textPasteReady","textPasteResult"].includes(event.type)){
        try {observePaste("in",msg.params.requestId,event)}
        catch {state.errors.push("Invalid incoming paste message")}
      }
      if(peer){
        try {rejectLoopbackError(event)}
        catch(error){state.errors.push(error.message)}
      }
      if(event.type==="fileWarning"){
        const p=event.payload
        if(!p || Object.keys(p).length!==1 ||
            !["RDP_DRIVE_LIMIT","RDP_FILE_IO","RDP_FILE_UNSAFE","RDP_FILE_NOT_READY"].includes(p.code))
          state.errors.push("Invalid file warning payload")
      }
      if(event.type==="ownership") state.owners.push(event.generation)
      if(event.type==="capabilities") state.snapshots.push(event.payload)
      if(event.type==="certificate") state.certs.push(event.payload)
      if(event.type==="clipboard") state.received=(state.received||0)+1
    }
    if(msg.method==="Page.javascriptDialogOpening" && state.confirm && msg.params.type==="confirm"){
      state.confirm=false
      void call("Page.handleJavaScriptDialog",{accept:true},msg.sessionId)
    }
    if(msg.method==="Page.fileChooserOpened" && msg.sessionId===sessionId)
      state.chooser=msg.params.backendNodeId
    if(msg.method==="Runtime.exceptionThrown") exceptions.push(msg.params.exceptionDetails.exception?.description ?? msg.params.exceptionDetails.text)
    if(msg.method==="Runtime.consoleAPICalled" && msg.params.type==="error")
      exceptions.push(msg.params.args.map(a=>a.value ?? a.description).join(" "))
    return msg
  })
  const call=(method,params,session=sessionId)=>pipe.send(method,params,session)
  async function start(){
    const {product}=await call("Browser.getVersion")
    console.log({product,mode:args.filter(a=>a.startsWith("--")),wasm:wasm.length,sha256:createHash("sha256").update(wasm).digest("hex")})
    const {targetId}=await call("Target.createTarget",{url:"about:blank"})
    sessionId=(await call("Target.attachToTarget",{targetId,flatten:true})).sessionId
    await call("Runtime.enable")
    const inputLayout=input || cursor || shortcuts
    const [width,height]=inputLayout?[1328,784]:[1280,850]
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false})
    await call("Page.bringToFront")
    if(inputLayout || loopback || experience) await call("Emulation.setFocusEmulationEnabled",{enabled:true})
  }
  async function evaluate(expression){
    const res=await call("Runtime.evaluate",{expression,awaitPromise:true,returnByValue:true})
    if(res.exceptionDetails) throw Error(res.exceptionDetails.exception?.description ?? res.exceptionDetails.text)
    return res.result.value
  }

  async function wait(check,label,ms=6500){
    const end=Date.now()+ms
    do{
      if(state.errors.length) throw Error(state.errors.join("\n"))
      const result=await check()
      if(result) return result
      await sleep(80)
    }while(Date.now()<end)
    throw Error("Timeout: "+label)
  }
  function find(selector,text="",index=0){
    return `[...document.querySelectorAll(${JSON.stringify(selector)})].filter(n=>n.getClientRects().length&&n.innerText.includes(${JSON.stringify(text)}))[${index}]`
  }
  async function click(selector,text="",index=0,mode="left"){
    const node=find(selector,text,index)
    await wait(()=>evaluate("!!("+node+")"),selector+" "+text)
    await evaluate(node+".scrollIntoView({block:'nearest',inline:'nearest'})")
    // Wait for modal focus and the drawer's opening transition before hit testing.
    if(selector.startsWith(".hosts-panel") || selector.startsWith(".host-form-col")){
      await sleep(250)
      await evaluate("Promise.allSettled(document.getAnimations().filter(a=>a.effect.getTiming().iterations===1).map(a=>a.finished)).then(()=>true)")
    }
    let prior
    const {x,y}=await wait(async()=>{
      const point=await evaluate("(()=>{const el="+node+";if(!el)return;const r=el.getBoundingClientRect();const x=r.x+r.width/2,y=r.y+r.height/2;return el.contains(document.elementFromPoint(x,y))&&!el.disabled?{x,y}:null})()")
      const stable=point && prior && point.x===prior.x && point.y===prior.y
      prior=point
      return stable && point
    },"clickable "+selector+" "+text)
    const button=mode==="right"?"right":"left"
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x,y})
    for(let clickCount=1;clickCount<=(mode==="double"?2:1);clickCount++){
      for(const type of ["mousePressed","mouseReleased"])
        await call("Input.dispatchMouseEvent",{type,x,y,button,clickCount})
    }
  }
  async function fill(selector,text,index=0){
    await click(selector,"",index)
    await call("Input.insertText",{text})
  }
  async function shot(name){
    await sleep(180)
    const buf=Buffer.from((await call("Page.captureScreenshot",{format:"png"})).data,"base64")
    writeFileSync(join(out,name+".png"),buf)
    return png.PNG.sync.read(buf)
  }
  async function size(width,height){
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor:1,mobile:false})
    await sleep(220)
  }
  async function run(){
    await start()
    const home=sessionId
    await call("Browser.setDownloadBehavior",{behavior:"allow",downloadPath:downloads})
    await call("Page.enable")
    if(cursor){
      const {configure}=await import("./test-rdp-ui-cursor.mjs")
      await configure(call,state,args)
    }
    await call("Page.navigate",{url:base+"/"})
    await fill(".login-form input",router.token ?? "fixture")
    await evaluate('localStorage.setItem("ashell:locale","'+(en?"en-US":"zh-CN")+'")')
    await evaluate('localStorage.setItem("ashell:theme-mode","'+(en?"dark":"light")+'")')
    await click(".login-form button")
    await wait(()=>evaluate("!!document.querySelector('.collapse-btn')"),"app")
    if(!await evaluate("!!document.querySelector('.hosts-panel.open')")) await click(".collapse-btn")
    await click(".hosts-panel.open button[aria-label*='"+(en?"New connection":"新建连接")+"']")
    await click(".host-form-col:nth-child(2) .n-base-selection")
    await click(".n-base-select-option","RDP")
    await fill(".host-form input[placeholder='my-server']","UI-RDP")
    await fill(".host-form input[placeholder*='example.com']",peer?"127.0.0.1":"rdp.invalid")
    if(peer){
      const port=".host-form input[placeholder='22']"
      await click(port)
      await evaluate(find(port)+".select()")
      await call("Input.insertText",{text:String(peer.port)})
    }
    await fill(".host-form input[placeholder='root']",peer?"LOOP\\fixture":"LAB\\alice")
    if(peer){
      await click(".host-form .n-tabs-tab",en?"Advanced":"高级")
      for(const [index,text] of [[0,"256"],[1,"240"]]){
        const selector=".host-form .n-input-number input"
        await click(selector,"",index)
        await evaluate(find(selector,"",index)+".select()")
        await call("Input.insertText",{text})
        for(const type of ["rawKeyDown","keyUp"])
          await call("Input.dispatchKeyEvent",{type,key:"Tab",code:"Tab",windowsVirtualKeyCode:9})
      }
      const toggle=".host-form [role=switch]"
      if(await evaluate(find(toggle)+"?.getAttribute('aria-checked')==='true'")) await click(toggle)
    }
    if(saved) await fill(".host-form input[type=password]","fixture-saved")
    await click(".host-form .n-button--primary-type")
    const openHost=()=>click("[data-node-key]","UI-RDP",0,"double")
    if(real && !peer){
      const {observeLogin}=await import("./test-rdp-ui-login.mjs")
      state.login=observeLogin(state,{click,evaluate,wait})
      await state.login.credentials(openHost)
    }else await openHost()
    if(saved) await wait(()=>evaluate("!!document.querySelector('.rdp-view .card button')"),"direct certificate")
    else await wait(()=>evaluate("!!document.querySelector('.rdp-view form')"),"RDP login")
    if(await evaluate("!!document.querySelector('.hosts-panel.open:not(.pinned)')")) await click(".collapse-btn")
    if(real) await call("Network.enable",{maxPostDataSize:0})
    const {flow}=await import(experience?"./test-rdp-ui-experience.mjs":shortcuts?"./test-rdp-ui-shortcuts.mjs":
      input?"./test-rdp-ui-input.mjs":cursor?"./test-rdp-ui-cursor.mjs":placement?"./test-rdp-ui-placement.mjs":
      peer?"./test-rdp-ui-loopback/flow.mjs":"./test-rdp-ui-flow.mjs")
    await flow({peer,en,wait,find,click,fill,shot,size,evaluate,call,state,sleep,home,downloads,archive,out,old,legacyPaste,
      mode:saved?"saved":"prompt",
      select:async id=>{sessionId=id;await call("Runtime.enable");await call("Page.enable");await call("Page.bringToFront")}})
    if(files || state.login || strictLoopback){
      const dir=join(profile,"router")
      await wait(()=>!readdirSync(dir).some(name=>/^ashell-(rdp|helper)-/.test(name)) &&
        (!existsSync(join(dir,"rdp-leases")) || !readdirSync(join(dir,"rdp-leases")).length),
        "session cleanup")
      console.log("Exchange, helper scratch and leases cleared before profile cleanup")
    }
    assert.deepEqual(state.errors,[])
    pipe.check()
    assert.deepEqual(exceptions,[])
  }
  try { await run() }
  catch(e){
    if(peer){
      if(files){
        console.error("AT-07 counts",state.starts,state.puts.length,state.gets.length,
          state.tasks.size,peer.reports.length,"errors",state.errors.length,exceptions.length)
        if((peer.stage.startsWith("AT-07") || peer.stage.startsWith("AT-06")) && sessionId) await shot("files-failure").catch(()=>{})
      }
      console.error("Loopback failed",peer.stage,[...peer.events],state.certs.length,state.decisions.length,
        e.stack?.match(/test-rdp-ui[\w/.-]*\.mjs:\d+:\d+/g)?.slice(0,4))
      process.exitCode=1
    }else{
      console.error("Fixture failed",state.errors.length,exceptions.length,
        e.stack?.match(/test-rdp-ui[\w/.-]*\.mjs:\d+:\d+/g)?.slice(0,4))
      process.exitCode=1
    }
  } finally {
    state.fileProbe?.release()
    sessionId=undefined
  }
}
try {
  await exercise()
} finally {
  server?.close()
  const stopped=await Promise.allSettled([pipe?.close(),router?.close?.(),peer?.close()])
  await removeProfile()
  if(stopped.some(result=>result.status==="rejected")) throw Error("A fixture process failed to shut down")
}
if(!process.exitCode) console.log("PASS")
