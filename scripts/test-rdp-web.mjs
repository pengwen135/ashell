// Node 24, installed Chromium and existing frontend dependencies. No browser
// profile reuse. Run node scripts/test-rdp-web.mjs [wasm-directory] [--software]
// Set RDP_BROWSER to an installed Chrome or Edge executable, optionally --gl.
import { createServer } from "node:http"
import { browserPipe } from "./test-rdp-ui-pipe.mjs"
import { once } from "node:events"
import { mkdtempSync, readFileSync, existsSync, realpathSync } from "node:fs"
import { privateProfile } from "./test-rdp-ui-cleanup.mjs"
import { tmpdir } from "node:os"
import { fileURLToPath } from "node:url"
import { isAbsolute, join, relative, resolve, sep } from "node:path"
import { createRequire } from "node:module"
import { createHash } from "node:crypto"
import { setTimeout as sleep } from "node:timers/promises"
import assert from "node:assert/strict"
import { compileScript, compileStyle, parse } from "@vue/compiler-sfc"
import ts from "typescript"
import png from "pngjs"

const root = fileURLToPath(new URL("../",import.meta.url))
const read = file => readFileSync(join(root,file),"utf8")
const args = process.argv.slice(2)
const dir = resolve(args.find(arg => !arg.startsWith("--")) ?? join(root,"public/rdp-wasm"))
const browser = process.env.RDP_BROWSER ?? [
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
  "/usr/bin/google-chrome","/usr/bin/chromium",
].find(path => existsSync(path))
if (!browser) throw Error("Set RDP_BROWSER to the installed Chromium executable")
const assets = new Map()
const requests = [], missingAssets = [], exceptions = []
const js = (url, source) => assets.set(url,["text/javascript",source])
const transpile = source => ts.transpileModule(source,{compilerOptions:{
  target:ts.ScriptTarget.ES2022, module:ts.ModuleKind.ESNext,
}}).outputText
const filename = "src/components/RdpScreen.vue"
const { descriptor } = parse(read(filename),{filename})
const id = "data-v-rdp"
const compiled = compileScript(descriptor,{id,inlineTemplate:true})
const style = compileStyle({id,source:descriptor.styles[0].content,scoped:true,filename})
js("/screen", transpile(compiled.content.replace("export default ","const Screen = ") +
  '\nScreen.__scopeId = "data-v-rdp"; export default Screen'))
js("/vue",readFileSync(createRequire(import.meta.url).resolve("vue/dist/vue.runtime.esm-browser.prod.js")))
js("/i18n","export const useI18n=()=>({t:key=>key})")
js("/platform","export const isTauri=false")
js("/page",read("scripts/test-rdp-web-page.mjs"))
for (const name of ["rdp","rdpFrame","rdpNative","rdpWeb","rdpIme","rdpCursor","rdpDiagnostics","rdpNativeCursor"]) {
  const source=transpile(read("src/utils/"+name+".ts"))
  js("/"+name,source)
  js("/"+name+".ts",source)
}
const wasm = readFileSync(join(dir,"rdp_web_bg.wasm"))
assets.set("/rdp-wasm/rdp_web_bg.wasm",["application/wasm",wasm])
js("/rdp-wasm/rdp_web.js",readFileSync(join(dir,"rdp_web.js")))
assets.set("/",["text/html",`<!doctype html><meta charset=utf-8>
<style>body{margin:0} #app{display:flex;width:640px;height:540px} ${style.code}</style>
<script>Object.defineProperty(navigator,"clipboard",{value:undefined});document.execCommand=()=>false</script>
<div id="app"></div><script type=importmap>{"imports":{"vue":"/vue","vue-i18n":"/i18n","@/utils/":"/"}}</script>
<script type=module src="/page"></script>`])
const outputRoot=realpathSync.native(resolve(process.env.RDP_UI_TMP || tmpdir()))
const fromRepo=relative(realpathSync.native(root),outputRoot)
assert.ok(isAbsolute(fromRepo) || fromRepo===".." || fromRepo.startsWith(".."+sep),
  "Use a temporary root outside the repository")
