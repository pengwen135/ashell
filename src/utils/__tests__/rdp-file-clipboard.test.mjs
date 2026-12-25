import { test } from "node:test"
import assert from "node:assert/strict"
import { createFileClipboard, fileSupport, fileGrant, filePermission, fileOutbound, clipboardBoundary } from "../rdpFileClipboard.ts"

const owner={sid:"session",controlToken:"synthetic-token",viewId:"view",generation:2}
const id="abcdef0123456789".repeat(2),other="0".repeat(32)
const offer={offerId:id,count:2,bytesTotal:0,names:["报告.txt","empty.bin"]}
const enabled={toRemote:true,fromRemote:true},off={toRemote:false,fromRemote:false}
const caps={fileClipboardVersion:1,fileClipboardToRemote:true,fileClipboardFromRemote:true}
const prepare="rdp_file_clipboard_prepare",commit="rdp_file_clipboard_commit",cancel="rdp_file_clipboard_cancel"
function receipt(direction){
  return {offerId:id,direction,status:direction==="toRemote"?"offered":"clipboardReady"}
}
function fixture(overrides={}){
  const calls=[],history=[]
  const handlers={[prepare]:()=>offer,[commit]:args=>receipt(args.direction),[cancel]:()=>true,...overrides}
  let current={...owner,unexpected:"not an argument"}
  const flow=createFileClipboard(()=>current,s=>history.push(s),{
    async invoke(command,args){calls.push([command,args]);return handlers[command](args)},
  })
  return {...flow,history,calls,get state(){return history.at(-1)},rotate(next){current=next}}
}

test("boundary calls validate the version, source, reply fields and current owner",async()=>{
  const action={action:"read",sequence:7}
  const result={sequence:7,kind:"text",text:"sample"}
  for(const patch of [{sequence:8},{kind:"own"},{text:42},{extra:true}]){
    await assert.rejects(clipboardBoundary(owner,action,()=>true,{invoke:async()=>({...result,...patch})}))
  }
  let live=true
  await assert.rejects(clipboardBoundary(owner,action,()=>live,{invoke:async()=>{
    live=false
    return result
  }}))
  for(const sequence of [0,-1,1.5,2**32,"1"]){
    const ui=fixture()
    await ui.prepare("toRemote",sequence)
    assert.deepEqual(ui.calls,[])
    await assert.rejects(clipboardBoundary(owner,{action:"snapshot"},()=>true,{invoke:async()=>({sequence,kind:"files"})}))
  }
})

test("a delayed automatic preparation is released after blur without a commit",async()=>{
  const pending=Promise.withResolvers()
  const ui=fixture({[prepare]:()=>pending.promise})
  const operation=ui.prepare("fromRemote",8)
  ui.focusChanged(false)
  pending.resolve(offer)
  await operation
  assert.deepEqual(ui.calls,[[prepare,{...owner,direction:"fromRemote",sequence:8}],[cancel,{...owner,offerId:id}]])
})

test("blur can reconcile only a dispatched automatic commit with a matching receipt and binding",async()=>{
  for(const direction of ["toRemote","fromRemote"])for(const mode of ["valid","wrong","revoked","ended","reset"]){
    const pending=Promise.withResolvers()
    const ui=fixture({[commit]:()=>pending.promise})
    const operation=ui.prepare(direction,8,()=>mode!=="revoked")
    await new Promise(resolve=>setImmediate(resolve))
    assert.equal(ui.state.stage,"committing")
    ui.focusChanged(false)
    assert.equal(ui.state.stage,"check")
    if(mode==="ended")ui.ended({offerId:id,reason:"expired"})
    if(mode==="reset")ui.reset()
    pending.resolve({...receipt(direction),offerId:mode==="wrong"?other:id})
    await operation
    assert.equal(ui.state.stage,mode==="valid"?receipt(direction).status:
      mode==="ended"?"expired":mode==="reset"?"idle":"check")
    if(mode==="valid")assert.equal(ui.state.localSequence,8)
    assert.deepEqual(ui.calls.map(([command])=>command),[prepare,commit])
  }
})

