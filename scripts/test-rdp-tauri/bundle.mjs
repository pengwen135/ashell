import {build} from "vite"
import vue from "@vitejs/plugin-vue"
import {fileURLToPath} from "node:url"
import {join,resolve} from "node:path"
import {copyFileSync,mkdirSync,readFileSync} from "node:fs"
import assert from "node:assert/strict"

const root=fileURLToPath(new URL(".",import.meta.url))
const repo=resolve(root,"../..")
const work=resolve(process.env.RDP_TAURI_TMP)
assert.equal(readFileSync(join(work,"probe-root"),"utf8"),repo)
const dist=join(work,"dist")
const wasm=process.env.RDP_UI_WASM || "D:/tools/ashell-rdp-build/ops/latest/public/rdp-wasm"
mkdirSync(join(dist,"rdp-wasm"),{recursive:true})
for(const file of ["rdp_web.js","rdp_web_bg.wasm"])
  copyFileSync(join(wasm,file),join(dist,"rdp-wasm",file))

// The production popup constructor creates a visible, centered window.
// Substitute only that creation step. Tauri events, rendezvous, handover,
// control credentials, native invokes, RdpView and RdpScreen are unchanged.
let replaced=false,observed=false
await build({root,configFile:false,envFile:false,publicDir:false,cacheDir:join(work,"vite"),
  resolve:{alias:{"@":join(repo,"src")}},logLevel:"error",
  plugins:[vue(),{name:"cloaked-guest",enforce:"pre",transform(source,id){
    if(id.replaceAll("\\","/").endsWith("/src/components/RdpScreen.vue")){
      // Observe the actual gate at the pointer handler, including when
      // Windows cannot focus the background document. Never change its result.
      const start="function pointer(e: PointerEvent | WheelEvent) {"
      assert.ok(source.includes(start) && source.includes("pane.covered"))
      observed=true
      return source.replace(start,start+'\n  if (e.type==="wheel") window.dispatchEvent(new CustomEvent("probe-gate",{detail:[pane.covered,props.obstructed,props.active,shown.value,ready.value,enabled()]}))')
    }
    if(!id.replaceAll("\\","/").endsWith("/src/utils/newWindow.ts"))return
    const start=source.indexOf('const child = new WebviewWindow("ashell-rdp-"')
    const end=source.indexOf("hello.onmessage =",start)
    assert.ok(start>0 && end>start && source.slice(start,end).includes("center: true"))
    replaced=true
    return source.slice(0,start)+
      'const child = {label:"ashell-rdp-"+rendezvous,emitTo:(...args)=>import("@tauri-apps/api/event").then(e=>e.emitTo(...args))};\n'+
      'void import("@tauri-apps/api/core").then(e=>e.invoke("guest",{rendezvous})).catch(()=>finish(false));\n'+
      source.slice(end)
  }}],build:{outDir:dist,emptyOutDir:false,write:true,rollupOptions:{output:{
    entryFileNames:"probe.js",chunkFileNames:"chunk-[name].js",assetFileNames:"[name][extname]"}}}})
assert.ok(replaced && observed)
