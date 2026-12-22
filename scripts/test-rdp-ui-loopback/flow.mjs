import assert from "node:assert/strict"
import {existsSync,readFileSync,writeFileSync} from "node:fs"
import {join} from "node:path"
import png from "pngjs"
import {parseFrame} from "../../src/utils/rdpFrame.ts"
import {toolbar} from "../test-rdp-ui-toolbar.mjs"

// The peer sends 20 separate bitmap strips. The first full framebuffer
// may precede the last paint, so measure it separately from the screenshot.
function checkFirstFrame(state){
  const first=parseFrame(state.firstFrame,256,240,{epoch:0,seq:0,synced:false})
  console.log("First WSS frame",{epoch:first.epoch,seq:first.seq,full:first.full,ack:state.firstAck})
  assert.ok(first.full && first.seq===1 && state.firstAck===first.seq)
  let painted=0
  for(const part of first.parts){
    const bytes=Buffer.from(part.bytes)
    const rgba=part.codec===1?png.PNG.sync.read(bytes).data:bytes
    for(let i=0;i<part.width*part.height;i++){
      const expected=part.x+i%part.width<128?0x347a51:0xc27a51
      const rgb=rgba.readUIntBE(i*4,3)
      if(rgb===expected) painted++
      else assert.equal(rgb,0)
    }
  }
  assert.ok(painted>0)
  console.log("First full WSS frame acknowledged, painted pixels",painted)
}