test("outbound attempt requires the exact pair in one public snapshot",()=>{
  for(const payload of [{},{fileClipboardFromRemote:"allowed"},{offerTransportReady:true},
    Object.create({fileClipboardToRemote:"unknown",fileClipboardCanAttemptToRemote:true})])
    assert.equal(fileOutbound(payload),undefined)
  const hint={fileClipboardCanAttemptToRemote:true}
  assert.deepEqual(fileOutbound(hint),{toRemote:"unknown",canAttempt:false})
  for(const state of ["unknown","negotiating","denied","allowed"]){
    for(const flag of [false,true,"true",1,null,undefined]){
      const payload={fileClipboardToRemote:state,fileClipboardCanAttemptToRemote:flag}
      assert.deepEqual(fileOutbound(payload),{
        toRemote:state==="allowed"&&flag!==false?"unknown":state,
        canAttempt:state==="unknown"&&flag===true,
      })
    }
    assert.deepEqual(fileOutbound({fileClipboardToRemote:state}),{toRemote:state,canAttempt:false})
  }
  for(const state of ["UNKNOWN","unknown ",true,null,0,undefined,["unknown"]])
    assert.deepEqual(fileOutbound({...hint,fileClipboardToRemote:state}),{toRemote:"unknown",canAttempt:false})
})

test("only explicit desktop v1 directions and consistent grants are eligible",()=>{
  assert.deepEqual(fileSupport(false,caps),off)
  assert.deepEqual(fileSupport(true),off)
  for(const fileClipboardVersion of [true,"1",0,2,null])
    assert.deepEqual(fileSupport(true,{...caps,fileClipboardVersion}),off)
  assert.deepEqual(fileSupport(true,{...caps,fileClipboardToRemote:1}),{...enabled,toRemote:false})
  assert.deepEqual(fileSupport(true,caps),enabled)
  const grant={fileClipboard:true,fileClipboardToRemote:true,fileClipboardFromRemote:true}
  for(const invalid of [{fileClipboard:true},{...grant,fileClipboard:false},{...grant,fileClipboardFromRemote:1},
    {fileClipboardToRemote:true,drive:true,textClipboard:true}])assert.deepEqual(fileGrant(invalid,enabled),off)
  assert.deepEqual(fileGrant(grant,enabled),enabled)
  assert.deepEqual(fileGrant(grant,enabled,{...off,toRemote:true}),{...off,toRemote:true})
  assert.deepEqual(fileGrant(grant,{...off,fromRemote:true}),{...off,fromRemote:true})
  for(const state of ["allowed","denied","negotiating","unknown"])assert.equal(filePermission(state),state)
  for(const value of [true,false,1,"true","Allowed",null])assert.equal(filePermission(value),"unknown")
})

test("only the three bound commands, exact metadata, one commit and explicit cancellation",async()=>{
  for(const direction of ["toRemote","fromRemote"]){
    const ui=fixture()
    assert.deepEqual(ui.calls,[])
    await Promise.all([ui.prepare(direction),ui.prepare(direction)])
    const review=ui.state
    assert.deepEqual(review,{stage:"review",direction,offer})
    await Promise.all([ui.commit(review),ui.commit(review)])
    assert.equal(ui.state.stage,receipt(direction).status)
    ui.leave()
    assert.equal(ui.state.stage,receipt(direction).status)
    await ui.commit(review)
    const published=ui.state
    await Promise.all([ui.cancel(published),ui.cancel(published)])
    assert.equal(ui.state.stage,"canceled")
    assert.deepEqual(ui.calls,[[prepare,{...owner,direction}],[commit,{...owner,offerId:id,direction}],
      [cancel,{...owner,offerId:id}]])
    assert.doesNotMatch(JSON.stringify(ui.history),/synthetic-token|controlToken|viewId|generation/)
  }
})

