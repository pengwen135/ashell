// Synthetic page events only. This does not exercise OS IME candidates,
// native pointer capture or physical devices. Assertions use peer receipts.
import assert from "node:assert/strict"
import {isDeepStrictEqual} from "node:util"

async function page(step, remote) {
  const field = document.querySelector(".screen .keyboard")
  const picture = document.querySelector(".screen .picture")
  const press = (expr,root=document)=> {
    const b=[...root.querySelectorAll("button")].find(el=>expr.test(el.innerText.trim()))
    if(!b) throw Error("toolbar button absent: "+expr)
    b.click()
  }
  const more=()=>press(/^(More|更多)$/,document.querySelector(".rdp-view .bar"))
  const drawer=()=>document.querySelector(".rdp-view aside")
  const toggle=async()=>{
    more(); await frame()
    drawer().querySelector("input[type=checkbox]").click()
    drawer().querySelector(".dismiss").click()
    await frame()
  }
  const frame = () => new Promise(resolve => requestAnimationFrame(() => resolve()))
  const focus = () => {
    field.focus({preventScroll:true})
    if (!document.hasFocus() || document.activeElement !== field) throw Error("keyboard not focused")
  }
  const key = (type, code, key, options = {}) =>
    field.dispatchEvent(new KeyboardEvent(type, {code,key,bubbles:true,cancelable:true,...options}))
  const input = (data, isComposing = false, inputType = "insertText") => {
    field.value = data
    field.dispatchEvent(new InputEvent("input", {data,isComposing,inputType,bubbles:true}))
  }
  const begin = () => {
    field.dispatchEvent(new CompositionEvent("compositionstart", {bubbles:true}))
    key("keydown","KeyZ","Process",{isComposing:true})
    input("zhong",true,"insertCompositionText")
    key("keyup","KeyZ","z")
  }
  const end = data => field.dispatchEvent(new CompositionEvent("compositionend",{data,bubbles:true}))
  const late = () => { end("旧"); input("旧") }
  focus()
  if (step === "fallback") {
    field.blur()
    input("未聚焦")
    focus()
    begin()
    input("中",true,"insertCompositionText")
    end("中")
  } else if (step === "local") {
    begin()
    end("中")
    input("中")
    begin()
    end("")
    input("zhong")
    key("keydown","KeyA","a")
    input("a".repeat(999)+"😀尾")
    key("keyup","KeyA","a")
    begin()
    field.blur()
    input("无焦点")
    focus()
    late()
    begin()
    end("撤")
    field.blur()
    focus()
    input("撤")
    key("keydown","KeyA","a")
    input("a")
    key("keyup","KeyA","a")
  } else if (step === "physical") {
    begin()
    await toggle()
    focus()
    late()
    key("keydown","KeyA","a")
    input("a")
    key("keyup","KeyA","a")
    begin()
    await toggle()
    focus()
    late()
    key("keydown","ControlLeft","Control",{ctrlKey:true})
    key("keydown","KeyC","c",{ctrlKey:true})
    key("keyup","KeyC","c",{ctrlKey:true})
    key("keyup","ControlLeft","Control")
    key("keydown","ArrowLeft","ArrowLeft")
    press(/^Ctrl\+Alt\+Del$/,document.querySelector(".rdp-view .bar"))
    key("keyup","ArrowLeft","ArrowLeft")
    key("keydown","AltLeft","Alt",{altKey:true})
    field.blur()
    focus()
    key("keyup","AltLeft","Alt")
    more(); await frame()
    press(/Release|释放/,drawer())
    drawer().querySelector(".dismiss").click()
    await frame()
  } else if (step === "cover") {
    begin()
    more()
    await frame()
    const close = document.querySelector(".rdp-view aside .dismiss")
    if (!close.getClientRects().length) throw Error("display drawer did not open")
    input("遮挡")
    close.click()
    await frame()
    focus()
    late()
    begin()
    end("回")
  } else if (step === "refresh") {
    begin()
    picture.querySelector("canvas:first-child").dispatchEvent(new Event("contextlost"))
  } else if (step === "resume") {
    late()
    begin()
    end("新")
  } else if (step === "chord") {
    const r=picture.getBoundingClientRect()
    const clientX=Math.floor(r.left+r.width/2), clientY=Math.floor(r.top+r.height/2)
    if(document.elementFromPoint(clientX,clientY)!==picture) throw Error("chord hit")
    const point=(type,button,buttons)=>picture.dispatchEvent(new PointerEvent(type,{
      pointerType:"mouse",pointerId:18,button,buttons,clientX,clientY,bubbles:true,cancelable:true,
    }))
    picture.setPointerCapture=()=>{}
    try {
      point("pointerdown",0,1)
      point("pointermove",2,3)
      point("pointermove",1,7)
      point("pointermove",0,6)
      point("pointermove",2,4)
      point("pointerup",1,0)
    } finally {delete picture.setPointerCapture}
    return {x:Math.floor((clientX-r.left)/r.width*remote.width),y:Math.floor((clientY-r.top)/r.height*remote.height)}
  } else if (step === "drag") {
    const viewport = picture.parentElement
    let r, box, previous
    // Wait for ResizeObserver, the Vue fit calculation and any toolbar reflow.
    for (let i=0; i<120; i++) {
      await frame()
      r = picture.getBoundingClientRect()
      box = viewport.getBoundingClientRect()
      const geometry = [box.x,box.y,box.width,box.height,r.x,r.y,r.width,r.height].join(",")
      if (geometry === previous && r.width > 40 && r.height > 40 &&
          Math.abs(r.width-box.width) < 1 && Math.abs(r.height-r.width*remote.height/remote.width) < 1 &&
          r.top-box.top >= 16 && box.bottom-r.bottom >= 16) break
      if (i===119) throw Error("unstable letterbox or wrong fit "+geometry)
      previous = geometry
    }
    focus()
    const x = Math.floor(r.left+r.width/2), y = Math.ceil(r.top+10)
    const barY = Math.floor((box.top+r.top)/2)
    const bar = document.elementFromPoint(x,barY)
    if (bar !== viewport || getComputedStyle(bar).backgroundColor !== "rgb(8, 9, 11)" ||
        document.elementFromPoint(x,y) !== picture) throw Error("missing upper black bar or picture hit")
    const point = (node,type,clientX,clientY) => node.dispatchEvent(new PointerEvent(type,{
      pointerType:"mouse",pointerId:17,button:0,buttons:type==="pointerup"?0:1,
      clientX,clientY,bubbles:true,cancelable:true,
    }))
    // Untrusted pointer IDs cannot acquire UA capture. Route the captured
    // events to the same picture and check the resulting wire coordinates.
    picture.setPointerCapture = () => {}
    try {
      point(bar,"pointerdown",x,barY)
      point(bar,"pointerup",x,barY)
      point(picture,"pointerdown",x,barY)
      point(picture,"pointerdown",x,y)
      point(picture,"pointermove",r.right+20,r.top-20)
      await frame()
      point(picture,"pointerup",r.left-10,r.bottom+10)
      point(picture,"pointerdown",x,y)
      point(picture,"pointermove",x+5,y+5)
      window.dispatchEvent(new Event("blur"))
      point(picture,"pointerup",x,y)
      await frame()
    } finally { delete picture.setPointerCapture }
    return {x:(x-r.left)/r.width,y:(y-r.top)/r.height,
      lastX:(x+5-r.left)/r.width,lastY:(y+5-r.top)/r.height}
  }
}

