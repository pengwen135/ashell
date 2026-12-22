import assert from "node:assert/strict"
import {existsSync,readFileSync,writeFileSync} from "node:fs"
import {join} from "node:path"
import {toolbar} from "./test-rdp-ui-toolbar.mjs"

export async function flow({en,wait,find,click,fill,shot,evaluate,call,state,sleep,mode,out,downloads}) {
  const report={mode,checks:[]}
  const save=()=>writeFileSync(join(out,"experience.json"),JSON.stringify(report,null,2))
  const test=async(name,fn)=>{
    try { const detail=await fn(); report.checks.push({name,pass:true,detail}); console.log("PASS",name) }
    catch(e) {
      const locations=e.stack?.match(/test-rdp-ui[\w/.-]*\.mjs:\d+:\d+/g)?.slice(0,4)
      report.checks.push({name,pass:false,locations})
      console.error("FAIL",name,locations)
    }
    save()
  }
  const t=(eng,zh)=>en?eng:zh
  const {action}=toolbar({en,evaluate,find,click})
  const bar=(eng,zh)=>action(t(eng,zh))
  const panel=(eng,zh)=>click(".rdp-view aside button",t(eng,zh))
  const exists=(sel)=>evaluate("!!document.querySelector("+JSON.stringify(sel)+")")
  const title=(selector,eng,zh)=>evaluate("!!("+find(selector,t(eng,zh))+")")
  const geometry=()=>evaluate("("+layout.toString()+")()")
  const metrics=async (width,height,deviceScaleFactor=1)=>{
    await call("Emulation.setDeviceMetricsOverride",{width,height,deviceScaleFactor,mobile:false})
    await sleep(260)
  }
  await test("direct-or-password",async()=>{
    if(mode==="saved") {
      assert.equal(await exists(".rdp-view form"),false)
    } else {
      assert.equal(state.creates.length,0)
      assert.equal(await evaluate("[...document.querySelectorAll('.rdp-view form input:not([type=checkbox])')].map(i=>i.type).join()"),"password")
      assert.equal(await evaluate("document.querySelector('.rdp-view form fieldset')===null"),true)
      await fill(".rdp-view form input[type=password]","fixture")
      await click(".rdp-view form button.primary")
    }
    await wait(()=>state.creates.length===1,"one create")
    const p=state.creates[0]
    assert.equal(p.suppliedPassword,mode==="prompt")
    assert.deepEqual(p.sharing,{drive:false,textClipboard:true,textToRemote:true,textFromRemote:true,fileClipboard:false})
    assert.equal(p.width,1280); assert.equal(p.height,720)
    await click(".rdp-view .card button",t("Trust once","仅本次信任"))
    await wait(()=>state.acks.length===1,"first complete frame",20000)
    assert.deepEqual(state.acks[0].slice(1),[1,1,"active"])
    return {creates:1,ack:1,dynamic:state.hosts[0].rdp_profile.dynamic_resolution}
  })
  if(!state.acks.length) throw Error("Main view fixture never reached first ACK")
  await test("main-1328x784",async()=>{
    await metrics(1328,784)
    const row=await geometry()
    assert.deepEqual(row.viewport,[1328,784,1])
    assert.equal(row.activeFixtureTab,true)
    assert.equal(row.drawer.hidden,"true")
    assert.equal(row.drawer.inert,true)
    assert.equal(row.handleHits.length,0,JSON.stringify(row))
    assert.ok(row.canvasHits>=3,JSON.stringify(row))
    assert.equal(row.bottomGap,0)
    assert.equal(row.footer,0)
    assert.ok(row.toolbarHeight>0&&row.toolbarHeight<=44)
    for (const pair of [["Full screen","全屏"],["Disconnect","断开"],["More","更多"]])
      assert.equal(await title(".bar button",...pair),true)
    const im=await shot("main-1328x784")
    assert.deepEqual([im.width,im.height],[1328,784])
    const [x,y,w,h]=row.canvas
    const colors=["0c5688","29b19b","094364","eaa23e"]
    for(let i=0;i<4;i++){
      const pos=4*(Math.floor(y+h*(i<2?.25:.75))*im.width+Math.floor(x+w*(i%2?.75:.25)))
      assert.equal(im.data.subarray(pos,pos+3).toString("hex"),colors[i])
    }
    return row
  })
  await test("sidebar-pinned-and-fractional",async()=>{
    if(!await exists(".hosts-panel.open")) await click(".collapse-btn")
    const before=await geometry()
    const pinSel=".hosts-panel button[aria-label*='"+t("Pin","固定")+"']"
    if(!await exists(".hosts-panel.pinned")) await click(pinSel)
    await wait(()=>exists(".hosts-panel.open.pinned"),"pinned drawer")
    const pinned=await geometry()
    assert.ok(pinned.screenLeft>=pinned.drawer.right-1,JSON.stringify(pinned))
    await click(".collapse-btn")
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:660,y:410})
    await metrics(1328,784,1.25)
    const closed=await geometry()
    assert.equal(closed.viewport[2],1.25)
    assert.equal(closed.handleHits.length,0)
    assert.ok(closed.canvasHits>=3)
    await shot("sidebar-closed-dpr125")
    await metrics(1328,784)
    return {before,pinned,closed}
  })
  await test("fit-actual-narrow",async()=>{
    const atFit=await geometry()
    await bar("Actual size","原尺寸")
    const actual=await geometry()
    assert.deepEqual(actual.canvas.slice(2),[1280,720])
    assert.notDeepEqual(actual.canvas.slice(2),atFit.canvas.slice(2))
    await bar("Fit","适应")
    await wait(async()=>{
      const row=await geometry(), [,,w,h]=row.canvas
      return w<1280 && h<720 && Math.abs(w/h-16/9)<0.01 && row.bottomGap===0 && h<=row.screenHeight+1
    },"fit returns to visible viewport")
    const fit=await geometry()
    await metrics(520,510)
    const narrow=await geometry()
    assert.equal(narrow.bottomGap,0)
    assert.ok(narrow.toolbarScroll<=1,JSON.stringify(narrow))
    await bar("More","更多")
    assert.equal(await title(".rdp-view aside button","Full screen","全屏"),true)
    await click(".rdp-view aside .dismiss")
    await shot("toolbar-narrow")
    await metrics(1328,784)
    return {atFit,actual,fit,narrow}
  })
  await test("true-fullscreen",async()=>{
    await bar("Full screen","全屏")
    await wait(()=>evaluate("document.fullscreenElement?.classList.contains('rdp-view')"),"Fullscreen API")
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:660,y:400})
    await wait(()=>exists(".rdp-view .bar.concealed"),"toolbar conceals")
    const hidden=await geometry()
    assert.equal(hidden.bottomGap,0)
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:660,y:2})
    await wait(async()=>!await exists(".rdp-view .bar.concealed"),"hover reveals toolbar")
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:660,y:400})
    await wait(()=>exists(".rdp-view .bar.concealed"),"toolbar re-conceals")
    await call("Input.dispatchKeyEvent",{type:"rawKeyDown",code:"F10",key:"F10",windowsVirtualKeyCode:121,modifiers:1})
    await call("Input.dispatchKeyEvent",{type:"keyUp",code:"F10",key:"F10",windowsVirtualKeyCode:121,modifiers:1})
    await wait(()=>evaluate("document.activeElement?.matches('.rdp-view .bar button')"),"Alt+F10 toolbar focus")
    await shot("fullscreen-toolbar")
    await bar("Exit full screen","退出全屏")
    await wait(async()=>!await evaluate("!!document.fullscreenElement"),"leave fullscreen")
    return {hidden,exit:await geometry()}
  })
  await test("clipboard-permissions",async()=>{
    const loc="中文第一行\n第二行😀", remote="远端一行\n第二行\n"
    await evaluate("clip.value="+JSON.stringify(loc))
    await bar("Clipboard","剪贴板")
    await panel("Read local text","读取本地文本")
    const draft=".rdp-view aside textarea:not([readonly])"
    await wait(()=>evaluate("document.querySelector("+JSON.stringify(draft)+")?.value==="+JSON.stringify(loc)),"exact local multiline")
    assert.equal(state.inputs.filter(x=>x.type==="clipboard").length,0)
    await panel("Send","发送")
    await wait(()=>state.inputs.some(x=>x.type==="clipboard"&&x.payload.text===loc),"exact outgoing payload")
    state.sessions[0].owner.event("clipboard",{text:remote})
    await wait(()=>evaluate("document.querySelector('.rdp-view aside textarea[readonly]')?.value==="+JSON.stringify(remote)),"exact incoming multiline")
    assert.equal(await evaluate("clip.writes.length"),0)
    await panel("Copy","复制")
    await wait(()=>evaluate("clip.writes[0]==="+JSON.stringify(remote)),"explicit mock clipboard write")
    await evaluate("clip.denied=true")
    await panel("Copy","复制")
    await wait(()=>title(".rdp-view .note","Copy or paste manually","手动复制或粘贴"),"denial fallback")
    assert.equal(await evaluate("clip.writes.length"),1)
    await click(".rdp-view .note button")
    await call("Page.enable")
    state.confirm=true
    await panel("Revoke sending","撤销发送授权")
    await wait(async()=>!await exists(draft),"revoked send fields")
    await wait(()=>state.shares.length===1,"share request observed")
    assert.equal(state.shares[0].textToRemote,false)
    assert.equal(state.shares[0].textFromRemote,true)
    assert.equal(state.confirm,false)
    assert.equal(await evaluate("clip.fallback"),0)
    await click(".rdp-view aside .dismiss")
    await wait(async()=>!await exists(".rdp-view .note"),"no sharing error after valid receipt")
    return {outgoing:1,incoming:1,denialFallback:true,revokedSend:true,systemCalls:0}
  })
  await test("pointer-input-and-diagnostics",async()=>{
    await metrics(1328,784)
    const focusState=()=>evaluate("({focused:document.hasFocus(),hidden:document.hidden,visibility:document.visibilityState})")
    const beforeFocus=await focusState()
    assert.ok(beforeFocus.focused && !beforeFocus.hidden)
    const [left,top,width,height]=(await geometry()).canvas
    const start=state.inputs.length
    const x0=Math.round(left+width*.28), y0=Math.round(top+height*.27)
    const s=performance.now()
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x:x0,y:y0})
    await call("Input.dispatchMouseEvent",{type:"mousePressed",button:"left",buttons:1,clickCount:1,x:x0,y:y0})
    const count=120
    const cdpMs=[]
    for(let i=1;i<=count;i++){
      const started=performance.now()
      await call("Input.dispatchMouseEvent",{type:"mouseMoved",button:"left",buttons:1,
        x:x0+i,y:y0+Math.round(i/3)})
      cdpMs.push(performance.now()-started)
    }
    await call("Input.dispatchMouseEvent",{type:"mouseReleased",button:"left",buttons:0,clickCount:1,x:x0+count,y:y0+40})
    await call("Input.dispatchMouseEvent",{type:"mouseWheel",x:x0+count,y:y0+40,deltaY:-120,deltaX:0})
    await call("Input.insertText",{text:"中文回显"})
    await wait(()=>state.inputs.slice(start).some(m=>m.type==="text"&&m.payload.text==="中文回显"),"Chinese input after drag")
    const elapsedMs=performance.now()-s
    const afterFocus=await focusState()
    assert.ok(afterFocus.focused && !afterFocus.hidden)
    const events=state.inputs.slice(start)
    const mouse=events.filter(m=>m.type==="mouse").map(m=>m.payload)
    const down=mouse.findIndex(m=>m.flags===0x9000)
    const up=mouse.findIndex(m=>m.flags===0x1000)
    const wheel=mouse.findIndex(m=>(m.flags & 0x0200)!==0)
    assert.ok(down>=0 && down<up && up<wheel,JSON.stringify(mouse.slice(-12)))
    assert.ok(mouse.slice(down+1,up).some(m=>m.flags===0x0800))
    await bar("More","更多")
    await panel("Display and diagnostics","显示与诊断")
    const diagnostics=await evaluate("document.querySelector('.rdp-view aside dl')?.innerText")
    assert.ok(diagnostics)
    const exported=join(downloads,"rdp-diagnostics.json")
    assert.ok(!existsSync(exported))
    await panel("Export diagnostics","导出诊断统计")
    const stats=await wait(()=>{
      if(!existsSync(exported)) return
      try {return JSON.parse(readFileSync(exported,"utf8"))} catch {return}
    },"exported diagnostic samples")
    const segments={}
    for(const key of ["userDispatch","moveWait","moveDispatch"]){
      const value=stats.local[key]
      assert.ok(Number.isInteger(value?.count) && Number.isInteger(value.samples) &&
        value.samples>0 && value.count>=value.samples && Number.isFinite(value.p95Ms) && value.p95Ms>=0)
      segments[key]=value
    }
    const cdpP95Ms=[...cdpMs].sort((a,b)=>a-b)[Math.ceil(cdpMs.length*.95)-1]
    await shot("pointer-diagnostics")
    await click(".rdp-view aside .dismiss")
    return {movesSent:count,movesForwarded:mouse.filter(m=>m.flags===0x0800).length,
      elapsedDriverMs:elapsedMs,down,up,wheel,diagnostics,segments,cdpP95Ms,cdpMs,beforeFocus,afterFocus}
  })
  await test("main-split-at-fractional-dpi",async()=>{
    await metrics(1328,784,1.25)
    await click(".tab-item.active","",0,"right")
    await click(".n-dropdown-option",t("Split Right","向右分屏"))
    await wait(()=>exists(".split-divider.dir-h"),"visible split divider")
    const samples=[]
    const sampledAt=performance.now()
    const capture=async()=>{
      const row=await geometry()
      if(JSON.stringify(samples.at(-1)?.row)!==JSON.stringify(row))
        samples.push({ms:Math.round(performance.now()-sampledAt),row})
      writeFileSync(join(out,"split-timing.json"),JSON.stringify(samples,null,2))
      return row
    }
    let start=await capture()
    await wait(async()=>{
      start=await capture()
      return start.canvas[2]>0 && start.canvas[2]<700 && start.handleHits.length===0
    },"split layout and sidebar hit test",4500)
    assert.ok(start.canvas[2]<700 && start.handleHits.length===0)
    const [x,y]=await evaluate("(()=>{const r=document.querySelector('.split-divider.dir-h').getBoundingClientRect();return [Math.round(r.x+r.width/2),Math.round(r.y+r.height/2)]})()")
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",x,y})
    await call("Input.dispatchMouseEvent",{type:"mousePressed",button:"left",buttons:1,clickCount:1,x,y})
    await call("Input.dispatchMouseEvent",{type:"mouseMoved",button:"left",buttons:1,x:x+100,y})
    await call("Input.dispatchMouseEvent",{type:"mouseReleased",button:"left",clickCount:1,x:x+100,y})
    await wait(async()=>Math.abs((await geometry()).canvas[2]-start.canvas[2])>30,"split drag updates geometry")
    let changed=await capture()
    await wait(async()=>{
      changed=await capture()
      return changed.handleHits.length===0 && changed.canvasHits>=3 &&
        Math.abs(changed.canvas[2]-start.canvas[2])>30
    },"split hit test after drawer and layout settle",2000)
    assert.equal(changed.handleHits.length,0,JSON.stringify(changed))
    assert.ok(changed.canvasHits>=3,JSON.stringify(changed))
    await shot("main-split-1328x784-dpr125")
    await click(".tab-item.active","",0,"right")
    await click(".n-dropdown-option",t("Exit Split","取消分屏"))
    await wait(async()=>!await exists(".split-divider"),"exit split")
    return {start,changed}
  })
  await test("reconnect-preserves-direction",async()=>{
    const {sessions,creates}=state
    const previous=creates.length
    sessions[0].end()
    await click(".rdp-view .center button",t("Reconnect","重新连接"))
    if(mode==="prompt") {
      await fill(".rdp-view form input[type=password]","fixture")
      await click(".rdp-view form button.primary")
    }
    await wait(()=>creates.length===previous+1,"exactly one reconnect")
    assert.equal(creates.at(-1).sharing.textToRemote,false)
    assert.equal(creates.at(-1).sharing.textFromRemote,true)
    assert.equal(creates.at(-1).suppliedPassword,mode==="prompt")
    await click(".rdp-view .card button",t("Trust once","仅本次信任"))
    const sid=sessions.at(-1).sid
    await wait(()=>state.acks.some(a=>a[0]===sid),"new full picture")
    return {newSession:true,directionPreserved:true}
  })
  if(report.checks.some(r=>!r.pass)) throw Error("Main view scenario failures in experience.json")
}