test("replacement selection retires old review, cancellation and WS events",async()=>{
  let count=0
  const ui=fixture({[prepare]:()=>({...offer,offerId:count++?other:id})})
  await ui.prepare("toRemote")
  const old=ui.state
  await ui.prepare("fromRemote")
  const replacement=ui.state
  await ui.commit(old)
  await ui.cancel(old)
  ui.ended({offerId:id,reason:"changed"})
  assert.equal(ui.state,replacement)
  assert.deepEqual(ui.calls,[
    [prepare,{...owner,direction:"toRemote"}],
    [cancel,{...owner,offerId:id}],
    [prepare,{...owner,direction:"fromRemote"}],
  ])
  assert.equal(ui.state.offer.offerId,other)
})

test("clipboard offers safely render directory paths and validate item kinds",async()=>{
  const items={offerId:id,count:2,bytesTotal:9,items:[
    {name:"资料",size:0,kind:"directory"},
    {name:"资料\\报告.txt",size:9,kind:"file"},
  ]}
  const ui=fixture({[prepare]:()=>items})
  await ui.prepare("fromRemote")
  assert.deepEqual(ui.state.offer.names,["资料","资料/报告.txt"])
  for(const bad of [
    {name:"../escape",size:0,kind:"directory"},{name:"C:\\escape",size:0,kind:"directory"},
    {name:"\\\\server\\share",size:0,kind:"directory"},{name:"资料\\..\\escape",size:1,kind:"file"},
  ]){
    const invalid=fixture({[prepare]:()=>({...items,items:[bad],count:1})})
    await invalid.prepare("fromRemote")
    assert.deepEqual(invalid.state,{stage:"check"})
  }
  for(const patch of [{kind:"unknown"},{kind:"directory",size:1},
    {kind:"imageDib",name:"image.dib",size:40},{kind:"file",size:256*1024*1024+1}]){
    const invalid=fixture({[prepare]:()=>({...items,count:1,items:[{name:"x",size:1,...patch}]})})
    await invalid.prepare("fromRemote")
    assert.deepEqual(invalid.state,{stage:"check"})
  }
})

test("malformed offers and native failures never expose untrusted values",async()=>{
  for(const patch of [{offerId:id.toUpperCase()},{offerId:"a".repeat(31)},{count:0},{count:3},
    {count:Number.MAX_SAFE_INTEGER+1},{bytesTotal:-1},{bytesTotal:0.5},{bytesTotal:Infinity},
    {bytesTotal:Number.MAX_SAFE_INTEGER+1},{names:["a",null]},{names:["a","../private"]},
    {names:["a","C:\\private"]},{names:["a","a\u202eb"]},{names:["a","nul.txt"]},
    {names:["a",owner.controlToken]},{names:new Array(2)},{path:"private"},{bytes:[1]},{controlToken:"private"}]){
    const ui=fixture({[prepare]:()=>({...offer,...patch})})
    await ui.prepare("fromRemote")
    assert.deepEqual(ui.state,{stage:"check"})
    await ui.commit(ui.state)
    assert.equal(ui.calls.length,1)
  }
  const ui=fixture({[prepare]:()=>{throw Error("private")}})
  await ui.prepare("toRemote")
  assert.deepEqual(ui.state,{stage:"check"})
  const empty=fixture({[prepare]:()=>null})
  await empty.prepare("fromRemote")
  assert.deepEqual(empty.state,{stage:"empty"})
})

