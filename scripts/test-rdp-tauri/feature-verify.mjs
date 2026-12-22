import assert from "node:assert/strict"
import {verify} from "./verify.mjs"

export function verifyOff(lines,events,exit,right){
  assert.equal(exit,0,"canvas host exit")
  for(const peer of [events,right]){
    for(const kind of ["NLA","CONNECTED","PAINT","EXIT"])assert.ok(peer.has(kind),"loopback peer "+kind)
    assert.ok(!peer.has("FAILED"),"peer failure")
  }
  const one=s=>{
    const i=lines.indexOf(s)
    assert.ok(i>=0 && lines.lastIndexOf(s)===i,"missing or duplicate "+s)
    return i
  }
  const stage=(n,w=1)=>one("JS "+w+" "+n+" 0 0")
  const ordered=(...positions)=>assert.ok(positions.every((p,i)=>p>=0 && (!i || p>positions[i-1])),
    "canvas lifecycle order")
  const count=prefix=>lines.filter(s=>s.startsWith(prefix)).length
  for(const line of lines){
    // SCENE_GONE can be emitted for the registered main window even with no panes.
    assert.ok(!/^(BIND|PANE|REMOVE|DETACH|RESIZE|REQUEST|VIEW|SHARED|COLORS|COMMIT|UPLOAD|FENCE|NATIVE|PROBE|INPUT|SOURCE_FAILED|CLOAK_FAILED|C_(?!REFRESH ))/.test(line),
      "forbidden native activity, input or focus")
    if(line.startsWith("SCENE_GONE "))assert.match(line,/^SCENE_GONE [12] \d+ 1$/)
    if(line.startsWith("JS ")){
      const [,w,raw]=line.split(" "),code=Number(raw)
      assert.ok(![65,88,89,90,91,92,93,94,96,98,99].includes(code) &&
        (code<100 || [100,511,512,611,612,613,621].includes(code)),"native feedback or page error")
      if(code===64 || code===80)assert.ok(line==="JS "+w+" "+code+" 1 0","native capability")
    }
  }
  for(const w of [1,2]){
    ordered(one("CLOAK "+w),one("JS "+w+" 100 1 0"),one("JS "+w+" 64 1 0"),
      one("JS "+w+" 80 1 0"),one("JS "+w+" 29 1 1"),one("DESTROY "+w))
    // Login is written asynchronously after validated attach.
    one("LOGIN "+w)
    one("ATTACH "+w+" 0")
  }
  assert.equal(count("LOGIN "),2,"login count")
  assert.equal(count("ATTACH "),3,"attach count")
  ordered(one("CLOAK 3"),one("SOURCE_LAYOUT 3 1"),one("SOURCE_DETACH 3"),stage(66,3),one("DESTROY 3"),stage(2))
  assert.equal(count("SOURCE_LAYOUT ")+count("SOURCE_DETACH "),2)
  assert.equal(count("UNAUTHORIZED "),1)
  const active=one("JS 2 61 1 1"),ready=stage(4,2),release=one("JS 1 61 0 0")
  const retired=one("JS 2 61 0 0"),returned=one("JS 1 61 1 1")
  assert.equal(count("JS 1 61 ")+count("JS 2 61 "),4,"ownership changes")
  // The JS attach marker and the Rust socket handler run on independent queues.
  ordered(stage(20),one("ATTACH 1 1"),stage(511,2))
  ordered(stage(2),stage(6),stage(32),stage(17),stage(20),one("JS 2 84 0 1"),one("JS 2 83 1 1"),
    stage(511,2),active,stage(34,2),one("UNAUTHORIZED 2"),ready,stage(21),
    stage(22),stage(512),returned,stage(33),stage(23),stage(18),stage(13),stage(14),one("FINISH 1"),one("DESTROY 1"))
  ordered(stage(20),release,stage(21))
  ordered(stage(22),retired,one("DESTROY 2"),stage(33))
  ordered(stage(17),one("LOGIN 2"),stage(20))
  const frames=[]
  for(const [index,line] of lines.entries()){
    if(!/^JS [12] 3[01] /.test(line))continue
    assert.match(line,/^JS [12] 3[01] [123] [1-9]\d*$/,"actual canvas context")
    const [,w,code,backend,seq]=line.split(" ")
    const peer=code==="30"?1:2
    assert.ok(peer===1 || w==="1","second peer on guest")
    const headers=lines.filter(s=>s.startsWith("JS "+w+" "+(77+peer)+" ") && s.endsWith(" "+seq))
    assert.equal(headers.length,1,"canvas header")
    const header=one(headers[0]),epoch=Number(headers[0].split(" ")[3])
    const sent=one("JS "+w+" 62 "+peer+" "+seq)
    const ack=one("ACK "+peer+" "+seq)
    assert.ok(epoch>0 && header<index && index<sent && one(line)===index,"canvas ACK order")
    frames.push({win:Number(w),peer,seq:Number(seq),epoch,header,sent,ack,backend})
  }
  function preview(win,start,end){
    const choices=frames.filter(f=>f.peer===1 && f.win===win && f.header>start && f.sent<end)
    assert.equal(choices.length,1,"preview full frame")
    const f=choices[0]
    // Both views may see the same frame. Only one command reaches the Helper.
    assert.ok(f.ack>stage(win===2?20:22),"preview IPC ACK")
    if(win===2)ordered(f.header,one("JS 2 60 "+f.backend+" "+f.seq),f.sent)
    return f
  }
  const incoming=preview(2,stage(511,2),active)
  const home=preview(1,stage(512),returned)
  function refresh(win,peer,start,end){
    const reports=lines.slice(start+1,end).filter(s=>s.startsWith("JS "+win+" "+(37+peer)+" "))
    assert.equal(reports.length,1,"refresh report")
    const [before,after]=reports[0].split(" ").slice(3).map(Number)
    const find=seq=>frames.find(f=>f.win===win && f.peer===peer && f.seq===seq)
    const old=find(before),fresh=find(after)
    assert.ok(old && fresh && after>before && fresh.epoch>old.epoch,"fresh canvas epoch")
    const request="JS "+win+" 35 "+peer+" "+before
    assert.equal(lines.slice(start+1,fresh.header).filter(s=>s===request).length,1,"canvas refresh request")
    ordered(old.sent,start,fresh.header,fresh.sent,one(reports[0]),end)
    assert.ok(lines.slice(start+1,fresh.header).includes("C_REFRESH "+peer+" 0"),"refresh did not reach Helper")
    const operation=lines.slice(start+1,end)
    assert.equal(operation.filter(s=>/^JS [12] 35 /.test(s)).length,1,"extra canvas refresh request")
    assert.equal(operation.filter(s=>s.startsWith("C_REFRESH ")).length,1,"extra Helper refresh")
    assert.ok(fresh.ack>fresh.header && fresh.ack<one("FINISH 1"),"refresh IPC ACK")
    return {old,fresh}
  }
  const main=refresh(1,1,stage(32),stage(17))
  assert.ok(main.old.header>one("ATTACH 1 0") && main.old.header>one("LOGIN 1") &&
    main.old.ack>main.old.header,"initial main canvas")
  const guest=refresh(2,1,stage(34,2),one("UNAUTHORIZED 2"))
  assert.equal(guest.old,incoming,"guest preview base")
  ordered(guest.fresh.sent,one("JS 2 81 "+guest.fresh.backend+" "+guest.fresh.seq),ready)
  const second=refresh(1,2,stage(21),stage(22))
  assert.ok(second.old.header>one("ATTACH 2 0") && second.old.sent<stage(20) &&
    second.old.ack>second.old.header,"second pane not live before handover")
  assert.equal(refresh(1,1,stage(33),stage(23)).old,home,"return preview base")
  assert.equal(refresh(1,2,stage(23),stage(18)).old,second.fresh,"second session continuity")
}

