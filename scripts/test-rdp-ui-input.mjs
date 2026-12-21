// Synthetic page events only. This does not exercise OS IME candidates,
// native pointer capture or physical devices. Assertions use peer receipts.
import assert from "node:assert/strict"

async function page(step, remote) {
  const field = document.querySelector(".screen .keyboard")
  const picture = document.querySelector(".screen .picture")
  const tools = document.querySelector(".screen .tools")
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
    const toggle = tools.querySelector("input")
    begin()
    toggle.click()
    focus()
    late()
    key("keydown","KeyA","a")
    input("a")
    key("keyup","KeyA","a")
    begin()
    toggle.click()
    focus()
    late()
    key("keydown","ControlLeft","Control",{ctrlKey:true})
    key("keydown","KeyC","c",{ctrlKey:true})
    key("keyup","KeyC","c",{ctrlKey:true})
    key("keyup","ControlLeft","Control")
    key("keydown","ArrowLeft","ArrowLeft")
    tools.querySelector("button").click()
    key("keyup","ArrowLeft","ArrowLeft")
    key("keydown","AltLeft","Alt",{altKey:true})
    field.blur()
    focus()
    key("keyup","AltLeft","Alt")
    tools.querySelectorAll("button")[1].click()
  } else if (step === "cover") {
    begin()
    document.querySelectorAll(".rdp-view .bar button")[2].click()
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
    const x = Math.floor(r.left+r.width/2), y = Math.ceil(r.top+10)
    const barY = Math.floor((box.top+r.top)/2)
    const bar = document.elementFromPoint(x,barY)
    if (bar !== viewport || getComputedStyle(bar).backgroundColor !== "rgb(8, 9, 11)" ||
        document.elementFromPoint(x,y) !== picture) throw Error("missing upper black bar or picture hit")
    const point = (node,type,clientX,clientY) => node.dispatchEvent(new PointerEvent(type,{
      pointerType:"mouse",pointerId:17,button:0,clientX,clientY,bubbles:true,cancelable:true,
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
    return {x:(x-r.left)/r.width,y:(y-r.top)/r.height}
  }
}

// The shared WSS fixture only accepts outbound text. After it closes, use
// an independent page-only inbound session, with no wire or file access.
function inboundOnly() {
  const xhr = window.XMLHttpRequest, socket = window.WebSocket
  const sid = "inbound-fixture"
  const probe = window.inboundProbe = {copies:0,unexpected:0}
  document.execCommand = command => {
    if (command === "copy") probe.copies++
    else probe.unexpected++
    return false
  }
  window.XMLHttpRequest = class {
    onloadend = null
    status = 200
    open(method,url) {
      if (method !== "POST" || new URL(url,location.href).pathname !== "/api/rdp/sessions")
        throw Error("unexpected fixture request")
    }
    setRequestHeader() {}
    getAllResponseHeaders() { return "content-type: application/json" }
    send(body) {
      const {sharing:s} = JSON.parse(body)
      if (s.drive !== false || s.fileClipboard !== false || s.textClipboard !== true ||
          s.textToRemote !== false || s.textFromRemote !== true) throw Error("expected inbound only")
      this.responseText = JSON.stringify({code:0,data:{sid,controlToken:"fixture",ticket:"fixture"}})
      window.XMLHttpRequest = xhr
      queueMicrotask(()=>this.onloadend())
    }
  }
  window.WebSocket = class {
    static OPEN = 1
    readyState = 1
    constructor() { queueMicrotask(()=>this.onopen()) }
    close() { this.readyState = 3 }
    send(raw) {
      const message = JSON.parse(raw)
      if (message.type === "attach") {
        const event = (type,payload) => this.onmessage({data:JSON.stringify({
          version:1,type,payload,sid,viewId:message.viewId,generation:1,requestId:1,
        })})
        probe.finish = () => {
          event("closed",{})
          window.XMLHttpRequest = xhr
          window.WebSocket = socket
        }
        queueMicrotask(()=>{
          event("ready",{width:256,height:240})
          event("capabilities",{textClipboard:true})
          const frame = new Uint32Array(12+256*240)
          frame.set([1,1,1,0,1,1,0,0,256,240,0,256*240*4])
          this.onmessage({data:frame.buffer})
        })
        return
      }
      if (message.type === "ack" && !probe.ack) {
        probe.ack = true
        this.onmessage({data:JSON.stringify({version:1,type:"clipboard",sid,viewId:message.viewId,
          generation:1,requestId:2,payload:{text:"sample"}})})
      } else if (message.type==="clipboard") probe.unexpected++
    }
  }
}

// The driver has already disabled clipboard on the original navigator.
// Supply only rejecting methods for the synchronous button invocation.
function denyClick(label) {
  const saved = Object.getOwnPropertyDescriptor(window,"navigator")
  if (!saved?.configurable || navigator.clipboard!==undefined) throw Error("clipboard guard missing")
  const calls = []
  const deny = async name => { calls.push(name); throw new DOMException("fixture","NotAllowedError") }
  const clipboard = {readText:()=>deny("read"),writeText:()=>deny("write")}
  const button = [...document.querySelectorAll(".rdp-view aside button")].find(b=>b.innerText.trim()===label)
  Object.defineProperty(window,"navigator",{configurable:true,value:{clipboard}})
  try { button.click() } finally { Object.defineProperty(window,"navigator",saved) }
  return calls
}

async function manualClipboard({en,wait,click,find,evaluate,state},session) {
  // The driver shadows navigator.clipboard before navigation. Never call a
  // clipboard method or the legacy fallback unless both are intercepted.
  assert.ok(await evaluate(`Object.getOwnPropertyDescriptor(navigator,"clipboard")?.value===undefined &&
    Object.hasOwn(navigator,"clipboard") && navigator.clipboard===undefined &&
    Object.hasOwn(document,"execCommand")`))
  await evaluate("document.execCommand=()=>false; true")
  const bar = async () => {
    await click(".rdp-view .bar button",en?"Clipboard":"剪贴板")
    await wait(()=>evaluate("!!("+find(".rdp-view aside textarea")+")"),"visible text field")
  }
  const button = label => click(".rdp-view aside button",label)
  const deny = label => evaluate("("+denyClick.toString()+")("+JSON.stringify(label)+")")
  const manual = () => wait(()=>evaluate("!!("+find(".rdp-view .note",en?"Copy or paste manually":"手动复制或粘贴")+")"),"manual fallback")
  const editable = ".rdp-view aside textarea:not([readonly])"
  const sent = () => state.inputs.filter(m=>m.type==="clipboard")
  await bar()
  assert.equal(await evaluate("document.querySelectorAll('.rdp-view aside textarea[readonly]').length"),0)
  assert.deepEqual(await deny(en?"Read local text":"读取本地文本"),["read"])
  await manual()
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
  session.owner.event("closed",{})
  await click(".rdp-view .center button",en?"Reconnect":"重新连接")
  await wait(()=>evaluate("!!document.querySelector('.rdp-view form')"),"fresh clipboard session")
  await click(".rdp-view form input[type=checkbox]","",2)
  await evaluate("("+inboundOnly.toString()+")()")
  await click(".rdp-view form button.primary")
  await wait(()=>evaluate("!!window.inboundProbe.ack"),"inbound fixture desktop")
  await bar()
  const selectable = `(()=>{
    const field=document.querySelector(".rdp-view aside textarea[readonly]")
    return !!field?.getClientRects().length && !field.disabled && field.value==="sample" &&
      !document.querySelector("${editable}")
  })()`
  await wait(()=>evaluate(selectable),"received text available for manual copy")
  assert.equal(await evaluate("inboundProbe.copies"),0)
  assert.equal(await evaluate("!!document.querySelector('.rdp-view .note')"),false)
  assert.deepEqual(await deny(en?"Copy":"复制"),["write"])
  await manual()
  assert.ok(await evaluate(selectable))
  await click(".rdp-view .note button")
  await button(en?"Copy":"复制")
  await manual()
  assert.ok(await evaluate(selectable))
  assert.deepEqual(await evaluate("[inboundProbe.copies,inboundProbe.unexpected]"),[1,0])
  await evaluate("inboundProbe.finish()")
  await wait(()=>evaluate("!document.querySelector('.rdp-view aside textarea')"),"clipboard panel retired")
  assert.equal(sent().length,1)
  assert.ok(sent()[0].generation===1 && sent()[0].payload.text==="manual")
}

export async function flow({en,wait,click,fill,find,size,evaluate,state}) {
  await fill(".rdp-view form input[type=password]","fixture")
  for (const i of [0,1]) await click(".rdp-view form input[type=checkbox]","",i)
  await click(".rdp-view form button.primary")
  await click(".card button",en?"Trust once":"仅本次信任")
  await wait(()=>state.acks.length===1,"initial desktop",20000)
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
    assert.deepEqual(state.inputs,expected,label)
  }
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
  release()
  await check("black bar, clamped drag, canceled move and single blur release")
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