test("wrong receipt, cancellation uncertainty and lost response are never retried automatically",async()=>{
  for(const result of [null,{...receipt("toRemote"),path:"private"},receipt("fromRemote"),
    {...receipt("toRemote"),offerId:other},{...receipt("toRemote"),status:"clipboardReady"},Error("lost")]){
    const ui=fixture({[commit]:()=>{if(result instanceof Error)throw result;return result},[cancel]:()=>1})
    await ui.prepare("toRemote")
    const review=ui.state
    await ui.commit(review)
    assert.equal(ui.state.stage,"check")
    await ui.commit(review)
    await ui.commit(ui.state)
    assert.equal(ui.calls.length,2)
    await ui.cancel(ui.state)
    assert.equal(ui.state.stage,"check")
    assert.equal(ui.calls.length,3)
  }
})

test("only a matching end event invalidates a pending or published offer, even before prepare resolves",async()=>{
  for(const reason of ["changed","canceled","expired","failed"]){
    const ui=fixture()
    await ui.prepare("fromRemote")
    const review=ui.state
    ui.ended({offerId:other,reason})
    ui.ended({offerId:id,reason:"unknown"})
    assert.equal(ui.state,review)
    ui.ended({offerId:id,reason})
    await ui.commit(review)
    assert.deepEqual(ui.state,{stage:reason})
    assert.equal(ui.calls.length,1)
    const early=fixture(),pending=early.prepare("fromRemote")
    early.ended({offerId:id,reason})
    await pending
    assert.deepEqual(early.state,{stage:reason})
  }
})

test("an expired offer ID cannot return in a later prepare receipt",async()=>{
  const ui=fixture()
  await ui.prepare("toRemote")
  const old=ui.state
  ui.ended({offerId:id,reason:"expired"})
  await ui.prepare("toRemote")
  assert.deepEqual(ui.state,{stage:"expired"})
  await ui.commit(old)
  await ui.commit(ui.state)
  await ui.cancel(ui.state)
  assert.deepEqual(ui.calls.map(call=>call[0]),[prepare,prepare])
})

test("cancel during commit, loss of focus, rotation and expiry fence late results",async()=>{
  for(const end of ["cancel","leave","reset","expired"]){
    const finished=Promise.withResolvers()
    const ui=fixture({[commit]:()=>finished.promise})
    await ui.prepare("toRemote")
    const pending=ui.commit(ui.state)
    assert.equal(ui.state.stage,"committing")
    if(end==="cancel")await ui.cancel(ui.state)
    if(end==="leave")ui.leave()
    if(end==="reset")ui.reset()
    if(end==="expired")ui.ended({offerId:id,reason:end})
    finished.resolve(receipt("toRemote"))
    await pending
    assert.equal(ui.state.stage,({cancel:"canceled",leave:"check",reset:"idle",expired:"expired"})[end])
  }
  for(const next of [undefined,{...owner,sid:"other"},{...owner,controlToken:"other"},
    {...owner,viewId:"other"},{...owner,generation:3}]){
    const ui=fixture()
    await ui.prepare("toRemote")
    ui.rotate(next)
    await ui.commit(ui.state)
    await ui.cancel(ui.state)
    assert.equal(ui.calls.length,1)
  }
})

test("bad identity, direction, inactive view or late prepare cannot create a usable offer",async()=>{
  for(const value of [undefined,{...owner,sid:""},{...owner,controlToken:" "},{...owner,viewId:"../"},
    {...owner,generation:0},{...owner,generation:0.1}]){
    const ui=fixture()
    ui.rotate(value)
    await ui.prepare("toRemote")
    assert.equal(ui.calls.length,0)
  }
  const ui=fixture({[prepare]:({direction})=>direction==="toRemote"?offer:{...offer,offerId:other}})
  await ui.prepare("both")
  assert.equal(ui.calls.length,0)
  const pending=ui.prepare("toRemote")
  ui.leave()
  await pending
  assert.equal(ui.state.stage,"idle")
  await ui.prepare("fromRemote")
  const review=ui.state
  await ui.cancel(review)
  await ui.commit(review)
  assert.equal(ui.state.stage,"canceled")
  assert.deepEqual(ui.calls,[
    [prepare,{...owner,direction:"toRemote"}],[cancel,{...owner,offerId:id}],
    [prepare,{...owner,direction:"fromRemote"}],[cancel,{...owner,offerId:other}],
  ])
})

