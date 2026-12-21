// Windows x64, fresh PowerShell, Python >= 3.13, Node >= 24.
// . ./scripts/rdp-env.ps1
// node scripts/test-rdp-tauri.mjs
// Optional RDP_TAURI_TMP = a new external short path named rdp-tauri-*.
// --rebuild reuses ONLY this probe's private Rust snapshot and caches.
// --run reuses its compiled host. Both modes rebuild Go and the peer.
// --overlap keeps the second session bound while the first changes windows.
// --require-native forbids a canvas-only guest even on an older server.
// --require-cursor implies --require-native and needs a cursor-instrumented host.
// --native-cycle pairs canvas-only with strict recovery on one fresh overlap build.
import {execFileSync} from "node:child_process"
import {randomUUID} from "node:crypto"
import {fileURLToPath} from "node:url"
import {basename,join,resolve} from "node:path"
import {readFileSync} from "node:fs"
import assert from "node:assert/strict"

const root=resolve(fileURLToPath(new URL("../",import.meta.url)))
const work=resolve(process.env.RDP_TAURI_TMP || "D:/rdp-tauri-"+randomUUID().slice(0,8))
assert.ok(process.platform==="win32" && process.arch==="x64" && process.env.CARGO_HOME)
assert.ok(/^rdp-tauri-[a-zA-Z0-9-]+$/.test(basename(work)) && !/\s/.test(work))
const args=process.argv.slice(2)
const mode=args.find(a=>["--fresh","--rebuild","--run"].includes(a))??"--fresh"
assert.ok(args.every(a=>[mode,"--overlap","--require-native","--require-cursor","--native-cycle"].includes(a)))
const cursor=args.includes("--require-cursor")
const cycle=args.includes("--native-cycle")
if(cycle)assert.ok(mode==="--fresh" && cursor && args.includes("--overlap"),
  "AT-12 requires a fresh --overlap --require-cursor build")
const env={...process.env,RDP_TAURI_TMP:work,CARGO_NET_OFFLINE:"true",
  PROBE_NATIVE_CYCLE:cycle?"1":"0",
  PROBE_OVERLAP:args.includes("--overlap")?"1":"0",PROBE_REQUIRE_NATIVE:cursor||args.includes("--require-native")?"1":"0",
  PROBE_CURSOR:cursor?"1":"0",VITE_RDP_PROBE_CURSOR:cursor?"1":"0",
  npm_config_offline:"true",npm_config_update_notifier:"false"}
function run(name){
  const file=join(root,"scripts/test-rdp-tauri",name)
  const python=name.endsWith(".py")
  try{
    execFileSync(python?"python":process.execPath,python?["-I","-B",file]:[file],
      {env,cwd:root,windowsHide:true,stdio:"inherit"})
  }catch{
    console.error("Probe step failed",name)
    process.exit(1)
  }
}
if(mode==="--fresh") run("build.py")
assert.equal(readFileSync(join(work,"probe-root"),"utf8"),root)
env.TEMP=env.TMP=work
if(mode!=="--run"){
  run("bundle.mjs")
  run("compile.py")
}
run("run.mjs")