export async function flow({peer,en,wait,find,click,fill,shot,evaluate,call,state,sleep,downloads,...context}){
  const stage=name=>{peer.stage=name;console.log("Testing",name)}
  const {action:bar,diagnostics}=toolbar({en,evaluate,find,click})
  const visible=(selector,text)=>wait(()=>evaluate("!!("+find(selector,text)+")"),selector,12000)
  const observed=(...names)=>wait(()=>names.every(n=>peer.events.has(n)),names.join(" "),12000)
  stage("login")
  await click(".rdp-view form button[aria-expanded]")
  const drive=find(".rdp-view form input[type=checkbox]")
  if(!await evaluate(drive+".checked")) await click(".rdp-view form input[type=checkbox]")
  for(const i of [1,2]) assert.equal(await evaluate(find(".rdp-view form input[type=checkbox]","",i)+".checked"),true)
  await peer.login(fill)
  await click(".rdp-view form button.primary")
  stage("certificate")
  const iso=value=>new Date(value).toISOString().replace(".000Z","Z")
  const {cert}=peer
  await visible(".rdp-view .card",iso(cert.validFrom)+" / "+iso(cert.validTo))
  const c=state.certs[0]
  assert.ok(c.host==="127.0.0.1" && c.port===peer.port && c.fingerprint===cert.fingerprint256.replaceAll(":",""))
  assert.ok(c.changed===false && c.remembered===false && c.pinEligible===true)
  await visible(".rdp-view .card",c.fingerprint)
  await visible(".rdp-view .card","127.0.0.1:"+peer.port)
  await visible(".card button",en?"Trust and remember":"信任并记住")
  assert.ok(c.validFrom===iso(cert.validFrom) && c.validTo===iso(cert.validTo))
  assert.equal(state.decisions.length,0)
  await click(".card button",en?"Trust once":"仅本次信任")
  stage("desktop")
  await visible(".rdp-view .bar .status",en?"Connected":"已连接")
  assert.deepEqual(state.decisions,[{accept:true,remember:false}])
  await observed("NLA","CONNECTED","PAINT")
  await diagnostics()
  assert.match(await evaluate(find(".rdp-view aside dl")+".innerText"),/WebGPU|WebGL2/)
  await click(".rdp-view aside .dismiss")
  await bar(en?"Actual size":"原尺寸")
  stage("pixels")
  const {x,y,width,height}=await evaluate(find(".picture canvas")+".getBoundingClientRect().toJSON()")
  assert.deepEqual([width,height],[256,240])
  await wait(async()=>{
    const im=await shot("loopback-desktop")
    for(let i=0;i<240;i++) for(let j=0;j<256;j++){
      const offset=4*((Math.round(y)+i)*im.width+Math.round(x)+j)
      if(im.data.readUIntBE(offset,3)!==(j<128?0x347a51:0xc27a51)) return false
    }
    return true
  },"complete desktop")
  assert.ok(state.wasm && state.streams===1)
  checkFirstFrame(state)
  stage("input")
  const keyboardFocused=()=>evaluate(`document.hasFocus() && !document.hidden &&
    document.activeElement===document.querySelector(".rdp-view .keyboard")`)
  for(const type of ["mousePressed","mouseReleased"])
    await call("Input.dispatchMouseEvent",{type,x:x+51.5,y:y+62.5,button:"left",
      buttons:type==="mousePressed"?1:0,clickCount:1})
  await wait(keyboardFocused,"loopback input focus")
  await call("Input.insertText",{text:"中"})
  await observed("MOUSE_DOWN","MOUSE_UP","UNICODE")
  await bar(en?"More":"更多")
  await click(".rdp-view aside input[type=checkbox]")
  await click(".rdp-view aside .dismiss")
  await click(".picture")
  await wait(keyboardFocused,"loopback physical key focus")
  for(const type of ["rawKeyDown","keyUp"])
    await call("Input.dispatchKeyEvent",{type,key:"a",code:"KeyA",windowsVirtualKeyCode:65})
  await observed("KEY_DOWN","KEY_UP")
  stage("negotiation")
  const silent=peer.scenario==="silent",denied=peer.scenario==="drive-denied"
  const finish=async()=>{
    stage("disconnect")
    state.confirm=true
    await bar(en?"Disconnect":"断开")
    await wait(()=>state.closed===1,"disconnect")
    await observed("EXIT")
    if(state.fileProbe){
      let exited=false
      peer.done.then(()=>{exited=true},()=>{exited=true})
      await wait(()=>exited,"peer process exit")
    }
    assert.equal((await peer.done)[0],0)
    assert.ok(!peer.events.has("FAILED"))
  }
  await observed("CLIP_JOINED","DRIVE_JOINED")
  if(silent)await sleep(2500)
  await wait(()=>{
    const c=state.snapshots.at(-1)
    return c && (silent || (c.textClipboard===true && c.fileTransferState===(denied?"denied":"allowed") &&
      c.fileTransfer===!denied && (denied || c.dynamicResolution)))
  },"negotiated channels",12000)
  const caps=state.snapshots.at(-1)
  if(peer.scenario==="paste"){
    stage("confirmed CLIPRDR paste")
    const {runPaste}=await import("./paste.mjs")
    const verifyFinalPaste=await runPaste({peer,wait,find,click,evaluate,state,sleep})
    assert.equal(state.resizes.length,0)
    await finish()
    verifyFinalPaste()
    return
  }
  for(const snapshot of state.snapshots){
    for(const key of ["fileTransfer","textClipboard","dynamicResolution"]){
      const status=snapshot[key+"State"]
      assert.ok(["allowed","denied","unknown","negotiating"].includes(status))
      assert.equal(snapshot[key],key==="dynamicResolution"?status==="allowed":({allowed:true,denied:false}[status]??null))
    }
    console.log("WSS",snapshot.fileTransferState,snapshot.textClipboardState,snapshot.dynamicResolutionState)
  }
  assert.equal(state.resizes.length,0)
  await diagnostics()
  await visible('[data-display="'+caps.dynamicResolutionState+'"]',"")
  // Match the fixed DISP vector accepted by the standard test peer.
  await evaluate('document.querySelector(".rdp-view .viewport").style.cssText="flex:none;width:320px;height:240px"')
  await click(".rdp-view aside input[type=checkbox]")
  await click(".rdp-view aside .dismiss")
  await sleep(650)
  if(silent || denied){
    assert.equal(state.resizes.length,0)
    if(silent)assert.ok(state.snapshots.every(c=>c.textClipboard===null && c.fileTransfer===null))
    else await observed("DRIVE_DENIED")
    await bar(en?"Clipboard":"剪贴板")
    await visible('[data-text="'+caps.textClipboardState+'"]',"")
    await click(".rdp-view aside .dismiss")
    await bar(en?"Files":"文件传输")
    await visible('[data-drive="'+caps.fileTransferState+'"]',"")
    if(denied){
      assert.ok(!await evaluate("!!document.querySelector('.exchange input[type=file]')"))
      await visible(".retrieval",en?"Refresh":"刷新")
    }
    await shot("loopback-"+peer.scenario)
    await click(".rdp-view aside .dismiss")
    await finish()
    console.log("Verified",peer.scenario,[...peer.events])
    return
  }
  await observed("DISP_LAYOUT")
  assert.deepEqual(state.resizes,[{width:320,height:240}])
  if(state.fileProbe){
    // A popup has a different viewport. The peer accepts just the DISP vector above.
    await diagnostics()
    await click(".rdp-view aside input[type=checkbox]")
    assert.equal(await evaluate(find(".rdp-view aside input[type=checkbox]")+".checked"),false)
    await click(".rdp-view aside .dismiss")
  }
  stage("CLIPRDR")
  await observed("CLIP_JOINED","CLIP_READY")
  await bar(en?"Clipboard":"剪贴板")
  await visible('[data-text="allowed"]',en?"allows":"已允许")
  await fill(".rdp-view aside textarea:not([readonly])","client-text")
  await click(".rdp-view aside button",en?"Send":"发送")
  await observed("CLIP_IN")
  await wait(()=>evaluate(find(".rdp-view aside textarea[readonly]")+'.value==="server-text"'),"clipboard")
  await click(".rdp-view aside .dismiss")
  stage("upload")
  await observed("DRIVE_JOINED","DRIVE_READY")
  await bar(en?"Files":"文件传输")
  await visible('[data-drive="allowed"]',en?"allows":"已允许")
  if(peer.scenario==="files"){
    const {roundTrip}=await import("./files.mjs")
    await roundTrip({peer,en,stage,wait,visible,find,click,shot,evaluate,call,state,downloads,
      home:context.home,select:context.select})
    await click(".rdp-view aside .dismiss")
    await finish()
    state.fileProbe?.verify(state)
    console.log("Verified AT-07, 61440 pixels, bidirectional text", [...peer.events])
    return
  }
  const sample=join(downloads,"from-client.bin")
  writeFileSync(sample,"ashell-loopback-file")
  await call("Page.setInterceptFileChooserDialog",{enabled:true})
  await click(".exchange button",en?"Select or drop":"选择或拖入")
  const backendNodeId=await wait(()=>state.chooser,"file chooser")
  await call("DOM.setFileInputFiles",{files:[sample],backendNodeId})
  await call("Page.setInterceptFileChooserDialog",{enabled:false})
  await visible(".exchange",en?"Placed in shared folder":"已放入共享目录")
  stage("RDPDR")
  peer.uploaded()
  await observed("FILE_IN","FILE_OUT")
  stage("download")
  await sleep(1200)
  await click(".exchange button",en?"Refresh":"刷新")
  await visible(".exchange","from-server.bin")
  await click(".exchange button",en?"Download":"下载")
  const result=join(downloads,"from-server.bin")
  await wait(()=>existsSync(result),"browser download")
  assert.deepEqual(readFileSync(result),readFileSync(sample))
  await wait(()=>[...state.tasks.values()].filter(t=>t.status==="completed").length===2,"completed tasks")
  assert.equal(state.tasks.size,2)
  assert.equal(state.puts.length,1)
  assert.equal(state.certs.length,1)
  assert.equal(state.decisions.length,1)
  await shot("loopback-files")
  await click(".rdp-view aside .dismiss")
  await finish()
  console.log("Verified 61440 pixels, bidirectional text and 20 bytes", [...peer.events])
}