const successor={sid:"next",controlToken:"new-token",viewId:"next-view",generation:4}
const nextOffer={...offer,offerId:other}
const turn=()=>new Promise(resolve=>setImmediate(resolve))

test("native copy does not extend 30 seconds for a dialog, withheld receipt or refocus",async t=>{
  t.mock.timers.enable({apis:["setTimeout"]})
  for(const arrived of [false,true]){
    const result=Promise.withResolvers(),direction="fromRemote"
    const ui=fixture({[commit]:()=>result.promise})
    await ui.prepare(direction)
    const review=ui.state,pending=ui.commit(review,true)
    t.mock.timers.tick(29_000)
    ui.focusChanged(false)
    ui.rotate(undefined)
    if(arrived)result.resolve(receipt(direction))
    await turn()
    assert.equal(ui.state.stage,"committing")
    t.mock.timers.tick(1_000)
    await pending
    assert.equal(ui.state.stage,"check")
    ui.rotate(owner)
    ui.focusChanged(true)
    if(!arrived)result.resolve(receipt(direction))
    await turn()
    await ui.commit(review,true)
    assert.equal(ui.state.stage,"check")
    assert.ok(!ui.history.some(s=>s.stage==="clipboardReady"))
    assert.deepEqual(ui.calls,[[prepare,{...owner,direction}],[commit,{...owner,direction,offerId:id}]])
  }
})

test("native dialog needs the original binding and exact copy receipt, including after blur",async()=>{
  const direction="fromRemote",ok=receipt(direction)
  for(const scenario of [
    {reply:null},{reply:false},{reply:{...ok,offerId:other}},{reply:{...ok,direction:"toRemote"}},
    {reply:{...ok,status:"offered"}},{reply:{...ok,extra:true}},{failed:true},
    ...[{sid:"other"},{controlToken:"next"},{viewId:"next"},{generation:3}].map(change=>({change})),
  ]){
    const result=Promise.withResolvers(),ui=fixture({[commit]:()=>result.promise})
    await ui.prepare(direction)
    const pending=ui.commit(ui.state,true)
    ui.focusChanged(false)
    if(scenario.failed)result.reject(Error("private"))
    else result.resolve("reply" in scenario?scenario.reply:ok)
    await turn()
    ui.rotate({...owner,...scenario.change})
    ui.focusChanged(true)
    await pending
    assert.equal(ui.state.stage,"check")
    assert.ok(!ui.history.some(s=>s.stage==="clipboardReady"))
    assert.equal(ui.calls.length,2)
  }
})

test("only a dispatched native receive may wait for refocus, explicit cancellation still wins",async()=>{
  for(const [direction,native] of [["toRemote",true],["fromRemote",false],["fromRemote",true]]){
    const result=Promise.withResolvers(),ui=fixture({[commit]:()=>result.promise})
    await ui.prepare(direction)
    const pending=ui.commit(ui.state,native)
    ui.focusChanged(false)
    const dialog=native && direction==="fromRemote"
    assert.equal(ui.state.stage,dialog?"committing":"check")
    ui.focusChanged(true)
    if(dialog)await ui.cancel(ui.state)
    result.resolve(receipt(direction))
    await pending
    assert.equal(ui.state.stage,dialog?"canceled":"check")
    assert.equal(ui.calls.length,dialog?3:2)
  }
  const review=fixture()
  await review.prepare("fromRemote")
  review.focusChanged(false)
  assert.equal(review.state.stage,"idle")
  assert.deepEqual(review.calls.at(-1),[cancel,{...owner,offerId:id}])
})

