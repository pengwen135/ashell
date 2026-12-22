import assert from "node:assert/strict"

const requireEvidence=(ok,what)=>assert.ok(ok,"cursor "+what)
const positive=n=>Number.isInteger(n) && n>0 && n<=0xffffffff

// All indices refer to the unmodified host trace. Native IDs and WebView
// serials are different namespaces. A revision alone identifies neither.
export function verifyCursor(lines,{bindings,windows,complete,overlap,stage,ownership,released,returned,
  retired,guestReady,denied,geometryOnly=false}){
  const one=line=>{
    const i=lines.indexOf(line)
    requireEvidence(i>=0 && i===lines.lastIndexOf(line),"missing or duplicate marker")
    return i
  }
  const main=one("JS 1 100 1 0"),guest=one("JS 2 100 1 0")
  const incoming=one("JS 2 511 0 0"),home=one("JS 1 512 0 0")
  for(const peer of ["1","2"])requireEvidence(lines.includes("C_REFRESH "+peer+" 0"),"missing refresh observer")
  requireEvidence(main>one("CLOAK 1") && main<stage(2) && guest>one("CLOAK 2") &&
    guest<incoming && incoming<lines.findIndex(s=>s.startsWith("JS 2 60 ")) &&
    released<home && home<returned,"preview order")
  requireEvidence(lines.some((s,i)=>i>home && i<returned && s.startsWith("JS 1 62 1 ")),"return preview ACK")
  const authority=(peer,win,i)=>{
    if(peer==="2")return win==="1" && i>stage(17) && i<stage(18)?1:0
    if(peer!=="1")return 0
    if(win==="2")return i>ownership && i<retired?2:0
    if(win==="1" && i>main && i<stage(13))return i<released?1:i>returned?3:0
    return 0
  }
  const panes=new Map()
  for(const [id,b] of bindings){
    const drop=one("C_DROP "+id)
    const generation=authority(b.peer,b.win,b.index)
    requireEvidence(generation && b.index<drop && drop<b.end,"binding lifetime")
    panes.set(id,{...b,id,drop,generation,serial:windows.get(b.win)})
  }
  const live=(id,i)=>{
    const b=panes.get(id)
    requireEvidence(b && i>b.index && i<b.drop && authority(b.peer,b.win,i)===b.generation,"inactive binding")
    return b
  }
  const current=(peer,win,i)=>{
    const found=[...panes.values()].filter(b=>b.peer===peer && b.win===win && i>b.index && i<b.drop)
    requireEvidence(found.length<=1,"ambiguous binding")
    return found[0]
  }
  const revisions=new Map(),calls=new Map(),acks=new Set(),checks=[]
  const key=(peer,win,g,r)=>[peer,win,g,r].join("/")
  const frameAt=new Map(complete.map(f=>[f.index,f]))
  const idle=new Map()
  const geometryStages=[[7,8],[8,17],[16,9]]
  function activity(peer,i,seq){
    const b=idle.get(peer)
    if(!b)return
    // A pipe write for the frame which enabled negotiation may finish
    // asynchronously. It must still be complete before the quiet interval.
    requireEvidence(seq===b.offer?.seq && seq!==undefined && !b.begin && b.offer.ack===i,"extra frame, refresh or ACK")
  }
  for(const [i,line] of lines.entries()){
    const [kind,id,...rest]=line.split(" ")
    const args=rest.map(Number)
    const b=panes.get(id)
    if(kind==="INPUT" || kind==="CLOAK_FAILED" || kind==="C_FOCUS")requireEvidence(false,"focus or input")
    if(kind==="C_FOREIGN")requireEvidence(false,"foreign extension")
    if(kind==="ACK"){
      const seq=args[0],ticket=id+"/"+seq
      requireEvidence(!acks.has(ticket) && positive(seq) && (complete.some(f=>f.ack===i) ||
        lines.some(s=>s.startsWith("JS ") && s.endsWith(" 62 "+id+" "+seq))),"unmatched helper ACK")
      acks.add(ticket)
      activity(id,i,seq)
    }
    if(kind==="C_REFRESH"){
      requireEvidence(["1","2"].includes(id) && rest.length===1 && args[0]===0,"refresh source")
      activity(id,i)
      continue
    }
    if(["BIND","RESIZE","REMOVE","DETACH","SHARED","COMMIT","FENCE","NATIVE","C_DROP"].includes(kind)){
      requireEvidence(b,"unknown pane")
      const geometry=geometryOnly && kind==="RESIZE" && b.peer==="1" && b.win==="1" &&
        geometryStages.some(([start,end])=>i>stage(start) && i<stage(end)) && !b.begin
      if(!geometry)activity(b.peer,i)
      if(kind==="C_DROP")requireEvidence(i===b.drop && b.layout,"unobserved binding")
      if(kind==="NATIVE")live(id,i).frame=frameAt.get(i)
      continue
    }
    if(kind==="C_CALL"){
      const [win,g,r,wire,focused]=rest
      const gen=authority(id,win,i)
      const scope=key(id,win,g,0)
      requireEvidence(rest.length===5 && gen && gen===Number(g) && positive(+r) && +r>(revisions.get(scope)??0) &&
        ["0","1"].includes(wire) && focused==="0","wire layout or authority")
      revisions.set(scope,+r)
      const pane=current(id,win,i)
      if(wire==="1"){
        requireEvidence(pane?.offer && pane.layout && !pane.begin,"extension before full offer")
        idle.set(id,pane)
      }else if(pane){
        requireEvidence(!pane.begin,"renegotiation while idle")
        pane.offer=undefined
        idle.delete(id)
      }
      calls.set(key(id,win,g,r),{i,wire:+wire,pane})
      continue
    }
    if(kind==="C_LAYOUT"){
      const pane=live(id,i)
      const [,g,epoch,r,version,pointer]=args
      const call=calls.get(key(b.peer,b.win,g,r))
      requireEvidence(args.length===6 && b.serial===rest[0] && g===b.generation && call && !call.used &&
        call.wire===version && pointer===0 && r>(pane.layout?.r??0),"layout identity or pointer")
      if(!pane.layout)requireEvidence(call.i<b.index && version===0,"first layout must be legacy")
      else requireEvidence(call.pane===pane,"layout crossed bindings")
      if(version===1)requireEvidence(pane.offer?.epoch===epoch && pane.offer.received<call.i,"layout epoch or order")
      call.used=true
      pane.layout={r,epoch,version,index:i}
      pane.feedback=undefined
      continue
    }
    if(kind==="C_PRESENT"){
      const pane=live(id,i)
      const [g,epoch,seq,full,version]=args,f=pane.frame
      requireEvidence(args.length===5 && g===b.generation && version===1 && [0,1].includes(full) &&
        positive(epoch) && positive(seq) && f && f.seq===seq && !f.present &&
        lines[f.index]==="NATIVE "+id+" "+epoch+" "+seq && i<f.received &&
        pane.layout && (!f.colors || full===1),"production offer")
      f.present={epoch,full}
      continue
    }
    if(kind==="C_FENCE"){
      const pane=live(id,i)
      const [,g,epoch,r,hide]=args,layout=pane.layout
      requireEvidence(args.length===5 && b.serial===rest[0] && b.generation===g && hide===0 &&
        layout?.version===1 && layout.r===r && layout.epoch===epoch && pane.offer?.epoch===epoch &&
        revisions.get(key(b.peer,b.win,g,0))===r && !layout.fenced,"draw completion or hide")
      layout.fenced=true
      continue
    }
    requireEvidence(!kind.startsWith("C_"),"unexpected observation")
    if(kind!=="JS")continue
    const [code,a,n]=args
    if(code===93 || code===94)requireEvidence(a===0 && n===0,"WebView focus or input")
    if(code===65)requireEvidence(overlap && id==="2" && i>stage(22) && i<retired &&
      !current("1","2",i),"unexpected fallback")
    if(code===92)requireEvidence(false,"session error")
    if(code===62 || code===78 || code===79){
      const peer=code===62?rest[1]:code===78?"1":"2"
      activity(peer,i)
      if(code===62)requireEvidence(lines.some((s,j)=>j<i && s.startsWith("JS "+id+(peer==="1"?" 78 ":" 79 ")) &&
        s.endsWith(" "+n)) && i===one(line),"unmatched canvas ACK")
    }
    if(code<100 || [main,guest,incoming,home].includes(i))continue
    const base=code-code%100,peer=String(Math.floor(code%100/10)),g=code%10
    requireEvidence(args.length===3 && g && authority(peer,id,i)===g && positive(a),"WebView identity or violation")
    const pane=current(peer,id,i)
    if(base===600){
      requireEvidence(!pane && n===0,"canvas cursor on native pane")
      continue
    }
    requireEvidence(pane && positive(n),"late or foreign WebView event")
    if(base===100 || base===700){
      const f=pane.frame
      requireEvidence(f?.present && !f.observed && f.present.epoch===a && f.seq===n &&
        f.present.full===Number(base===100) && i<f.received,"WebView offer mismatch")
      f.observed=true
      if(base===100){
        pane.offer={epoch:a,seq:n,received:f.received,ack:f.ack,shared:f.shared}
        pane.feedback=undefined
      }
      continue
    }
    requireEvidence(pane.layout?.fenced && pane.layout.r===n && pane.offer?.epoch===a &&
      revisions.get(key(peer,id,g,0))===n,"unmatched or stale feedback")
    if(base===200){
      requireEvidence(!pane.feedback,"duplicate feedback")
      pane.feedback=i
    }else if(base===300){
      requireEvidence(pane.feedback && !pane.begin && pane.offer.ack<i &&
        (idle.get(peer)===pane || geometryOnly && !idle.has(peer)),"quiet interval start")
      idle.set(peer,pane)
      pane.begin=i
    }else{
      requireEvidence(base===400 && pane.begin && idle.get(peer)===pane,"quiet interval end")
      checks.push({peer,win:id,start:pane.begin,end:i,shared:pane.offer.shared,frame:pane.frame,layout:pane.layout.index})
      pane.begin=undefined
      idle.delete(peer)
    }
  }
  requireEvidence(complete.every(f=>f.observed) && [...calls.values()].every(c=>!c.wire || c.used) &&
    !idle.size,"incomplete negotiation")
  function checkpoint(peer,win,from,to,kind="full"){
    const matches=checks.filter(c=>c.peer===peer && c.win===win && c.start>from && c.end<to &&
      (kind==="retained"?c.frame?.colors && c.frame.received<from && c.layout>from && c.layout<c.start:
        kind==="patch"?c.frame?.patch && from<c.frame.shared && c.frame.ack<c.start:from<c.shared))
    requireEvidence(matches.length===1,"missing stable response in stage")
  }
  for(const [from,to] of [[6,7],[7,8],[8,17],[16,9],[10,11],[15,12]])
    checkpoint("1","1",stage(from),stage(to),
      geometryOnly && geometryStages.some(([start])=>from===start)?"retained":"full")
  checkpoint("1","1",returned,stage(overlap?23:13))
  checkpoint("1","2",ownership,denied)
  checkpoint("1","2",one("JS 2 67 0 0"),guestReady,geometryOnly?"patch":"full")
  checkpoint("2","1",stage(17),stage(overlap?20:18))
  if(overlap){
    checkpoint("2","1",stage(21),stage(22),geometryOnly?"patch":"full")
    checkpoint("2","1",stage(23),stage(18),geometryOnly?"patch":"full")
  }
  requireEvidence(checks.length===(overlap?12:10),"unexpected interval count")
  console.log("Cursor negotiation and quiet intervals",checks.length)
}