async function manualClipboard({en,wait,click,find,evaluate,state},session) {
  assert.ok(await evaluate(`!!window.clip && Object.hasOwn(navigator,"clipboard") &&
    Object.hasOwn(document,"execCommand")`))
  const bar = async () => {
    const label=en?"Clipboard":"剪贴板"
    if(await evaluate("!!("+find(".rdp-view .bar button",label)+")")) await click(".rdp-view .bar button",label)
    else {
      await click(".rdp-view .bar button",en?"More":"更多")
      await click(".rdp-view aside button",label)
    }
    await wait(()=>evaluate("!!("+find(".rdp-view aside textarea")+")"),"visible text field")
  }
  const button = label => click(".rdp-view aside button",label)
  const manual = () => wait(()=>evaluate("!!("+find(".rdp-view .note",en?"Copy or paste manually":"手动复制或粘贴")+")"),"manual fallback")
  const editable = ".rdp-view aside textarea:not([readonly])"
  const sent = () => state.inputs.filter(m=>m.type==="clipboard")
  await bar()
  assert.equal(await evaluate("document.querySelectorAll('.rdp-view aside textarea[readonly]').length"),0)
  await evaluate("clip.denied=true")
  await button(en?"Read local text":"读取本地文本")
  await manual()
  assert.equal(await evaluate("clip.reads"),1)
  await click(".rdp-view .note button")
  await evaluate(`(()=>{
    const field=document.querySelector("${editable}")
    field.value="manual"
    field.dispatchEvent(new InputEvent("input",{bubbles:true}))
  })()`)
  const send = find(".rdp-view aside button",en?"Send":"发送")
  await wait(()=>evaluate("!!("+send+") && !("+send+").disabled"),"manual draft")
  // Page-only background state, without switching focus or operating the OS.
  assert.ok(await evaluate(`(()=>{
    const button=${send}
    if (Object.hasOwn(document,"hidden") || button.disabled) return false
    Object.defineProperty(document,"hidden",{value:true,configurable:true})
    try { button.click() } finally { delete document.hidden }
    return true
  })()`))
  assert.equal(sent().length,0)
  await click(".rdp-view aside .dismiss")
  await bar()
  assert.ok(await evaluate(`document.querySelector("${editable}").value==="manual"`))
  assert.equal(sent().length,0)
  await button(en?"Send":"发送")
  await wait(()=>sent().length>0,"explicit clipboard send")
  assert.ok(await evaluate(`document.querySelector("${editable}").value===""`))
  await click(".rdp-view aside .dismiss")
  session.end()
  await click(".rdp-view .center button",en?"Reconnect":"重新连接")
  await wait(()=>evaluate("!!document.querySelector('.rdp-view form')"),"fresh clipboard session")
  await click(".rdp-view form button[aria-expanded]")
  const checkbox=i=>find(".rdp-view form input[type=checkbox]","",i)
  for(const [i,wanted] of [[0,false],[1,false],[2,true]])
    if(await evaluate(checkbox(i)+".checked")!==wanted) await click(".rdp-view form input[type=checkbox]","",i)
  await fill(".rdp-view form input[type=password]","fixture")
  await click(".rdp-view form button.primary")
  await click(".card button",en?"Trust once":"仅本次信任")
  const inbound=await wait(()=>state.sessions[1],"second local session")
  await wait(()=>state.acks.some(a=>a[0]===inbound.sid),"inbound fixture desktop")
  assert.deepEqual(inbound.sharing,{drive:false,textClipboard:true,textToRemote:false,textFromRemote:true,fileClipboard:false})
  const sample="返回第一行\n第二行😀"
  inbound.owner.event("clipboard",{text:sample})
  await bar()
  const selectable = `(()=>{
    const field=document.querySelector(".rdp-view aside textarea[readonly]")
    return !!field?.getClientRects().length && !field.disabled && field.value===${JSON.stringify(sample)} &&
      !document.querySelector("${editable}")
  })()`
  await wait(()=>evaluate(selectable),"received text available for manual copy")
  assert.equal(await evaluate("clip.writes.length"),0)
  assert.equal(await evaluate("!!document.querySelector('.rdp-view .note')"),false)
  await button(en?"Copy":"复制")
  await manual()
  assert.ok(await evaluate(selectable))
  await click(".rdp-view .note button")
  await evaluate("clip.denied=false")
  await button(en?"Copy":"复制")
  await wait(()=>evaluate("clip.writes.length===1 && clip.writes[0]==="+JSON.stringify(sample)),"exact explicit copy")
  assert.ok(await evaluate(selectable))
  inbound.end()
  await wait(()=>evaluate("!document.querySelector('.rdp-view aside textarea')"),"clipboard panel retired")
  assert.equal(sent().length,1)
  assert.ok(sent()[0].generation===1 && sent()[0].payload.text==="manual")
}