test("only an abandoned review is automatically canceled, exactly once with the captured binding",async()=>{
  for(const direction of ["toRemote","fromRemote"])for(const action of ["leave","reset"]){
    const original={...owner,extra:"not an argument"}
    const ui=fixture()
    ui.rotate(original)
    await ui.prepare(direction)
    const review=ui.state
    Object.assign(original,successor)
    ui.rotate(undefined)
    ui[action]()
    ui.leave()
    ui.reset()
    ui.rotate(owner)
    await ui.cancel(review)
    await ui.commit(review)
    assert.deepEqual(ui.calls,[[prepare,{...owner,direction}],[cancel,{...owner,offerId:id}]])
    assert.equal(ui.state.stage,"idle")
  }
})

test("reselect does not wait on release and cleanup failure never overwrites a newer offer",async()=>{
  for(const outcome of ["throw","reject","false","success"]){
    const cleanup=Promise.withResolvers()
    const ui=fixture({
      [prepare]:({generation})=>generation===2?offer:nextOffer,
      [cancel]:()=>{if(outcome==="throw")throw Error("private");return cleanup.promise},
    })
    await ui.prepare("fromRemote")
    const old=ui.state
    ui.rotate(successor)
    const preparing=ui.prepare("toRemote")
    await turn()
    assert.equal(ui.state.stage,"review")
    assert.equal(ui.state.offer.offerId,other)
    const history=ui.history.slice()
    if(outcome==="reject")cleanup.reject(Error("private"))
    else cleanup.resolve(outcome==="success")
    await preparing
    await turn()
    ui.ended({offerId:id,reason:"canceled"})
    await ui.commit(old)
    await ui.cancel(old)
    assert.deepEqual(ui.history,history)
    assert.deepEqual(ui.calls,[
      [prepare,{...owner,direction:"fromRemote"}],[cancel,{...owner,offerId:id}],
      [prepare,{...successor,direction:"toRemote"}],
    ])
  }
})

test("an invalid, empty, ended or failed late prepare never authorizes cleanup",async()=>{
  for(const outcome of ["empty","malformed","badId","rejected","endedBefore","endedAfter"]){
    const result=Promise.withResolvers(),ui=fixture({[prepare]:()=>result.promise})
    const pending=ui.prepare("toRemote")
    if(outcome==="endedBefore")ui.ended({offerId:id,reason:"expired"})
    ui.leave()
    if(outcome==="endedAfter")ui.ended({offerId:id,reason:"changed"})
    const history=ui.history.slice()
    if(outcome==="rejected")result.reject(Error("private"))
    else result.resolve(outcome==="empty"?null:outcome==="malformed"?{...offer,count:3}:
      outcome==="badId"?{...offer,offerId:"bad"}:offer)
    await pending
    assert.deepEqual(ui.history,history)
    assert.deepEqual(ui.calls,[[prepare,{...owner,direction:"toRemote"}]])
  }
})

test("rotated or lost access cannot turn a late receipt into a review, even without a leave callback",async()=>{
  for(const change of [undefined,{...owner,generation:3},{...owner,viewId:"other"},
    {...owner,controlToken:"other"},{...owner,sid:"other"}]){
    const result=Promise.withResolvers(),ui=fixture({[prepare]:()=>result.promise})
    const pending=ui.prepare("fromRemote")
    ui.rotate(change)
    result.resolve(offer)
    await pending
    ui.reset()
    assert.ok(!ui.history.some(s=>s.offer))
    assert.deepEqual(ui.calls,[[prepare,{...owner,direction:"fromRemote"}],[cancel,{...owner,offerId:id}]])
  }
})

