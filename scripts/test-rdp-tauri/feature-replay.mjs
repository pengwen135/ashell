// Run on copies of the two session JSON files. No host, SDK or network required.
import assert from "node:assert/strict"
import {createHash} from "node:crypto"
import {readFileSync} from "node:fs"
import {verifyPair} from "./feature-verify.mjs"

assert.equal(process.argv.length,4,"expected off.json restored.json")
const [off,on]=process.argv.slice(2).map(path=>JSON.parse(readFileSync(path,"utf8")))
for(const [key,name] of [["verifier","verify"],["cursorVerifier","cursor-verify"],["featureVerifier","feature-verify"]]){
  const file=readFileSync(new URL("./"+name+".mjs",import.meta.url))
  assert.equal(off.sha256[key],createHash("sha256").update(file).digest("hex"),"replay verifier version")
}
verifyPair(off,on)

function reject(label,change,reason){
  const pair=structuredClone([off,on])
  change(...pair)
  assert.throws(()=>verifyPair(...pair),{code:"ERR_ASSERTION",message:reason},label)
  console.log("Rejected",label)
}
function replace(record,pattern,...replacement){
  const index=record.lines.findIndex(s=>pattern.test(s))
  assert.ok(index>=0,"missing mutation target "+pattern)
  record.lines.splice(index,1,...replacement)
}
for(const key of ["host","bundle","dist","helper","peer","runtime","sdk","observedCursor"]){
  reject("changed "+key,(_,r)=>{
    const value=r.sha256[key]
    r.sha256[key]=(value[0]==="0"?"1":"0")+value.slice(1)
  },/different frozen artifacts/)
}
reject("mixed runs",(l,r)=>{r.feature.id=l.feature.id+"x"},/different cycle/)
reject("off variable absent",r=>{r.feature.native=null},/native environment/)
reject("explicit enable instead of removal",(_,r)=>{r.feature.native="1"},/native environment/)
reject("profile left behind",r=>{r.feature.cleaned=false},/session cleanup/)
reject("lease left behind",(_,r)=>{r.feature.resourcesClear=false},/lease or scratch/)
reject("peer failure",r=>{r.right.push("FAILED")},/peer failure/)
reject("guest advertised native",r=>replace(r,/^JS 2 64 /,"JS 2 64 1 1"),/native capability/)
reject("native renderer advertised",r=>replace(r,/^JS 1 80 /,"JS 1 80 1 1"),/native capability/)
for(const line of ["BIND 1 1 1 256 240","NATIVE 1 1 1","C_FENCE 1 1 1 1 1 0","C_FOCUS 2","INPUT 1 0"])
  reject(line,r=>r.lines.push(line),/forbidden native/)
for(const line of ["JS 1 89 0 0","JS 2 88 800 600","JS 1 90 1 1","JS 2 212 1 1","JS 1 98 0 0"])
  reject(line,r=>r.lines.push(line),/native feedback/)
reject("relogin",r=>r.lines.push("LOGIN 2"),/duplicate LOGIN/)
reject("guest not cloaked",r=>replace(r,/^CLOAK 2$/),/CLOAK 2/)
reject("lost ownership",r=>replace(r,/^JS 2 61 1 1$/),/JS 2 61/)
reject("no canvas context",r=>replace(r,/^JS 1 30 /,"JS 1 30 0 1"),/actual canvas context/)
reject("missing canvas refresh",r=>{
  r.lines=r.lines.filter(s=>!s.startsWith("JS 1 35 1 "))
},/canvas refresh request/)
reject("missing Helper refresh",r=>{
  r.lines=r.lines.filter(s=>s!=="C_REFRESH 2 0")
},/refresh did not reach Helper/)
for(const [line,reason] of [["JS 1 35 1 ",/extra canvas refresh request/],["C_REFRESH 1 0",/extra Helper refresh/]]){
  reject("duplicate after canvas ACK "+line,r=>{
    const report=r.lines.findIndex(s=>s.startsWith("JS 1 38 "))
    const request=r.lines.find(s=>s.startsWith(line))
    assert.ok(report>=0 && request)
    r.lines.splice(report,0,request)
  },reason)
}
for(const [w,p] of [[1,1],[1,2],[2,1]]){
  const seq=off.lines.find(s=>s.startsWith("JS "+w+" "+(37+p)+" ")).split(" ")[4]
  const ack="ACK "+p+" "+seq
  const tag=" window "+w+" peer "+p
  reject("missing WS frame"+tag,r=>replace(r,new RegExp("^JS "+w+" "+(77+p)+" \\d+ "+seq+"$")),/canvas header/)
  reject("missing canvas ACK"+tag,r=>replace(r,new RegExp("^JS "+w+" 62 "+p+" "+seq+"$")),/duplicate JS .* 62 /)
  reject("duplicate IPC ACK"+tag,r=>r.lines.push(ack),/duplicate ACK/)
  reject("foreign IPC ACK"+tag,r=>replace(r,new RegExp("^"+ack+"$"),"ACK "+(3-p)+" "+seq),/duplicate ACK/)
}
reject("restoration without strict cursor",(_,r)=>{r.options.requireCursor=false},/strict restoration/)
reject("restoration fell back to canvas",(l,r)=>{r.lines=l.lines},/nativeWindow=true required/)
console.log("AT-12 pair replay PASS. Run the strict cursor replay separately on the restored trace.")
