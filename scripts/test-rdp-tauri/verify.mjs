import assert from "node:assert/strict"
import {existsSync} from "node:fs"

// Old two-file replay kits do not contain the cursor verifier.
const cursorModule=new URL("./cursor-verify.mjs",import.meta.url)
const cursor=existsSync(cursorModule)?await import(cursorModule.href):undefined

// Join independent observations by binding, epoch and sequence. A JS status
// message or an IPC slot release is never sufficient evidence of delivery.
export function verify(lines,events,exit,right,{overlap=false,requireNative=false,requireCursor=false,requireCurrentTrace=false}={}){
  assert.ok(!lines.some(line=>/^JS [123] 92(?: |$)/.test(line)),"unexpected RDP session error")
  const has=s=>lines.includes(s)
  const count=prefix=>lines.filter(s=>s.startsWith(prefix)).length
  const only=(s,reason=s)=>{
    assert.equal(lines.filter(l=>l===s).length,1,reason)
    return lines.indexOf(s)
  }
  const stage=n=>lines.indexOf("JS 1 "+n+" 0 0")
  const between=(a,b)=>lines.slice(stage(a)+1,stage(b))
  const geometryOnly=lines.some(s=>/^JS 1 87 [1-9]\d{3,} /.test(s))
  if(requireCurrentTrace)assert.ok(geometryOnly,"stable geometry evidence required")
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
    const evidence=lines.slice(shared,commit)
    const variants=pattern=>[0,1,2].filter(n=>evidence.includes(pattern+" "+key+" "+n))
    const [picture]=variants("PICTURE")
    const [patch]=variants("PATCH")
    const colors=evidence.includes("COLORS "+key+" 61440")
    if(geometryOnly){
      assert.equal(variants("PICTURE").length,Number(colors),"every full paint must match all pixels")
      assert.ok(variants("PATCH").length<=1 && !(colors && patch!==undefined),"ambiguous patch")
    }
    complete.push({id,peer,win,seq:Number(seq),index:i,received,ack,shared,colors,picture,patch})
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
  // Archived traces used a full frame for each geometry change. The current
  // fixture keeps the validated picture on its binding and tests for silence.
  const sizes=[]
  for(const [a,b] of [[6,7],[7,8],[8,17],[16,9]]){
    const block=between(a,b)
    const changes=block.filter(s=>/^(BIND|RESIZE) /.test(s))
    const change=changes.at(-1)
    assert.ok(change,"missing geometry in stage "+a)
    sizes.push(change.split(" ").slice(-2).map(Number))
    if(!geometryOnly || a===6){
      assert.ok(complete.some(f=>f.index>stage(a) && f.index<stage(b) && f.colors &&
        (!geometryOnly || f.picture===0)),"missing full frame in stage "+a)
    }else{
      assert.equal(changes.length,1,"repeated pane geometry in stage "+a)
      const binding=change.split(" ")[1]
      assert.ok(change.startsWith("RESIZE ") && bindings.get(binding)?.win==="1" &&
        bindings.get(binding)?.peer==="1","pure geometry must retain the main binding")
      const geometry=block.filter(s=>s.startsWith("JS 1 87 "))
      assert.equal(geometry.length,1,"one stable geometry sample")
      const [before,after]=geometry[0].split(" ").slice(-2).map(Number)
      assert.ok(a===16?after-before>30*64:before-after>30*64)
      assert.ok(block.includes("JS 1 95 0 0") && block.includes("JS 1 93 0 0"),"geometry input gate")
      const extraFrame=new RegExp("^(SHARED|COMMIT|FENCE|NATIVE) "+binding+" ")
      assert.ok(!block.some(s=>/^(ACK 1 |(?:C_)?REFRESH 1(?: |$)|JS 1 (57|62|78|88|90) |DETACH |REMOVE )/.test(s) ||
        extraFrame.test(s)),
        "pure geometry sent a refresh, ACK or recreated the pane")
      assert.ok(complete.some(f=>f.id===binding && f.received<stage(a) && f.colors),"no pixel-verified desktop to retain")
    }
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
    if(geometryOnly){
      const restored=between(resume,next)
      const canvas=block.filter(s=>s.startsWith("JS 1 58 "))
      if(requireCurrentTrace || canvas.length || count("JS 2 69 ")){
        assert.equal(canvas.length,1,"missing first canvas receipt after bound detach")
        const [prior,seq]=canvas[0].split(" ").slice(-2).map(Number)
        const header=block.filter(s=>s.startsWith("JS 1 78 ") && s.endsWith(" "+seq))
        assert.ok(seq>prior && header.length===1 &&
          only(header[0])<only("JS 1 62 1 "+seq) &&
          only("JS 1 62 1 "+seq)<only(canvas[0]),"missing canvas frame or matching ACK after bound detach")
        only("ACK 1 "+seq,"missing bound-detach Helper ACK")
        if(requireCurrentTrace){
          assert.equal(block.find(s=>s.startsWith("JS 1 62 1 ")),"JS 1 62 1 "+seq,"lost first bound-detach canvas frame")
          assert.ok(only("JS 1 59 "+seq+" 1","missing full bound-detach canvas evidence")<only(canvas[0]))
        }
      }
      assert.equal(block.filter(s=>s==="REFRESH 1").length,1,"bound detach must refresh exactly once")
      assert.ok(!block.some(s=>s.startsWith("JS 1 57 ")),"frontend repeated bound detach refresh")
      assert.equal(restored.filter(s=>s==="REFRESH 1").length,1,"native rebind must refresh exactly once")
      assert.ok(!restored.some(s=>s.startsWith("JS 1 57 ")),"frontend repeated native rebind refresh")
    }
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
  let returnedVersion
  if(guestNative){
    assert.ok(!count("JS 2 81 ") && has("JS 2 80 1 1"))
    for(const b of bindings.values())if(b.win==="2")assert.ok(b.index>ownership,"premature guest binding")
    const first=complete.find(f=>f.peer==="1" && f.win==="2" && f.colors &&
      f.seq>Number(seq) && f.received<denied)
    assert.ok(first,"guest native chain required")
    if(requireCurrentTrace || count("JS 2 69 ")){
      const gate=only("JS 2 69 "+seq+" "+first.seq,"guest preview/native gate")
      assert.ok(ownership<first.shared && first.received<gate && gate<denied,"guest stage 3 order")
    }
    const badLayout=only("VIEW_LAYOUT 2 1","wrong view layout must fail after authorization")
    const badDetach=only("VIEW_DETACH 2","wrong view detach must fail after authorization")
    const refresh=only("JS 2 67 0 0")
    assert.ok(denied<badLayout && badLayout<badDetach && badDetach<refresh && refresh<guestReady)
    const guestFresh=complete.filter(f=>f.peer==="1" && f.win==="2" && f.shared>refresh && f.received<guestReady)
    const repainted=guestFresh.find(f=>f.id===first.id && (geometryOnly?f.patch===1:f.colors) &&
      f.seq>first.seq && has("JS 2 68 "+first.seq+" "+f.seq))
    assert.ok(repainted,"guest binding did not survive wrong view")
    if(geometryOnly){
      returnedVersion=repainted
      assert.equal(guestFresh.length,1,"one real repaint after wrong view")
      assert.ok(!lines.slice(refresh,guestReady).some(s=>/^(REFRESH 1$|JS 2 57 )/.test(s)))
    }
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
  const returnedFrames=complete.filter(f=>f.peer==="1" && f.win==="1" &&
    f.index>returned && f.received<stage(overlap?23:13))
  const firstReturn=returnedFrames[0]
  if(returnedVersion){
    assert.ok(firstReturn?.colors && firstReturn.picture===returnedVersion.patch &&
      firstReturn.seq>returnedVersion.seq,"returned first picture must match guest PATCH version")
  }else assert.ok(returnedFrames.some(f=>f.colors),"missing returned picture")
  if(overlap){
    assert.ok(other.received<stage(20) && stage(20)<ownership && released<stage(21) && guestReady<stage(21) &&
      stage(21)<stage(22) && stage(22)<retired && stage(22)<returned && gone<stage(23) && stage(23)<stage(18),"overlap lifecycle")
    assert.equal([...bindings.values()].filter(b=>b.peer==="2").length,1,"second session rebound")
    assert.ok(!has("DETACH "+other.id) || lines.indexOf("DETACH "+other.id)>stage(18),"early detach")
    let prior=other.seq
    for(const [start,end,serial] of [[21,22,1],[23,18,2]]){
      const candidates=complete.filter(f=>f.id===other.id && f.shared>stage(start) && f.received<stage(end))
      const fresh=candidates.find(f=>(geometryOnly?f.patch===serial:f.colors) && f.seq>prior &&
        f.received<stage(end) && between(start,end).includes("JS 1 63 "+prior+" "+f.seq))
      assert.ok(fresh,"missing fresh frame on retained binding")
      if(geometryOnly){
        assert.equal(candidates.length,1,"one real repaint per split checkpoint")
        assert.ok(!between(start,end).some(s=>/^(REFRESH 2$|JS 1 57 2 )/.test(s)))
      }
      prior=fresh.seq
    }
  }
  assert.ok(!count("JS 1 99 ") && !count("JS 2 99 ") && !count("JS 1 91 "))
  assert.ok(!lines.some(s=>/^JS [12] (88|89) /.test(s)),"unexpected remote resize or presentation payload")
  const instrumented=lines.some(s=>/^(C_|JS \d+ \d{3,} )/.test(s))
  assert.equal(instrumented,requireCursor,"cursor probe mode mismatch")
  if(requireCursor){
    assert.ok(cursor,"cursor verifier missing")
    cursor.verifyCursor(lines,{bindings,windows,complete,overlap,stage,ownership,released,returned,retired,guestReady,denied,
      geometryOnly})
  }
  console.log("Uncovered input observed at helper pipe:",count("INPUT ")>0)
}