test("timed-out prepare stays unconfirmed, late valid receipt is released unless ended or already owned",async t=>{
  t.mock.timers.enable({apis:["setTimeout"]})
  for(const outcome of ["valid","ended","sharedId","malformed","lost"]){
    const result=Promise.withResolvers()
    const ui=fixture({[prepare]:({generation})=>generation===2?result.promise:nextOffer})
    const pending=ui.prepare("fromRemote")
    t.mock.timers.tick(30_000)
    await pending
    assert.deepEqual(ui.state,{stage:"check"})
    ui.rotate(successor)
    await ui.prepare("toRemote")
    if(outcome==="ended")ui.ended({offerId:id,reason:"expired"})
    const history=ui.history.slice()
    if(outcome==="lost")result.reject(Error("private"))
    else result.resolve(outcome==="sharedId"?nextOffer:outcome==="malformed"?{...offer,path:"private"}:offer)
    await turn()
    t.mock.timers.tick(90_000)
    assert.deepEqual(ui.history,history)
    assert.equal(ui.state.offer.offerId,other)
    assert.deepEqual(ui.calls,[
      [prepare,{...owner,direction:"fromRemote"}],[prepare,{...successor,direction:"toRemote"}],
      ...(outcome==="valid"?[[cancel,{...owner,offerId:id}]]:[]),
    ])
  }
})

test("late duplicate cannot cancel a newer commit, publication, uncertain result or explicit cancellation",async()=>{
  for(const mode of ["committing","published","uncertain","canceling","canceled"]){
    const late=Promise.withResolvers(),running=Promise.withResolvers()
    const ui=fixture({
      [prepare]:({generation})=>generation===2?late.promise:offer,
      [commit]:()=>running.promise,[cancel]:()=>running.promise,
    })
    const pending=ui.prepare("fromRemote")
    ui.reset()
    ui.rotate(successor)
    await ui.prepare("toRemote")
    const canceling=mode.startsWith("cancel")
    const active=canceling?ui.cancel(ui.state):ui.commit(ui.state)
    if(mode==="uncertain")running.reject(Error("lost"))
    if(mode==="published")running.resolve(receipt("toRemote"))
    if(mode==="canceled")running.resolve(true)
    if(mode!=="committing" && mode!=="canceling")await active
    ui.leave()
    ui.reset()
    late.resolve(offer)
    await pending
    running.resolve(true)
    await active
    assert.equal(ui.state.stage,"idle")
    assert.deepEqual(ui.calls,[
      [prepare,{...owner,direction:"fromRemote"}],[prepare,{...successor,direction:"toRemote"}],
      canceling?[cancel,{...successor,offerId:id}]:[commit,{...successor,direction:"toRemote",offerId:id}],
    ])
  }
})

test("reordered abandoned prepares release independent IDs once and never replay a duplicate",async()=>{
  for(const duplicate of [true,false]){
    const first=Promise.withResolvers(),second=Promise.withResolvers()
    const ui=fixture({[prepare]:({direction})=>direction==="toRemote"?first.promise:second.promise})
    const a=ui.prepare("toRemote")
    ui.leave()
    const b=ui.prepare("fromRemote")
    ui.reset()
    second.resolve(nextOffer)
    await b
    first.resolve(duplicate?nextOffer:offer)
    await a
    assert.deepEqual(ui.calls,[
      [prepare,{...owner,direction:"toRemote"}],[prepare,{...owner,direction:"fromRemote"}],
      [cancel,{...owner,offerId:other}],...(duplicate?[]:[[cancel,{...owner,offerId:id}]]),
    ])
    assert.equal(ui.state.stage,"idle")
  }
})

test("evicting an early expiry never reauthorizes cancellation or confirmation of a retired ID",async()=>{
  for(const retired of [true,false]){
    const result=Promise.withResolvers(),ui=fixture({[prepare]:()=>result.promise})
    const pending=ui.prepare("toRemote")
    ui.ended({offerId:id,reason:"expired"})
    if(retired)ui.leave()
    for(let i=0;i<33;i++)ui.ended({offerId:i.toString(16).padStart(32,"0"),reason:"changed"})
    result.resolve(offer)
    await pending
    await ui.commit(ui.state)
    ui.reset()
    assert.deepEqual(ui.calls,[[prepare,{...owner,direction:"toRemote"}]])
    assert.ok(!ui.history.some(state=>state.offer))
  }
})
