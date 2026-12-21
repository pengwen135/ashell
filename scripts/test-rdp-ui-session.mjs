import assert from "node:assert/strict"
import { writeFileSync } from "node:fs"
import { join } from "node:path"

export async function certificateReplay({state,wait,visible,shown,click,fill,bar,picture,shot,en}){
  async function reconnect(automatic=false){
    await state.login.credentials(()=>click(".rdp-view .card button",en?"Reconnect":"重新连接"))
    await fill(".rdp-view form input[type=password]","fixture")
    await click(".rdp-view form input[type=checkbox]","",1)
    await state.login.submit({automatic})
  }
  const accepts=()=>state.events().match(/decision true/g)?.length??0
  const alert=()=>visible(".rdp-view .card [role=alert]",en?"Fingerprint changed":"指纹已更改")
  assert.deepEqual(state.decisions,[
    {accept:true,remember:true},{accept:false,remember:false},{accept:true,remember:false},
  ])
  // Trust once must not replace the previous pin. Explicitly save the new one.
  await reconnect()
  await alert()
  const saved=state.certs.at(-1)
  assert.ok(saved.fingerprint===state.certs[2].fingerprint,"replacement certificate identity")
  assert.equal(saved.changed,true)
  assert.ok(Date.parse(saved.validFrom)<Date.now() && Date.now()<Date.parse(saved.validTo))
  assert.equal(state.decisions.length,3)
  await click(".card button",en?"Trust and remember":"信任并记住")
  await picture("18-pin")
  assert.deepEqual(state.decisions.at(-1),{accept:true,remember:true})
  assert.equal(state.decisions.length,4)
  assert.equal(accepts(),3)
  await bar(en?"Disconnect":"断开")
  await wait(()=>state.closed===2,"disconnect remembered session")

  state.rotate(true)
  await reconnect()
  await alert()
  await shot("19-rotated")
  const rotated=state.certs.at(-1)
  assert.equal(state.certs.length,5)
  assert.equal(rotated.host,saved.host)
  assert.equal(rotated.port,saved.port)
  assert.ok(rotated.fingerprint!==saved.fingerprint && rotated.fingerprint==="EF".repeat(32))
  assert.equal(rotated.changed,true)
  assert.equal(rotated.remembered,false)
  assert.equal(state.decisions.length,4)
  assert.equal(accepts(),3)
  await click(".card button",en?"Reject":"拒绝")
  await visible(".rdp-view .card button",en?"Reconnect":"重新连接")
  assert.deepEqual(state.decisions[4],{accept:false,remember:false})
  assert.equal(accepts(),3)
  console.log("Certificate prompts PASS, missing dates prompted, replacement blocked and rejected")

  // Only Rust can skip this prompt. Observe both sides independently.
  state.rotate(false)
  await reconnect(true)
  await wait(()=>state.certs.length>5 || accepts()>3,"Rust pin decision")
  assert.equal(state.certs.length,5,"Rust prompted again for the same valid remembered certificate")
  await picture("20-rust-trust")
  assert.equal(accepts(),4)
  assert.equal(state.decisions.length,5,"browser auto-confirmed a certificate")
  await bar(en?"Disconnect":"断开")
  await wait(()=>state.closed===3,"disconnect trusted session")
  console.log("Certificate replay PASS, valid pin accepted by Rust")
  for(const name of ["expired","ineligible"]){
    state.certificateCase(name)
    const before=state.decisions.length
    await reconnect()
    await visible(".card [role=status]",en?"cannot be saved":"只能选择仅本次信任")
    const prompt=state.certs.at(-1)
    assert.ok(prompt.remembered && !prompt.changed && prompt.fingerprint===saved.fingerprint)
    assert.equal(prompt.pinEligible,name!=="ineligible")
    assert.equal(Date.parse(prompt.validTo)<Date.now(),name==="expired")
    assert.equal(await shown(".card button",en?"Trust and remember":"信任并记住"),false)
    await visible(".card button",en?"Trust once":"仅本次信任")
    assert.equal(state.decisions.length,before)
    assert.equal(accepts(),4)
    await shot("21-"+name)
    await click(".card button",en?"Reject":"拒绝")
    await visible(".card button",en?"Reconnect":"重新连接")
    assert.deepEqual(state.decisions[before],{accept:false,remember:false})
  }
  console.log("Certificate options PASS, remembered expired and ineligible certificates prompted without save")
}

