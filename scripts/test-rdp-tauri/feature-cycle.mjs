// Fresh, cursor-instrumented AT-12 build. The host gets a new environment on each launch.
import assert from "node:assert/strict"
import {createHash,randomUUID} from "node:crypto"
import {mkdtempSync,readFileSync,readdirSync,rmSync} from "node:fs"
import {join} from "node:path"
import {buildPeers} from "./peer.mjs"
import {verifyOff,verifyPair} from "./feature-verify.mjs"

const hash=data=>createHash("sha256").update(data).digest("hex")
const digest=file=>hash(readFileSync(file))
function tree(root){
  const files=[]
  function visit(path){
    for(const entry of readdirSync(join(root,path),{withFileTypes:true}).sort((a,b)=>a.name.localeCompare(b.name))){
      const name=join(path,entry.name)
      if(entry.isDirectory())visit(name)
      else{
        assert.ok(entry.isFile(),"unexpected link in fixture")
        files.push([name,digest(join(root,name))])
      }
    }
  }
  visit("")
  assert.ok(files.length)
  return hash(JSON.stringify(files))
}

export async function runCycle(work,probe){
  for(const name of ["PROBE_CURSOR","PROBE_REQUIRE_NATIVE","PROBE_OVERLAP","VITE_RDP_PROBE_CURSOR"])
    assert.equal(process.env[name],"1","AT-12 needs the strict overlap probe")
  const id=randomUUID()
  const root=mkdtempSync(join(work,"feature-"))
  try{
    const bin=buildPeers(join(root,"loop"))
    const sdk=process.env.RDP_UI_SDK || "D:/tools/ashell-rdp-build/loopback"
    const artifacts=()=>({
      host:digest(join(work,"target/debug/rdp-probe.exe")),
      manifest:digest(join(work,"src-tauri/Cargo.toml")),lock:digest(join(work,"src-tauri/Cargo.lock")),
      bundle:digest(join(work,"dist/probe.js")),dist:tree(join(work,"dist")),
      helper:digest(join(bin,"ashell-rdp.exe")),peer:digest(join(bin,"peer.exe")),runtime:tree(bin),
      sdk:digest(join(sdk,"manifest.json")),settings:digest(join(sdk,"build/CMakeCache.txt")),
      observedNative:digest(join(work,"src-tauri/src/service/rdp/native.rs")),
      observedWin:digest(join(work,"src-tauri/src/service/rdp/native/win.rs")),
      observedCursor:digest(join(work,"src-tauri/src/service/rdp/native/cursor.rs")),
      cursorVerifier:digest(new URL("./cursor-verify.mjs",import.meta.url)),
      verifier:digest(new URL("./verify.mjs",import.meta.url)),
      featureVerifier:digest(new URL("./feature-verify.mjs",import.meta.url))
    })
    const frozen=artifacts()
    function snapshot(){
      assert.deepEqual(artifacts(),frozen,"AT-12 input changed")
      return frozen
    }
    const records=[]
    for(const phase of ["off","restored"]){
      console.log("AT-12",id,phase)
      const path=await probe({phase,id,bin,snapshot,verifyOff})
      records.push(JSON.parse(readFileSync(path,"utf8")))
    }
    assert.ok(!process.exitCode,"AT-12 phase failed")
    verifyPair(...records)
  }finally{
    rmSync(root,{recursive:true,maxRetries:12,retryDelay:300})
  }
  console.log("PASS AT-12 native off and strict restoration",id)
}