export async function flow({en,wait,click,fill,find,size,evaluate,state}) {
  await fill(".rdp-view form input[type=password]","fixture")
  await click(".rdp-view form button[aria-expanded]")
  for (const i of [0,2]) await click(".rdp-view form input[type=checkbox]","",i)
  await click(".rdp-view form button.primary")
  await click(".card button",en?"Trust once":"仅本次信任")
  await wait(()=>state.acks.length===1,"initial desktop",20000)
  await wait(()=>evaluate(`document.hasFocus() && !!document.querySelector(".rdp-view .bar .status") &&
    !!document.querySelector(".rdp-view .picture canvas")`),"active input surface")
  const session = state.sessions[0]
  const run = name => evaluate("("+page.toString()+")("+JSON.stringify(name)+","+JSON.stringify(session.size)+")")
  const expected = []
  const push = (type,payload) => expected.push({generation:1,type,payload})
  const text = text => push("text",{text})
  const key = (scanCode,down,extended=false) => push("key",{scanCode,extended,down})
  const release = () => push("releaseAll",{})
  const mouse = (flags,x,y) => push("mouse",{flags,x,y})
  async function check(label) {
    await wait(()=>state.inputs.length>=expected.length,label)
    assert.equal(state.inputs.length,expected.length,label)
    for(const [index,entry] of expected.entries()){
      const actual=state.inputs[index]
      assert.ok(isDeepStrictEqual(actual,entry),label+" at event "+index)
    }
  }
  const chord=await run("chord")
  for(const flag of [0x9000,0xa000,0xc000,0x1000,0x2000,0x4000]) mouse(flag,chord.x,chord.y)
  await check("multi-button drag preserves each press and release")
  await run("fallback")
  text("中")
  await check("compositionend alone, no subsequent keystroke")
  await run("local")
  for (const s of ["中","a".repeat(999),"😀尾","a"]) text(s)
  await check("local composition, repeated commits, cancellation, focus and Unicode")
  await run("cover")
  text("回")
  await check("drawer invalidates candidates without requiring blur")
  await run("physical")
  key(30,true); key(30,false)
  key(44,true); key(44,false)
  key(29,true); key(46,true); key(46,false); key(29,false)
  key(75,true,true)
  release()
  key(29,true); key(56,true); key(83,true,true)
  key(83,false,true); key(56,false); key(29,false)
  key(56,true)
  release()
  release()
  await check("remote IME, shortcut, Ctrl+Alt+Del, blur and manual release")
  const {width,height} = session.size
  await size(740,780)
  // Leave room for top and bottom bars even with wrapped, localized controls.
  const layout = await evaluate(`(()=>{
    const box=document.querySelector(".screen .viewport").getBoundingClientRect()
    return {width:innerWidth,extra:innerHeight-box.height,available:box.width}
  })()`)
  const required = Math.ceil(layout.extra+Math.max(layout.available,layout.width)*height/width+160)
  if (required>780) await size(layout.width,required)
  const point = await run("drag")
  const x = Math.floor(point.x*width), y = Math.floor(point.y*height)
  mouse(0x9000,x,y)
  mouse(0x800,width-1,0)
  mouse(0x1000,0,height-1)
  mouse(0x9000,x,y)
  mouse(0x0800,Math.floor(point.lastX*width),Math.floor(point.lastY*height))
  release()
  await check("black bar, clamped drag, pending move before single blur release")
  await run("refresh")
  await wait(()=>state.acks.length===2,"replacement desktop",15000)
  await run("resume")
  text("新")
  await check("stale preedit rejected after epoch change")
  assert.deepEqual(state.acks.map(a=>a.slice(1)),[[1,1,"active"],[1,2,"active"]])
  assert.equal(session.seq,2)
  console.log("Synthetic DOM input, WSS receipts",expected.length,"desktop ACKs",state.acks.length)
  await manualClipboard({en,wait,click,find,evaluate,state},session)
}
