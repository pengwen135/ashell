import assert from "node:assert/strict"
import { textLimit } from "./test-rdp-ui-contract.mjs"
import { toolbar } from "./test-rdp-ui-toolbar.mjs"

export function gesture(letter,text,authorized) {
  const target=document.querySelector(".rdp-view .keyboard")
  if(target!==document.activeElement || !window.__rdpFixtureGestures) throw Error("Fixture gesture has no focus")
  const emit=event=>{
    if(authorized) window.__rdpFixtureGestures.add(event)
    target.dispatchEvent(event)
  }
  const key=(type,code,key,ctrlKey)=>emit(new KeyboardEvent(type,{code,key,ctrlKey,bubbles:true,cancelable:true}))
  if(letter){
    key("keydown","ControlLeft","Control",true)
    key("keydown","Key"+letter.toUpperCase(),letter,true)
  }
  if(text!==null){
    const clipboardData=new DataTransfer()
    clipboardData.setData("text/plain",text)
    emit(new ClipboardEvent("paste",{bubbles:true,cancelable:true,clipboardData}))
  }
  if(letter){
    key("keyup","Key"+letter.toUpperCase(),letter,true)
    key("keyup","ControlLeft","Control",false)
  }
}

export async function flow({en,wait,find,click,fill,evaluate,call,select,home,state,sleep,old,legacyPaste}) {
  const confirmed=!old && !legacyPaste
  const t=(eng,zh)=>en?eng:zh
  const {action}=toolbar({en,find,click,evaluate})
  const panel=".rdp-view aside"
  const draft=panel+" textarea:not([readonly])"
  const has=selector=>evaluate("!!("+find(selector)+")")
  const submit=async()=>{
    await fill(".rdp-view form input[type=password]","fixture")
    await click(".rdp-view form button.primary")
  }
  const reconnect=async()=>{
    state.sessions[0].end()
    await click(".rdp-view .center button",t("Reconnect","重新连接"))
    await wait(()=>has(".rdp-view form"),"password after close")
  }
  const changed=()=>wait(()=>evaluate("!!("+find(".rdp-view",t(
    "Host or sharing settings changed","主机或共享设置已变动"))+")"),"host change notice")

  if(old){
    const reads=state.hostReads
    state.hosts[0].rdp_profile.domain="CHANGED"
    await submit()
    await changed()
    assert.ok(state.hostReads>reads)
    assert.equal(state.sessions.length,0)
    assert.equal(state.rejectedHosts,0)
    assert.ok(await evaluate("document.querySelector('.rdp-view form input[type=password]').value===''"))
  }
  await submit()
  await click(".rdp-view .card button",t("Trust once","仅本次信任"))
  await wait(()=>state.acks.length===1,"first full ACK")
  await wait(()=>evaluate(`document.hasFocus() && !document.hidden &&
    !!document.querySelector(".rdp-view .picture canvas")`),"active shortcut surface")
  const session=state.sessions[0]
  assert.equal(state.creates[0].identityChecked,!old)
  const key=async(letter,text=null,authorized=true)=>{
    if(!await evaluate("document.activeElement===document.querySelector('.rdp-view .keyboard')"))
      await click(".rdp-view .picture")
    await wait(()=>evaluate("document.hasFocus() && document.activeElement===document.querySelector('.rdp-view .keyboard')"),"shortcut focus")
    await evaluate("("+gesture.toString()+")("+JSON.stringify(letter)+","+JSON.stringify(text)+","+authorized+")")
  }
  const paste=async(text,expected)=>{
    const start=state.inputs.length
    state.expectedPaste=expected?text:undefined
    await key("v",text)
    if(expected) await wait(()=>state.pastes.length===expected,"paste request")
    else await wait(()=>has(draft),"manual clipboard fallback")
    assert.ok(!state.inputs.slice(start).some(m=>m.type==="text" || m.type==="clipboard" ||
      (m.type==="key" && m.payload.scanCode===47)),"paste must not type Unicode or send a raw V")
  }
  const close=()=>click(panel+" .dismiss")
  const sample="本地第一行\n再试一行😀"
  await key(null,sample,false)
  await sleep(150)
  assert.equal(state.pastes.length,0,"untrusted paste")
  assert.equal(await has(panel),false)
  if(!confirmed){
    await paste(sample,0)
    assert.equal(state.pastes.length,0)
    await close()
  }else{
    await paste(sample,1)
    const first=state.pastes[0]
    assert.deepEqual(first,{id:1,bytes:Buffer.byteLength(sample),accepted:true})
    assert.equal(state.remotePastes,0,"wait for this format receipt")
    session.owner.event("textPasteResult",{id:first.id+1,ok:false})
    await sleep(150)
    assert.equal(await has(panel),false,"unrelated receipt")
    session.receipt(true)
    session.receipt(true)
    await wait(()=>state.commits.includes(first.id),"explicit commit after Ready")
    assert.equal(state.remotePastes,1)
    await paste("中".repeat(43690)+"ab",2)
    assert.deepEqual(state.pastes[1],{id:2,bytes:textLimit,accepted:true})
    session.receipt(false)
    await wait(()=>has(draft),"negative format receipt falls back")
    await close()
    await paste("中".repeat(43691),0)
    assert.equal(state.pastes.length,2,"UTF-8 oversized request")
    await close()
    for(const [reason,invalidate] of [
      ["blur",()=>evaluate("document.querySelector('.keyboard').blur(); window.dispatchEvent(new Event('blur'))")],
      ["hidden",()=>evaluate(`Object.defineProperty(document,"hidden",{configurable:true,value:true});
        document.dispatchEvent(new Event("visibilitychange"))`)],
      ["covered",()=>action(t("Clipboard","剪贴板"))],
      ["timeout",async()=>{}],
    ]){
      const id=state.pastes.length+1
      await paste(sample,id)
      const receipt=session.receipt
      await invalidate()
      await wait(()=>state.pasteCancels.includes(id),"explicit cancellation on "+reason,12000)
      if(reason==="covered") await close()
      if(reason==="hidden") await evaluate(`delete document.hidden; document.dispatchEvent(new Event("visibilitychange"))`)
      if(reason==="timeout"){
        await wait(()=>has(draft),"timeout manual fallback")
        await close()
      }
      receipt(true)
      session.owner.event("textPasteReady",{id})
      session.owner.event("textPasteResult",{id,ok:false})
      await sleep(150)
      assert.deepEqual(state.commits,[1],"invalid requests cannot commit")
      assert.equal(state.remotePastes,1)
      assert.equal(await has(panel),false,"stale response cannot reopen fallback")
    }
    assert.deepEqual(state.pasteCancels,[3,4,5,6])
  }

  // Old or unsolicited remote text is still ambiguous. Confirm it using the
  // toolbar and preserve the remote key transitions for Ctrl+C.
  const remote="远端第一行\n远端第二行"
  const remotePaste=async()=>{
    const localReads=await evaluate("clip.reads")
    const requestCount=state.pastes.length
    await key(null,null)
    const start=state.inputs.length
    const keys=()=>state.inputs.slice(start).filter(m=>m.type==="key").map(m=>[m.payload.scanCode,m.payload.down])
    // Deliver a mock browser paste event as well as the remote chord. The
    // local snapshot must be ignored while the remote paste mode is active.
    await key("v",sample)
    await wait(()=>keys().length>=4,"remote copy followed by remote paste")
    assert.deepEqual(keys(),[[29,true],[47,true],[47,false],[29,false]])
    assert.equal(await evaluate("clip.reads"),localReads)
    assert.equal(state.pastes.length,requestCount)
    assert.equal(await has(panel),false)
  }
  session.owner.event("clipboard",{text:remote})
  const beforeCopy=state.inputs.length
  await key("c")
  const confirm=".rdp-view .bar button.confirm-copy"
  await wait(()=>has(confirm),"copy confirmation without opening panel")
  const copyKeys=()=>state.inputs.slice(beforeCopy).filter(m=>m.type==="key")
    .map(m=>[m.payload.scanCode,m.payload.down])
  await wait(()=>copyKeys().length>=4,"remote Ctrl+C")
  assert.deepEqual(copyKeys(),[[29,true],[46,true],[46,false],[29,false]])
  assert.equal(await has(panel),false)
  assert.equal(await evaluate("clip.reads+clip.writes.length"),0)
  assert.deepEqual(await evaluate("clip.localFormats"),["text/plain","image/png"])
  await remotePaste()
  assert.equal(await evaluate("clip.writes.length"),0)
  // Save the old detached button to simulate a late click after invalidation.
  await evaluate("window.expiredCopy=document.querySelector("+JSON.stringify(confirm)+")")
  await evaluate("window.dispatchEvent(new Event('blur'))")
  await wait(async()=>!await has(confirm),"copy offer invalidated")
  await evaluate("window.expiredCopy.click()")
  assert.equal(await evaluate("clip.writes.length"),0)
  assert.deepEqual(await evaluate("clip.localFormats"),["text/plain","image/png"])
  await key("c")
  await click(confirm)
  await wait(()=>evaluate("clip.writes.length===1 && clip.writes[0]==="+JSON.stringify(remote)),"confirmed mock copy")
  assert.deepEqual(await evaluate("clip.localFormats"),["text/plain"])
  assert.equal(await evaluate("clip.fallback"),0)
  assert.equal(await has(panel),false)

  await remotePaste()
  await action(t("Clipboard","剪贴板"))
  await click(panel+" button",t("End remote paste mode","结束远端粘贴模式"))
  await wait(async()=>!await has(panel),"remote mode ended explicitly")
  const completeLocal=async id=>{
    const commits=state.commits.length
    const remotePastes=state.remotePastes
    assert.deepEqual(state.pastes.at(-1),{id,bytes:Buffer.byteLength(sample),accepted:true})
    session.receipt(true)
    await wait(()=>state.commits.length===commits+1,"local paste committed")
    assert.equal(state.commits.at(-1),id)
    assert.equal(state.remotePastes,remotePastes+1)
  }
  if(confirmed){
    const resumed=state.pastes.length+1
    await paste(sample,resumed)
    await completeLocal(resumed)
    assert.equal(await evaluate("clip.reads"),0,"Ctrl+V uses the isolated gesture snapshot")
  }else {
    await paste(sample,0)
    await close()
  }
  // Re-enter remote mode and invoke the separate, explicitly local button.
  await key("c")
  await wait(()=>has(confirm),"remote mode restored")
  const reads=await evaluate("clip.reads")
  const localEntry=t("Paste from this device","从本机粘贴")
  const next=state.pastes.length+1
  await evaluate("clip.value="+JSON.stringify(sample))
  if(confirmed) state.expectedPaste=sample
  await click(".rdp-view .bar button",localEntry)
  if(confirmed){
    await wait(()=>state.pastes.length===next,"explicit local paste request")
    await completeLocal(next)
    assert.equal(await evaluate("clip.reads"),reads+1)
  }else {
    await wait(()=>has(draft),"explicit local entry opens manual fallback")
    assert.equal(await evaluate("clip.reads"),reads)
    assert.equal(state.pastes.length,0)
    await close()
  }
  if(!old){
    if(confirmed){
      // Retire a pending local paste before moving to another controller.
      const id=state.pastes.length+1
      await paste(sample,id)
      const receipt=session.receipt
      const origin=await evaluate("location.origin")
      await action(t("Move to window","移到独立窗口"))
      await wait(()=>state.pasteCancels.includes(id),"handover cancels pending paste")
      await wait(()=>state.owners.includes(2),"guest owns session")
      const commits=state.commits.length
      receipt(true)
      await sleep(150)
      assert.equal(state.commits.length,commits,"retired paste cannot commit on guest")
      const popup=await wait(async()=>(await call("Target.getTargets")).targetInfos
        .find(target=>{
          const url=new URL(target.url || "about:blank")
          return target.type==="page" && url.origin===origin && url.searchParams.get("kind")==="rdp"
        }),"shortcut guest target")
      await select((await call("Target.attachToTarget",{targetId:popup.targetId,flatten:true})).sessionId)
      await action(t("Return to tab","收回到标签页"))
      await wait(()=>state.owners.includes(3),"returned controller")
      await select(home)
      await wait(async()=>!(await call("Target.getTargets")).targetInfos.some(target=>target.targetId===popup.targetId),
        "retired shortcut guest")
      await wait(()=>evaluate(`document.hasFocus() && !document.hidden &&
        !!document.querySelector('.rdp-view .picture canvas')?.getClientRects().length &&
        document.querySelector('.rdp-view .bar .status')?.innerText.includes(${JSON.stringify(t("Connected","已连接"))})`),
        "returned main desktop")
      assert.deepEqual(state.owners,[2,3])
      session.owner.event("textPasteReady",{id})
      await sleep(150)
      assert.equal(state.commits.length,commits,"late Ready after return cannot commit")
    }
    await reconnect()
    state.beforeCreate=()=>{state.hosts[0].rdp_profile.domain="CHANGED"}
    await submit()
    await changed()
    assert.equal(state.rejectedHosts,1)
    assert.equal(state.sessions.length,1)
  }
  console.log("Shortcut scenario",old?"old capabilities":legacyPaste?"legacy paste":"confirmed paste", "requests",state.pastes.length,
    "simulated remote pastes",state.remotePastes,"identity refusals",old?1:state.rejectedHosts)
}
