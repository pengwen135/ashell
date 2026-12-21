import assert from "node:assert/strict"
import {existsSync} from "node:fs"

// Old two-file replay kits do not contain the cursor verifier.
const cursorModule=new URL("./cursor-verify.mjs",import.meta.url)
const cursor=existsSync(cursorModule)?await import(cursorModule.href):undefined

// Join independent observations by binding, epoch and sequence. A JS status
// message or an IPC slot release is never sufficient evidence of delivery.
export function verify(lines,events,exit,right,{overlap=false,requireNative=false,requireCursor=false}={}){
  const has=s=>lines.includes(s)
  const count=prefix=>lines.filter(s=>s.startsWith(prefix)).length
  const only=(s,reason=s)=>{
    assert.equal(lines.filter(l=>l===s).length,1,reason)
    return lines.indexOf(s)
  }
  const stage=n=>lines.indexOf("JS 1 "+n+" 0 0")
  const between=(a,b)=>lines.slice(stage(a)+1,stage(b))
  const guestNative=has("JS 2 84 1 1")
  if(requireNative || requireCursor)assert.ok(guestNative,"nativeWindow=true required on guest")
  for(const win of [1,2]) {
    only("JS "+win+" 64 "+Number(overlap)+" "+Number(guestNative),"scenario or nativeWindow mismatch")
    assert.ok(only("CLOAK "+win)<only("DESTROY "+win))
  }
  for(const peer of [1,2]){
    only("LOGIN "+peer,"unexpected helper login count")
    only("ATTACH "+peer+" 0")
  }
  only("ATTACH 1 1")
  assert.equal(count("ATTACH "),3)
  assert.equal(count("LOGIN "),2)
  const bindings=new Map()
  const windows=new Map()
  for(const [index,line] of lines.entries()){
    if(!line.startsWith("BIND "))continue
    const [,id,peer,win]=line.split(" ")
    assert.ok(!bindings.has(id) && ["1","2"].includes(peer) && ["1","2"].includes(win))
    assert.ok(win==="1" || peer==="1" && guestNative,"unexpected guest binding")
    const end=only("REMOVE "+id,"live or multiply removed pane")
    assert.ok(index<end)
    if(guestNative){
      const pane=lines.find(s=>s.startsWith("PANE "+id+" "))
      assert.ok(pane && only(pane)>index && lines.indexOf(pane)<end,"missing installed pane")
      const serial=pane.split(" ")[2]
      if(windows.has(win))assert.equal(windows.get(win),serial,"window instance changed")
      windows.set(win,serial)
      const removed=only("SCENE_GONE "+win+" "+serial+" 1","scene not released on destruction")
      assert.ok(end<removed && removed<lines.indexOf("DESTROY "+win),"scene lifetime")
    }
    bindings.set(id,{peer,win,index,end})
  }
  if(guestNative){
    assert.equal(windows.size,2,"two native windows required")
    assert.notEqual(windows.get("1"),windows.get("2"),"shared window identity")
    assert.equal(count("PANE "),bindings.size)
  }
  const complete=[]
  for(const [i,line] of lines.entries()){
    if(!line.startsWith("NATIVE "))continue
    const key=line.slice(7)
    const [id,epoch,seq]=key.split(" ")
    const shared=lines.findIndex(s=>s.startsWith("SHARED "+key+" "))
    assert.equal(count("SHARED "+key+" "),1,"missing or duplicate shared frame")
    const binding=bindings.get(id)
    assert.ok(binding,"unbound native frame")
    const {peer,win}=binding
    const commit=only("COMMIT "+key)
    const fence=only("FENCE "+key)
    const ack=only("ACK "+peer+" "+seq,"missing or duplicate IPC ACK")
    const received=only("JS "+win+(peer==="2"?" 96 ":" 90 ")+epoch+" "+seq,"wrong window or peer presentation")
    assert.ok(!lines.some(s=>s.match(/^JS [12] /) && s.slice(5)===(peer==="2"?"79 ":"78 ")+epoch+" "+seq),"native frame duplicated on WebSocket")
    assert.ok(!lines.some(s=>s.endsWith(" 62 "+peer+" "+seq) && s.startsWith("JS ")),"canvas ACK on native frame")
    assert.ok(binding.index<shared && shared<commit && commit<fence && fence<i && i<binding.end &&
      fence<ack && received>i,"native delivery order")
    if(guestNative)assert.ok(lines.findIndex(s=>s.startsWith("PANE "+id+" "))<shared,"frame before pane")
    complete.push({id,peer,win,seq:Number(seq),index:i,received,ack,shared,
      colors:lines.slice(shared,commit).includes("COLORS "+key+" 61440")})
  }
  console.log("Correlated shared frame → DComp → GPU completion → IPC ACK + WebView",complete.length)
  for(const peer of [events,right])
    assert.ok(peer.has("NLA") && peer.has("CONNECTED") && peer.has("PAINT") && peer.has("EXIT") && !peer.has("FAILED"))
  assert.ok(has("CLOAK 1") && has("PROBE") && has("JS 1 80 1 1") && !has("SOURCE_FAILED"))
  assert.equal(exit,0)
  assert.ok(has("FINISH 1") && has("DESTROY 1"))
  assert.equal(complete.length,lines.filter(s=>/^JS \d+ (90|96) /.test(s)).length,"uncorrelated native notification")
  assert.equal(new Set(complete.map(f=>f.peer+" "+f.seq)).size,complete.length,"reused native ACK")
  assert.ok(lines.some(s=>/^JS 1 82 \d+ 0$/.test(s)),"initial canvas ACK")
  // Shrinking a viewport can briefly clip the old picture. Production
  // detaches the pane in that case, then creates a smaller replacement.
  const sizes=[]
  for(const [a,b] of [[6,7],[7,8],[8,17],[16,9]]){
    const change=between(a,b).filter(s=>/^(BIND|RESIZE) /.test(s)).at(-1)
    assert.ok(change,"missing geometry in stage "+a)
    sizes.push(change.split(" ").slice(-2).map(Number))
    assert.ok(complete.some(f=>f.index>stage(a) && f.index<stage(b) && f.colors),"missing full frame in stage "+a)
  }
  assert.ok(sizes[0][0]>sizes[1][0] && sizes[1][0]>sizes[2][0])
  assert.deepEqual(sizes[1],sizes[3])
  const left=complete.findLast(f=>f.peer==="1" && f.index<stage(17))
  const other=complete.find(f=>f.peer==="2" && f.win==="1" && f.index>stage(17) && f.index<stage(18) && f.colors)
  assert.ok(other && left.id!==other.id && count("JS 1 97 ")===1)
  assert.ok(!between(8,overlap?20:16).includes("REMOVE "+left.id))
  assert.ok(between(18,16).includes("REMOVE "+other.id))
  for(const [covered,resume,next] of [[9,10,11],[11,15,12]]){
    const block=between(covered,resume)
    assert.ok(block.some(s=>s.startsWith("DETACH ")) && block.some(s=>s.startsWith("REMOVE ")))
    assert.ok(block.some(s=>/^JS 1 94 [01] 0$/.test(s)) && !block.some(s=>s.startsWith("INPUT ")))
    assert.ok(block.some(s=>/^JS 1 95 [123] 0$/.test(s)))
    assert.ok(complete.some(f=>f.index>stage(resume) && f.index<stage(next) && f.colors))
    assert.ok(between(resume,next).some(s=>s.startsWith("JS 1 95 0 ")))
  }
  const guestReady=only("JS 2 4 0 0"),gone=only("DESTROY 2")
  const ownership=only("JS 2 61 1 1"),returned=only("JS 1 61 1 1")
  const released=only("JS 1 61 0 0"),retired=only("JS 2 61 0 0")
  assert.ok(released<returned && guestReady<retired && retired<gone,"ownership retirement")
  const preview=lines.find(s=>/^JS 2 60 [123] [1-9]\d*$/.test(s))
  assert.ok(preview && count("JS 2 60 ")===1,"one full canvas preview")
  const seq=preview.split(" ").at(-1)
  const header=lines.findIndex(s=>s.startsWith("JS 2 78 ") && s.endsWith(" "+seq))
  const receipt=only("JS 2 62 1 "+seq)
  assert.ok(only("JS 2 83 1 1")<header && header<lines.indexOf(preview) && lines.indexOf(preview)<receipt &&
    receipt<ownership && ownership<guestReady && guestReady<gone && guestReady<returned)
  only("JS 2 84 "+Number(guestNative)+" 1")
  // Archived main-only probes rejected the guest at the source check.
  const legacy=!guestNative && has("DENIED 1")
  const denied=only(legacy?"DENIED 1":"UNAUTHORIZED 2","missing authorization rejection")
  assert.ok(denied>ownership && denied<guestReady,"authorization check outside guest lifetime")
  if(legacy)assert.equal(count("DENIED "),1)
  else {
    const invalid=only("SOURCE_LAYOUT 3 1","invalid source must reject valid layout")
    const detach=only("SOURCE_DETACH 3","invalid source must reject detach")
    assert.ok(only("CLOAK 3")<invalid && invalid<detach && detach<only("JS 3 66 0 0") &&
      only("JS 3 66 0 0")<only("DESTROY 3") && only("DESTROY 3")<stage(2))
    assert.equal(count("SOURCE_LAYOUT ")+count("SOURCE_DETACH "),2,"unexpected source rejection")
    assert.equal(count("UNAUTHORIZED "),1,"unexpected authorization rejection")
  }
  assert.equal(count("JS 2 91 "),0,"unexpected guest fallback")
  if(count("JS 2 65 ")){
    const drop=only("JS 2 65 0 0")
    assert.ok(guestNative && guestReady<drop && drop<retired,"unexpected handover fallback")
  }
  if(guestNative){
    assert.ok(!count("JS 2 81 ") && has("JS 2 80 1 1"))
    for(const b of bindings.values())if(b.win==="2")assert.ok(b.index>ownership,"premature guest binding")
    const first=complete.find(f=>f.peer==="1" && f.win==="2" && f.colors &&
      f.seq>Number(seq) && f.received<denied)
    assert.ok(first,"guest native chain required")
    const badLayout=only("VIEW_LAYOUT 2 1","wrong view layout must fail after authorization")
    const badDetach=only("VIEW_DETACH 2","wrong view detach must fail after authorization")
    const refresh=only("JS 2 67 0 0")
    assert.ok(denied<badLayout && badLayout<badDetach && badDetach<refresh && refresh<guestReady)
    assert.ok(complete.some(f=>f.id===first.id && f.colors && f.shared>refresh && f.received<guestReady &&
      f.seq>first.seq && has("JS 2 68 "+first.seq+" "+f.seq)),"guest binding did not survive wrong view")
    assert.ok(bindings.get(first.id).end>guestReady && bindings.get(first.id).end<gone,"guest visual removal")
  }else{
    assert.equal(count("JS 2 90 "),0)
    const canvas=lines.find(s=>/^JS 2 81 [123] [1-9]\d*$/.test(s))
    assert.ok(canvas && lines.indexOf(canvas)>ownership,"guest canvas")
    const frame=canvas.split(" ").at(-1)
    const frameIndex=lines.findIndex(s=>s.startsWith("JS 2 78 ") && s.endsWith(" "+frame))
    const ack=only("JS 2 62 1 "+frame)
    assert.ok(Number(frame)>Number(seq) && ownership<frameIndex && frameIndex<ack && ack<lines.indexOf(canvas) &&
      lines.indexOf(canvas)<denied && only("ACK 1 "+frame)>frameIndex,"guest post-ownership canvas frame and ACK")
  }
  assert.ok(complete.some(f=>f.peer==="1" && f.win==="1" && f.index>returned && f.index<stage(overlap?23:13) && f.colors))
  if(overlap){
    assert.ok(other.received<stage(20) && stage(20)<ownership && released<stage(21) && guestReady<stage(21) &&
      stage(21)<stage(22) && stage(22)<retired && stage(22)<returned && gone<stage(23) && stage(23)<stage(18),"overlap lifecycle")
    assert.equal([...bindings.values()].filter(b=>b.peer==="2").length,1,"second session rebound")
    assert.ok(!has("DETACH "+other.id) || lines.indexOf("DETACH "+other.id)>stage(18),"early detach")
    let prior=other.seq
    for(const [start,end] of [[21,22],[23,18]]){
      const fresh=complete.find(f=>f.id===other.id && f.colors && f.seq>prior && f.shared>stage(start) &&
        f.received<stage(end) && between(start,end).includes("JS 1 63 "+prior+" "+f.seq))
      assert.ok(fresh,"missing fresh frame on retained binding")
      prior=fresh.seq
    }
  }
  assert.ok(!count("JS 1 99 ") && !count("JS 2 99 ") && !count("JS 1 91 "))
  const instrumented=lines.some(s=>/^(C_|JS \d+ \d{3,} )/.test(s))
  assert.equal(instrumented,requireCursor,"cursor probe mode mismatch")
  if(requireCursor){
    assert.ok(cursor,"cursor verifier missing")
    cursor.verifyCursor(lines,{bindings,windows,complete,overlap,stage,ownership,released,returned,retired,guestReady,denied})
  }
  console.log("Uncovered input observed at helper pipe:",count("INPUT ")>0)
}
