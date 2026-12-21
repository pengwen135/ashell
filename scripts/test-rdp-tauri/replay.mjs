// Mutate in memory only. The original trace must pass before any negative check.
import assert from "node:assert/strict"
import {readFileSync} from "node:fs"
import {verify} from "./verify.mjs"

const {lines,events,right,exit,options,cleaned}=JSON.parse(readFileSync(process.argv[2],"utf8"))
const flags=process.argv.slice(3)
// Legacy two-file traces predate the cleanup field. Strict cursor replay requires it.
if(cleaned!==undefined || options?.requireCursor)assert.equal(cleaned,true,"session cleanup not confirmed")
assert.ok(flags.every(flag=>flag==="--require-cursor"),"unexpected replay option")
if(flags.includes("--require-cursor")){
  assert.equal(options?.requireCursor,true,"cursor evidence required")
  assert.equal(options.requireNative,true,"strict native evidence required")
}
const check=(trace,flags=options)=>verify(trace,new Set(events),exit,new Set(right),flags)
check(lines)
// A resize can remove a binding before its first frame. Start with the
// verified presentations and resolve their owners via the binding ID.
const bindings=new Map()
const frames=[]
for(const [index,line] of lines.entries()){
  const [kind,id,a,b]=line.split(" ")
  if(kind==="BIND")bindings.set(id,{peer:a,win:b})
  if(kind==="NATIVE")frames.push({...bindings.get(id),id,epoch:a,seq:b,index})
}
const second=frames.filter(f=>f.peer==="2" && f.win==="1")
const stage=n=>lines.indexOf("JS 1 "+n+" 0 0")
function reject(label,original,replacement,pattern){
  const copy=lines.slice()
  const i=copy.indexOf(original)
  assert.ok(i>=0,label)
  copy.splice(i,1,...replacement)
  assert.throws(()=>check(copy),{code:"ERR_ASSERTION",message:pattern},label)
  console.log("Rejected",label)
}
for(const [start,end] of options.overlap?[[21,22],[23,18]]:[[17,18]]){
  const frame=second.find(f=>f.index>stage(start) && f.index<stage(end))
  assert.ok(frame,"missing second peer presentation in stage "+start)
  const {epoch,seq}=frame
  console.log("Second peer stage",start,"binding",frame.id,"frame",epoch,seq)
  const ack="ACK 2 "+seq
  reject("wrong WebView","JS 1 96 "+epoch+" "+seq,["JS 2 96 "+epoch+" "+seq],/wrong window/)
  reject("missing ACK",ack,[],/IPC ACK/)
  reject("duplicate ACK",ack,[ack,ack],/IPC ACK/)
  reject("foreign ACK",ack,["ACK 1 "+seq],/IPC ACK|canvas ACK/)
}
const collision=second.find(f=>lines.includes("JS 1 90 "+f.epoch+" "+f.seq))
if(collision){
  const pair=collision.epoch+" "+collision.seq
  reject("same epoch and sequence on wrong peer","JS 1 96 "+pair,["JS 1 90 "+pair],/wrong window/)
}
reject("relogin","LOGIN 2",["LOGIN 2","LOGIN 2"],/login count/)
if(lines.includes("JS 2 84 0 1")){
  assert.throws(()=>check(lines,{...options,requireNative:true}),/nativeWindow=true required/)
  console.log("Rejected canvas when native required")
}else{
  const firstSeq=lines.find(s=>s.startsWith("JS 2 68 ")).split(" ")[3]
  const frame=frames.find(f=>f.peer==="1" && f.win==="2" && f.seq===firstSeq)
  assert.ok(frame,"missing guest presentation before wrong-view probe")
  const {id:guest,epoch,seq}=frame
  console.log("Guest binding",guest,"frame",epoch,seq)
  const key=guest+" "+epoch+" "+seq
  const notification="JS 2 90 "+epoch+" "+seq
  const ack="ACK 1 "+seq
  reject("guest notification to main",notification,["JS 1 90 "+epoch+" "+seq],/wrong window/)
  reject("guest WS pixels",notification,[notification,"JS 2 78 "+epoch+" "+seq],/duplicated on WebSocket/)
  reject("guest canvas ACK",notification,[notification,"JS 2 62 1 "+seq],/canvas ACK/)
  reject("missing guest ACK",ack,[],/IPC ACK/)
  reject("duplicate guest ACK",ack,[ack,ack],/IPC ACK/)
  reject("guest shared frame missing",lines.find(s=>s.startsWith("SHARED "+key+" ")),[],/shared frame/)
  reject("guest scene leaked",lines.find(s=>s.startsWith("SCENE_GONE 2 ")),[],/scene not released/)
  for(const kind of ["COMMIT","FENCE"])reject("missing guest "+kind,kind+" "+key,[],new RegExp(kind))
  reject("missing preview ACK",lines.find(s=>s.startsWith("JS 2 62 1 ")),[],/JS 2 62/)
  reject("missing ownership token","JS 2 61 1 1",["JS 2 61 1 0"],/JS 2 61/)
  reject("source confused with authorization","UNAUTHORIZED 2",["SOURCE_LAYOUT 2 1"],/authorization rejection/)
  reject("invalid source accepted","SOURCE_DETACH 3",[],/invalid source/)
  reject("wrong view layout accepted","VIEW_LAYOUT 2 1",[],/wrong view layout/)
  reject("wrong view detach accepted","VIEW_DETACH 2",[],/wrong view detach/)
  reject("guest visual leaked","REMOVE "+guest,[],/live or multiply removed/)
}
if(options?.requireCursor){
  const {rejectCursorMutations}=await import("./cursor-replay.mjs")
  rejectCursorMutations(lines,check,options)
}
console.log("Replay PASS")
