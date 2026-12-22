import assert from "node:assert/strict"
import {mkdirSync,writeFileSync} from "node:fs"
import {join} from "node:path"
import {createHash} from "node:crypto"
import zh from "../src/locales/zh-CN/rdp.ts"
import enUS from "../src/locales/en-US/rdp.ts"
import {toolbar} from "./test-rdp-ui-toolbar.mjs"

export async function flow({en,wait,find,click,fill,shot,size,evaluate,call,state,home,downloads,select}){
  const locale=en?enUS:zh
  const visible=(selector,text="")=>wait(()=>evaluate("!!("+find(selector,text)+")"),selector+" "+text)
  const {action:bar}=toolbar({en,evaluate,find,click})
  const files=async()=>{
    await bar(en?"Files":"文件传输")
    await visible('[data-drive="allowed"]')
  }
  const dismiss=()=>click(".rdp-view aside .dismiss")
  const original="项目/中文二级/同名.bin"
  const samples=[Buffer.from([0,255,42,10]),Buffer.from([1,0,9,255,5])]
  const rows=()=>evaluate(`[...document.querySelectorAll(".exchange > section")].map(s=>({
    names:[...s.querySelectorAll("bdi")].map(n=>n.innerText),
    status:s.querySelector("[role=status]").innerText,
    buttons:[...s.querySelectorAll("button")].map(b=>b.innerText)
  }))`)
  async function intercept(){
    await evaluate(`(()=>{
      if(!window.clip || !Object.hasOwn(navigator,"clipboard")) throw Error("Missing isolated clipboard")
      window.copies=clip.writes
      document.execCommand=()=>{throw Error("Legacy clipboard disabled")}
    })()`)
  }
  async function chooseFolder(selectFiles){
    state.chooser=undefined
    await call("Page.setInterceptFileChooserDialog",{enabled:true})
    try{
      await click(".exchange button",locale.folder)
      const backendNodeId=await wait(()=>state.chooser,"folder chooser")
      await selectFiles(backendNodeId)
    }finally{await call("Page.setInterceptFileChooserDialog",{enabled:false})}
  }
  async function checkRows(paths,recovered){
    const list=await rows()
    assert.ok(await evaluate("[...document.querySelectorAll('.exchange, .exchange > section, .rdp-view aside')].every(el=>el.scrollWidth<=el.clientWidth+1)"))
    for(const [i,path] of paths.entries()){
      const index=list.findIndex(row=>row.names.at(-1)===path)
      assert.ok(index>=0)
      const row=list[index]
      assert.deepEqual(row.names,recovered || !i?[path]:[original,path])
      assert.ok(row.status.includes(locale.placed))
      assert.deepEqual(row.buttons,[locale.copyRemotePath])
      assert.ok(await evaluate("Object.hasOwn(navigator,'clipboard') && Array.isArray(window.copies)"),
        "private clipboard required")
      await click(".exchange > section:nth-of-type("+(index+1)+") button",locale.copyRemotePath)
      assert.deepEqual(await evaluate("window.copies.splice(0)"),["\\\\tsclient\\AShell\\上传\\"+path.replaceAll("/","\\")])
      assert.deepEqual(state.uploaded(path),samples[i])
    }
    console.log(recovered?"Recovered GET":"PUT",paths,"UNC and content verified",
      paths.map(path=>createHash("sha256").update(state.uploaded(path)).digest("hex")))
  }
  await intercept()
  await fill(".rdp-view form input[type=password]","fixture")
  await click(".rdp-view form button[aria-expanded]")
  for(const i of [0,2]) await click(".rdp-view form input[type=checkbox]","",i)
  await state.login.submit({drive:true})
  await visible(".rdp-view .card","CN=rdp.invalid")
  await visible(".rdp-view .card","2020-01-02T03:04:05Z / 2099-01-02T03:04:05Z")
  const cert=state.certs[0]
  assert.ok(cert.fingerprint==="CD".repeat(32) && cert.pinEligible===true &&
    cert.remembered===false && cert.changed===false)
  await click(".card button",en?"Trust once":"仅本次信任")
  await visible(".rdp-view .bar .status",en?"Connected":"已连接")
  assert.deepEqual(state.decisions,[{accept:true,remember:false}])
  assert.equal((state.events().match(/decision true/g)||[]).length,1)
  state.channel(1)
  await files()
  await size(520,540)
  const paths=[]
  for(const [i,bytes] of samples.entries()){
    const root=join(downloads,String(i))
    mkdirSync(join(root,"项目/中文二级"),{recursive:true})
    writeFileSync(join(root,original),bytes)
    await chooseFolder(backendNodeId=>call("DOM.setFileInputFiles",{backendNodeId,files:[join(root,"项目")]}))
    await wait(async()=>state.publications.size===i+1 && (await rows())[i]?.status.includes(locale.placed),"published "+i)
    const id=state.puts[i]
    const {status,data}=state.publications.get(id)
    assert.equal(status,200)
    assert.equal(data.transferId,id)
    assert.equal(data.stage,"placed")
    assert.equal(data.bytesDone,bytes.length)
    if(i) assert.match(data.placedPath,/^项目\/中文二级\/[a-f0-9]{8}-同名\.bin$/)
    else assert.equal(data.placedPath,original)
    paths.push(data.placedPath)
  }
  await checkRows(paths,false)
  await shot("placed")
  // Use browser File objects for the boundary case, independent of host
  // picker path limits. Both requests still go through the actual Rust drive.
  const boundary=("项".repeat(66)+"/").repeat(5)+"x".repeat(27)+"/x"
  assert.equal(Buffer.byteLength(boundary),1024)
  for(const content of ["a","b"]){
    state.expectConflict=content==="b"
    // Arm a new picker each time. RdpFiles only accepts the current input,
    // which can be replaced after any prior selection or ownership change.
    await chooseFolder(()=>evaluate(`(()=>{
      const file=new File([${JSON.stringify(content)}],"x")
      Object.defineProperty(file,"webkitRelativePath",{value:${JSON.stringify(boundary)}})
      const input=document.querySelector(".exchange input[webkitdirectory]")
      Object.defineProperty(input,"files",{value:[file],configurable:true})
      try{input.dispatchEvent(new Event("change"))}finally{delete input.files}
    })()`))
    const index=content==="a"?2:3
    const message=index===2?locale.placed:locale.fileNameConflict
    await wait(async()=>state.publications.size===index+1 && (await rows())[index]?.status.includes(message),"boundary "+index)
    assert.equal(state.publications.get(state.puts[index]).status,index===2?200:409)
    assert.equal(state.uploaded(boundary).toString(),"a")
  }
  assert.deepEqual((await rows())[3].buttons,[])
  await evaluate("document.querySelector('.exchange > section:last-child').scrollIntoView({block:'end'})")
  await shot("conflict")
  await dismiss()
  await size(1280,850)
  await bar(en?"Move to window":"移到独立窗口")
  const guest=await wait(async()=>(await call("Target.getTargets")).targetInfos.find(t=>t.url.includes("kind=rdp")),"guest")
  await select((await call("Target.attachToTarget",{targetId:guest.targetId,flatten:true})).sessionId)
  await wait(()=>state.owners.includes(2),"ownership",15000)
  await visible(".rdp-view .bar .status",en?"Connected":"已连接")
  await intercept()
  await files()
  await visible(".exchange [role=status]",locale.fileNameConflict)
  async function recovered(generation){
    const history=await wait(()=>state.history.filter(h=>h.generation===generation).at(-1)?.data,
      "task history generation "+generation)
    assert.equal(history.length,4)
    for(const id of state.puts.slice(0,3))
      assert.deepEqual(history.find(t=>t.transferId===id),state.publications.get(id).data)
    const failed=history.find(t=>t.transferId===state.puts[3])
    assert.equal(failed.status,"failed")
    assert.equal(failed.errorCode,"RDP_FILE_NAME_CONFLICT")
    assert.ok(!("placedPath" in failed))
    assert.equal((await rows()).length,4)
    assert.deepEqual((await rows()).find(r=>r.status.includes(locale.fileNameConflict)).buttons,[])
    await checkRows(paths,true)
  }
  await recovered(2)
  await shot("recovered")
  await dismiss()
  await bar(en?"Return to tab":"收回到标签页")
  await wait(()=>state.owners.includes(3),"reclaim",15000)
  await select(home)
  await files()
  await visible(".exchange [role=status]",locale.fileNameConflict)
  await recovered(3)
  await dismiss()
  state.confirm=true
  await bar(en?"Disconnect":"断开")
  await wait(()=>state.closed===1,"disconnect")
  assert.equal(state.starts,4)
  assert.equal(state.puts.length,4)
  assert.equal(new Set(state.puts).size,4)
  assert.deepEqual(state.owners,[2,3])
  console.log("AT-07/09 placement PASS, 4 distinct PUTs, 3 placed, 1 conflict, 2 handovers, no replay")
}