const profile=mkdtempSync(join(outputRoot,"ashell-rdp-test-"))
const removeProfile=privateProfile(profile,{browser})
const server=createServer((req,res)=>{
  const asset = assets.get(req.url)
  if (!asset) { missingAssets.push(req.url); res.writeHead(404).end(); return }
  requests.push(req.url)
  res.writeHead(200,{"Content-Type":asset[0],"Cache-Control":"no-store"}).end(asset[1])
})
server.listen(0,"127.0.0.1")
await once(server,"listening")
const base = "http://127.0.0.1:"+server.address().port
const flags = ["--headless=new","--no-first-run","--no-default-browser-check","--disable-sync",
  "--disable-background-networking","--disable-component-update","--disable-extensions",
  "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
  "--force-color-profile=srgb","--force-device-scale-factor=1","--enable-gpu"]
if (args.includes("--software")) flags.push("--use-angle=swiftshader","--enable-unsafe-swiftshader",
  "--enable-unsafe-webgpu","--use-webgpu-adapter=swiftshader")
// Hide only WebGPU from the isolated test document to exercise WebGL directly.
if (args.includes("--gl")) js("/page","Object.defineProperty(navigator,'gpu',{value:undefined});\n"+read("scripts/test-rdp-web-page.mjs"))
let sessionId
const pipe=browserPipe(browser,flags,profile,data=>{
  const msg=JSON.parse(data)
  if(msg.method==="Runtime.exceptionThrown") exceptions.push(msg.params.exceptionDetails.exception?.description ?? msg.params.exceptionDetails.text)
  if(msg.method==="Runtime.consoleAPICalled" && msg.params.type==="error")
    console.error(msg.params.args.map(a=>a.value ?? a.description))
  return msg
})
const call=(method,params,session=sessionId)=>pipe.send(method,params,session)
async function start(){
  const {product}=await call("Browser.getVersion")
  console.log({product,mode:args.filter(a=>a.startsWith("--")),wasm:wasm.length,sha256:createHash("sha256").update(wasm).digest("hex")})
  const {targetId}=await call("Target.createTarget",{url:"about:blank"})
  sessionId=(await call("Target.attachToTarget",{targetId,flatten:true})).sessionId
  await call("Runtime.enable")
  await call("Emulation.setDeviceMetricsOverride",{width:800,height:640,deviceScaleFactor:1,mobile:false})
}
async function evaluate(expression){
  const res=await call("Runtime.evaluate",{expression,awaitPromise:true,returnByValue:true})
  if(res.exceptionDetails) throw Error(res.exceptionDetails.exception?.description ?? res.exceptionDetails.text)
  return res.result.value
}
async function load(){
  await call("Page.navigate",{url:base+"/"})
  for(let i=0;i<100;i++){
    if(await evaluate("window.ready === true")) return
    await sleep(50)
  }
  throw Error("Page did not initialize: "+requests.join(",")+" missing "+missingAssets.join(","))
}
async function verify(state,delta,scale=1,w=320,h=208){
  const [left,top,width,height]=state.rect
  assert.deepEqual([width,height],[w*scale,h*scale])
  const shot=png.PNG.sync.read(Buffer.from((await call("Page.captureScreenshot",{format:"png"})).data,"base64"))
  const colors = [[241,23,57,255],[17,211,106,255],[35,91,225,255],[137,83,49,255]]
  const patches = [[13,17,51,35,[78,159,217,255]],[287,177,33,31,[246,204,37,255]]]
  assert.ok(left>=0 && top>=0 && left+width<=shot.width && top+height<=shot.height)
  let checked=0, mismatch=0, first
  for(let y=0;y<height;y++) for(let x=0;x<width;x++){
    const u=x/scale,v=y/scale
    // CSS magnification interpolates at color boundaries.
    if(scale>1 && ([0,13,64,160,287,320].some(n=>Math.abs(u-n)<2) ||
      [0,17,52,104,177,208].some(n=>Math.abs(v-n)<2))) continue
    let expected=colors[Number(u>=w/2)+2*Number(v>=h/2)]
    if(delta) for(const [a,b,w,h,color] of patches) if(u>=a&&u<a+w&&v>=b&&v<b+h) expected=color
    const offset=4*((Math.round(top)+y)*shot.width+Math.round(left)+x)
    const actual=shot.data.subarray(offset,offset+4)
    if(expected.some((n,i)=>Math.abs(n-actual[i])>1)){
      mismatch++
      first??={x,y,actual:[...actual],expected}
    }
    checked++
  }
  console.log({checked,mismatch,first})
  assert.equal(mismatch,0)
}
async function run(){
  await start()
  await load()
  let seq=0, epoch=0
  async function frame(delta=false,w=320,h=208){
    if(!delta) epoch++
    const state=await evaluate("test.frame("+epoch+","+ ++seq+","+delta+")")
    console.log(JSON.stringify(state))
    assert.deepEqual(state.events.filter(e=>e[0]==="ack"),[["ack",seq]])
    assert.ok(!state.events.some(e=>e[0]==="failed"))
    if(args.includes("--software") && state.backend!=="Canvas 2D")
      assert.match(String(state.adapter),/swiftshader/i)
    await verify(state,delta,1,w,h)
    return state.backend
  }
  let backend=await frame()
  assert.equal(backend,args.includes("--gl")?"WebGL2":"WebGPU")
  assert.ok(requests.includes("/rdp-wasm/rdp_web_bg.wasm"))
  while(backend!=="Canvas 2D"){
    assert.equal(await frame(true),backend)
    const scaled=await evaluate("test.scale(true)")
    assert.equal(scaled.backend,backend)
    await verify(scaled,true,2)
    await evaluate("test.scale(false)")
    for(const [w,h] of [[352,224],[320,208]]){
      const resized=await evaluate("test.resize("+w+","+h+")")
      assert.equal(resized.backend,"")
      const stale=await evaluate("test.frame("+epoch+","+(seq+1)+",true)")
      assert.deepEqual(stale.events,[])
      assert.equal(await frame(false,w,h),backend)
    }
    for(let i=0;i<2;i++){
      const loss=await evaluate("test.lose()")
      console.log("loss",JSON.stringify(loss))
      assert.equal(loss.backend,"")
      assert.equal(loss.events.filter(e=>e[0]==="refresh").length,1)
      assert.ok(!loss.events.some(e=>e[0]==="ack" || e[0]==="failed"))
      const stale=await evaluate("test.frame("+epoch+","+(seq+1)+",true)")
      assert.deepEqual(stale.events,[])
      const next=await frame()
      if(!i) assert.equal(next,backend)
      else {
        assert.equal(next,backend==="WebGPU"?"WebGL2":"Canvas 2D")
        backend=next
      }
    }
  }
  assert.equal(await frame(true),"Canvas 2D")
  await evaluate("test.stop(); window.ready=false")
  assets.delete("/rdp-wasm/rdp_web_bg.wasm")
  await load()
  const missing=await evaluate("test.frame(1,1)")
  console.log("missing wasm",JSON.stringify(missing))
  assert.equal(missing.backend,"Canvas 2D")
  assert.ok(missing.reasons.includes("rdp.noWasm"))
  assert.deepEqual(missing.events.filter(e=>e[0]==="ack"),[["ack",1]])
  await verify(missing,false)
  await evaluate("test.stop()")

  pipe.check()
  assert.deepEqual(exceptions,[])
  console.log("PASS")
}
try { await run() }
finally {
  sessionId=undefined
  try { await pipe.close() }
  finally {
    server.close()
    await removeProfile()
  }
}