export async function inFlight({state,call,click,wait,visible,bar,select,home,downloads,en,shot,evaluate,picture}){
  const files=()=>bar(en?"Files":"文件传输")
  const dismiss=()=>click(".rdp-view aside .dismiss")
  const size=512*1024
  const sample=Buffer.alloc(size)
  for(let i=0;i<size;i++) sample[i]=(i*19+(i>>12))&255
  const sid=[...state.tasks.values()][0].sid
  function observed(gate,generation,done,status){
    return state.history.some(h=>h.generation===generation &&
      h.data.filter(t=>t.transferId===gate.id).length===1 &&
      h.data.some(t=>t.sid===sid && t.transferId===gate.id && t.status===status &&
        t.bytesDone===done && t.bytesTotal===size && t.direction==="upload"))
  }
  async function begin(name,generation,cancel=false){
    const gate=state.nextUpload={size,cancel}
    const path=join(downloads,name)
    writeFileSync(path,sample)
    state.chooser=undefined
    await call("Page.setInterceptFileChooserDialog",{enabled:true})
    await click(".exchange button",en?"Select or drop":"选择或拖入")
    const backendNodeId=await wait(()=>state.chooser,"file chooser")
    await call("DOM.setFileInputFiles",{files:[path],backendNodeId})
    await call("Page.setInterceptFileChooserDialog",{enabled:false})
    await wait(()=>gate.paused===size/4 && observed(gate,generation,size/4,"running"),"initial partial PUT",10000)
    await dismiss()
    return gate
  }
  async function progress(gate,generation,bytes){
    await wait(async()=>gate.paused===bytes && observed(gate,generation,bytes,"running") &&
      await evaluate(`[...document.querySelectorAll('.exchange section progress')].filter(p=>
        p.getClientRects().length && p.value===${bytes} && p.max===${size}).length===1`),
      "resubscribed progress "+bytes,10000)
    await visible(".exchange button",en?"Cancel all":"全部取消")
    await visible(".exchange [role=status]",en?"Transferring":"传输中")
    await evaluate("document.querySelector('.exchange section progress').scrollIntoView({block:'center'})")
    assert.ok(await evaluate("(()=>{const p=document.querySelector('.exchange section progress'),r=p.getBoundingClientRect();return document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)===p})()"),"progress obscured")
    assert.equal(state.puts.filter(id=>id===gate.id).length,1)
  }
  async function terminal(gate,generation,status,bytes,label){
    await wait(async()=>observed(gate,generation,bytes,status) &&
      await evaluate(`[...document.querySelectorAll('.exchange section')].filter(s=>
        s.innerText.includes('${bytes} / ${size} B') && s.innerText.includes('${label}')).length===1`),
      "final server and UI status "+status,10000)
    assert.equal(await evaluate("document.querySelectorAll('.exchange section progress').length"),0)
  }

  // The home tab keeps sending bytes after its control token is retired.
  await files()
  const first=await begin("continued.bin",5)
  await bar(en?"Move to window":"移到独立窗口")
  await wait(()=>state.owners.includes(6),"handover during upload",15000)
  const guests=(await call("Target.getTargets")).targetInfos.filter(t=>t.url.includes("kind=rdp"))
  assert.equal(guests.length,1)
  await select((await call("Target.attachToTarget",{targetId:guests[0].targetId,flatten:true})).sessionId)
  await picture("14-transferring")
  await files()
  await progress(first,6,size/4)
  first.resume()
  await progress(first,6,size/2)
  await shot("15-progress")
  first.resume()
  await terminal(first,6,"completed",size,en?"Placed in shared folder":"已放入共享目录")
  assert.equal(first.status,200)
  assert.ok(state.uploaded("continued.bin").equals(sample),"uploaded content changed")

  // Reverse the direction. The retiring guest must stay alive until the new
  // owner cancels the very same running request via the real DELETE route.
  const second=await begin("discard.bin",6,true)
  await select(home)
  await bar(en?"Return to tab":"收回到标签页")
  await wait(()=>state.owners.includes(7),"reclaim during upload",15000)
  await picture("16-reclaimed")
  await files()
  await progress(second,7,size/4)
  second.resume()
  await progress(second,7,size/2)
  await click(".exchange section:has(progress) button",en?"Cancel":"取消")
  await terminal(second,7,"canceled",size/2,en?"Canceled":"已取消")
  await wait(()=>second.status===409,"Rust interrupted original PUT")
  assert.equal(state.cancels.filter(c=>c.id===second.id && c.generation===7).length,1)
  assert.ok(!state.cancels.some(c=>c.id===first.id))
  assert.deepEqual(state.uploads(),["continued.bin","上传.txt"])
  assert.ok(state.uploaded("continued.bin").equals(sample))
  assert.equal(state.starts,5)
  assert.equal(state.tasks.size,5)
  assert.equal(state.puts.length,3)
  assert.equal(new Set(state.puts).size,3)
  assert.deepEqual(state.owners,[2,3,4,5,6,7])
  assert.equal((state.events().match(/connect false/g)||[]).length,1)
  await shot("17-canceled")
  await dismiss()
  console.log("WIN-01 PASS, generations 5→6→7, 131072→262144→524288 B, reverse PUT canceled at 262144 B")
}