export function verifyPair(off,on){
  assert.deepEqual(off.options,{overlap:true,requireNative:false,requireCursor:false,nativeOff:true},"off mode")
  assert.deepEqual(on.options,{overlap:true,requireNative:true,requireCursor:true,
    ...(on.options.requireCurrentTrace===true?{requireCurrentTrace:true}:{})},"strict restoration")
  assert.match(off.feature.id,/^[0-9a-f-]{36}$/)
  assert.equal(off.feature.id,on.feature.id,"different cycle")
  assert.notEqual(off.feature.trace,on.feature.trace,"reused session")
  for(const [r,phase,native] of [[off,"off","0"],[on,"restored",null]]){
    assert.equal(r.feature.phase,phase,"phase")
    assert.equal(r.feature.native,native,"native environment")
    assert.match(r.feature.trace,/^[A-Za-z0-9]{6}$/)
    assert.equal(r.feature.cleaned,true,"session cleanup")
    if(r.closeFailures!==undefined)assert.equal(r.closeFailures,0,"peer shutdown not confirmed")
    assert.equal(r.feature.resourcesClear,true,"lease or scratch residue")
    assert.deepEqual(r.feature.peerExits,[0,0],"peer exits")
    assert.equal(r.feature.checked,true,"phase did not complete")
    for(const k of ["host","manifest","lock","bundle","dist","helper","peer","runtime","sdk","settings","observedNative",
      "observedWin","observedCursor","cursorVerifier","verifier","featureVerifier"])
      assert.match(r.sha256[k],/^[a-f0-9]{64}$/,"missing digest "+k)
  }
  assert.deepEqual(off.sha256,on.sha256,"different frozen artifacts")
  verifyOff(off.lines,new Set(off.events),off.exit,new Set(off.right))
  verify(on.lines,new Set(on.events),on.exit,new Set(on.right),on.options)
  assert.ok(!on.lines.some(s=>/^JS [12] (29|3[0-5]|38|39|98) /.test(s)),"canvas-only path in restored trace")
}