function layout(){
  const rect=e=>{const r=e.getBoundingClientRect();return [r.x,r.y,r.width,r.height]}
  const root=document.querySelector(".rdp-view")
  const screen=root.querySelector(".screen")
  const c=root.querySelector("canvas")
  const drawer=document.querySelector(".hosts-panel")
  const bar=root.querySelector(".bar")
  const [x,y,w,h]=rect(c)
  const p=drawer.getBoundingClientRect()
  const handleHits=[]
  for(const yy of [y+h/4,y+h/2,y+3*h/4]) {
    for(const xx of [0.5,1.5,2.5,3.5,Math.max(0.5,p.right-1.5),p.right+0.5]){
      if(document.elementFromPoint(xx,yy)?.closest(".hosts-panel .resize-handle")) handleHits.push([xx,yy])
    }
  }
  const hitElements=[.25,.5,.75].map(v=>document.elementFromPoint(x+w*v,y+h*v))
  const canvasHits=hitElements.filter(el=>el?.closest(".picture")===c.closest(".picture")).length
  const hitClasses=hitElements.map(el=>el?.closest(".picture")===c.closest(".picture")?"picture":el?.getAttribute("class")??el?.tagName??null)
  return {viewport:[innerWidth,innerHeight,devicePixelRatio],activeFixtureTab:document.querySelector(".tab-item.active")?.innerText.trim()==="UI-RDP",
    drawer:{right:p.right,hidden:drawer.getAttribute("aria-hidden"),inert:drawer.inert},handleHits,canvasHits,hitClasses,
    canvas:[x,y,w,h],screenHeight:screen.querySelector(".viewport").clientHeight,screenLeft:screen.getBoundingClientRect().left,toolbarHeight:bar.getBoundingClientRect().height,
    toolbarScroll:bar.scrollWidth-bar.clientWidth,footer:root.querySelectorAll(".tools,footer").length,
    bottomGap:Math.round(root.getBoundingClientRect().bottom-screen.getBoundingClientRect().bottom)}
}
