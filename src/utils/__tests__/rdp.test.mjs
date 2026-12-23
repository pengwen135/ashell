// Run with Node 24: node --test src/utils/__tests__/rdp.test.mjs
import { test } from "node:test"
import assert from "node:assert/strict"
import { defaultProfile, hostProtocol, parseAccount, position, scan, validSize, rdpStreamUrl, rdpEnvelope, attachTicket, readEvent } from "../rdp.ts"
import { parseFrame, canvasRenderer } from "../rdpFrame.ts"
import zh from "../../locales/zh-CN/rdp.ts"
import en from "../../locales/en-US/rdp.ts"
import { preferenceKey, readPreferences, savePreferences, sharingDefaults, validPaste, expectedHost, sameHost, sharingRequest } from "../rdp.ts"
import { desktopPreferences, saveDesktopPreference, readDisplay, saveDisplay } from "../rdp.ts"

test("display memory is scoped to the account and display configuration, with safe storage fallback", async t=>{
  const saved=new Map(), prior=Object.getOwnPropertyDescriptor(globalThis,"localStorage")
  Object.defineProperty(globalThis,"localStorage",{configurable:true,value:{
    getItem:key=>saved.get(key)??null,setItem:(key,value)=>saved.set(key,value),
  }})
  t.after(()=>{if(prior) Object.defineProperty(globalThis,"localStorage",prior);else delete globalThis.localStorage})
  const host={id:1,protocol:"rdp",addr:"private.invalid",username:"private-user",port:"3389"}
  const key=await preferenceKey(host), profile={...defaultProfile(),domain:"SECRET"}
  const display={width:1600,height:900,scale:"original"}
  assert.ok(saveDisplay(key,profile,display))
  assert.deepEqual(readDisplay(key,profile),display)
  assert.doesNotMatch(JSON.stringify([...saved]),/private|SECRET/)
  for(const patch of [{id:2},{username:"another"},{rdp_profile:{domain:"different"}}])
    assert.equal(readDisplay(await preferenceKey({...host,...patch}),profile),undefined)
  for(const patch of [{width:1440},{height:800},{scale:"original"},{dynamic_resolution:false}])
    assert.equal(readDisplay(key,{...profile,...patch}),undefined)
  const fixed={...profile,dynamic_resolution:false}
  assert.ok(saveDisplay(key,fixed,display))
  assert.deepEqual(readDisplay(key,fixed),{width:1280,height:720,scale:"original"})
  const [field,raw]=[...saved][0]
  for(const patch of [{width:0},{height:200.1},{width:8192,height:8192},{scale:"stretch"}]){
    saved.set(field,JSON.stringify({...JSON.parse(raw),...patch}))
    assert.equal(readDisplay(key,fixed),undefined)
  }
  saved.set(field,"{")
  assert.equal(readDisplay(key,profile),undefined)
  localStorage.getItem=localStorage.setItem=()=>{throw Error("disabled")}
  assert.equal(readDisplay(key,profile),undefined)
  assert.equal(saveDisplay(key,profile,display),false)
})

test("file clipboard grants are independent of text and drive and omit both fields when off",()=>{
  for(const drive of [true,false]) for(const directional of [true,false])
    for(const toRemote of [true,false]) for(const fromRemote of [true,false]){
      const enabled=toRemote||fromRemote
      assert.deepEqual(sharingRequest(directional,drive,false,true,{toRemote,fromRemote}),{
        drive,textClipboard:true,...(directional?{textToRemote:false,textFromRemote:true}:{}),
        fileClipboard:enabled,...(enabled?{fileClipboardToRemote:toRemote,fileClipboardFromRemote:fromRemote}:{}),
      })
    }
  assert.deepEqual(sharingRequest(false,false,false,false,{toRemote:1,fromRemote:"true"}),
    {drive:false,textClipboard:false,fileClipboard:false})
  for(const locale of [zh,en]){
    for(const reason of ["empty","changed","canceled","expired","failed","check","offered","clipboardReady"])
      assert.ok(locale["fileStage_"+reason])
    assert.match(locale.fileReceiveConfirm,/替换本机剪贴板|Replace your local clipboard/)
    assert.match(locale.fileStage_offered,/远端文件管理器粘贴|Paste in the remote file manager/)
    assert.match(locale.fileStage_clipboardReady,/本机文件管理器粘贴|Paste in your local file manager/)
  }
})

test("default, old hosts, explicit unknown protocols and RDP", () => {
  assert.deepEqual(defaultProfile(), { domain: "", width: 1280, height: 720, scale: "fit", dynamic_resolution: true })
  assert.equal(hostProtocol(undefined), "ssh")
  assert.equal(hostProtocol(""), undefined)
  assert.equal(hostProtocol("vnc"), undefined)
  for (const protocol of ["rdp","ssh","serial","telnet"]) assert.equal(hostProtocol(protocol), protocol)
  assert.deepEqual(Object.keys(zh).sort(), Object.keys(en).sort())
})
test("domain conflicts and UPN", () => {
  assert.deepEqual(parseAccount("ACME\\u", "acme"), { username: "u", domain: "ACME" })
  assert.deepEqual(parseAccount("u@corp", "CORP"), { username: "u@corp", domain: "" })
  for (const name of ["ACME\\u","u@corp","\\u","u@","u@b@c","u\\v\\x","u\\v@b"," "])
    assert.equal(parseAccount(name, "other"), undefined)
  assert.equal(validSize(4096,4096),true)
  assert.equal(validSize(8192,4096),false)
  assert.equal(validSize(null,600),false)
})
test("origin and credential boundaries", () => {
  assert.equal(rdpStreamUrl("wss://app:8080/?token=NO", "https://app:8080"), "wss://app:8080/api/rdp/stream")
  assert.equal(rdpStreamUrl("ws://127.0.0.1:8080"), "ws://127.0.0.1:8080/api/rdp/stream")
  for (const bad of ["ws://app","wss://user:pass@app","wss://elsewhere"])
    assert.throws(() => rdpStreamUrl(bad,"https://app"))
  assert.throws(() => rdpStreamUrl("ws://lan"))
  assert.deepEqual(JSON.parse(rdpEnvelope("s","v",3,"releaseAll",{})), {
    version: 1, type: "releaseAll", sid: "s", viewId: "v", generation: 1, requestId: 3, payload: {},
  })
})
test("black bars, scrolled viewport, drag clamping and extended keys", () => {
  const box = {left:20,top:-10,width:400,height:225}
  assert.equal(position(box,1600,900,19,80,false),undefined)
  assert.deepEqual(position(box,1600,900,120,90,false),{x:400,y:400})
  assert.deepEqual(position(box,1600,900,19,350,true),{x:0,y:899})
  assert.deepEqual(scan("Delete",true),{scanCode:83,extended:true,down:true})
  assert.deepEqual(scan("KeyA",false),{scanCode:30,extended:false,down:false})
})
const empty = { epoch:0, seq:0, synced:false }
const last = { epoch:3, seq:10, synced:true }
const rgba = [0,0,2,1,0,8,0xff0000ff,0xffff0000]
function packet(words) {
  const data = new ArrayBuffer(words.length*4)
  words.forEach((value,i) => new DataView(data).setUint32(i*4,value,true))
  return data
}
const full = [1,3,10,0,1,1,...rgba]
const delta = [1,3,11,10,0,1,1,0,1,1,0,4,0xffffffff]
test("single rectangle keyframes reuse the payload but must cover the full desktop",()=>{
  const data=packet(full)
  assert.equal(parseFrame(data,2,1,empty).parts[0].bytes.buffer,data)
  assert.throws(()=>parseFrame(data,2,2,empty),/incomplete/)
})
test("complete keyframe required before the correct delta", () => {
  const frame = parseFrame(packet(full),2,1,empty)
  assert.equal(frame.parts[0].bytes[0],255)
  assert.equal(frame.parts[0].bytes[6],255)
  assert.throws(() => parseFrame(packet(delta),2,1,empty))
  assert.equal(parseFrame(packet(delta),2,1,last).parts[0].x,1)
  assert.equal(parseFrame(packet(full),2,1,last),undefined)
  const rebuilding = { ...last, synced: false }
  assert.equal(parseFrame(packet([1,3,11,0,1,1,...rgba]),2,1,rebuilding),undefined)
  assert.equal(parseFrame(packet([1,4,11,0,1,1,...rgba]),2,1,rebuilding).seq,11)
  assert.throws(() => parseFrame(packet([1,4,11,10,1,1,...rgba]),2,1,rebuilding))
  assert.equal(parseFrame(packet([1,2,99,0,1,1,...rgba]),2,1,last),undefined)
  for (const header of [[1,3,12,10],[1,3,11,8],[1,4,11,10]])
    assert.throws(() => parseFrame(packet([...header,...delta.slice(4)]),2,1,last))
})
test("reject truncated, excess, invalid flags, overlap, bounds, bad PNG and missing pixels", () => {
  const half = [0,0,1,1,0,4,0]
  assert.equal(parseFrame(packet([1,3,10,0,1,2,...half,1,...half.slice(1)]),2,1,empty).parts.length,2)
  for (const words of [[],full.slice(0,-1),[...full,1],[2,...full.slice(1)],[1,3,0,0,1,1,...rgba],
    [1,3,10,0,1,2,...half,...half],[1,3,10,0,1,1,...half],[1,3,10,0,2,1,...rgba],
    [1,3,10,0,1,1,1,...rgba.slice(1)],[...full.slice(0,10),1,8,0,0],[...full.slice(0,10),2,8,0,0]])
    assert.throws(() => parseFrame(packet(words),2,1,empty))
})
test("PNG decode failure never publishes a partial batch", async () => {
  let commits = 0
  globalThis.document = {createElement:()=>({getContext:()=>({drawImage(){}})})}
  globalThis.createImageBitmap = async () => ({width:1,height:1,close(){}})
  try {
    const renderer = canvasRenderer({width:2,height:1,getContext:()=>({drawImage(){ commits++ }})})
    const part = {x:0,y:0,width:1,height:1,codec:1,bytes:new Uint8Array()}
    const frame = {full:true,parts:[part,{...part,x:1,width:2}]}
    await assert.rejects(renderer.render(frame,()=>true))
    assert.equal(commits,0)
    frame.parts[1].width = 1
    await renderer.render(frame,()=>false)
    assert.equal(commits,0)
    await renderer.render(frame,()=>true)
    assert.equal(commits,1)
  } finally { delete globalThis.createImageBitmap; delete globalThis.document }
})

test("sharing persists only direction booleans, isolated by host, address, port and account", async t => {
  const saved = new Map()
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage")
  Object.defineProperty(globalThis, "localStorage", { configurable:true, value:{
    getItem:key=>saved.get(key) ?? null, setItem:(key,value)=>saved.set(key,value),
  }})
  t.after(()=>{if(previous) Object.defineProperty(globalThis,"localStorage",previous); else delete globalThis.localStorage})
  const host={protocol:"rdp",id:12,addr:"server.invalid",port:"3389",username:"example-user",rdp_profile:{domain:"EXAMPLE"}}
  const key=await preferenceKey(host)
  assert.ok(key)
  assert.deepEqual(readPreferences(key),sharingDefaults())
  assert.equal(desktopPreferences(key).decided,false)
  assert.deepEqual(desktopPreferences(key).automatic,sharingDefaults(false))
  assert.ok(saveDesktopPreference(key,"boundary",sharingDefaults()))
  assert.ok(saveDesktopPreference(key,"audio",{audible:38,muted:true}))
  assert.equal(desktopPreferences(key).audible,38)
  assert.equal(desktopPreferences(key).muted,true)
  const other=await preferenceKey({...host,username:"different"})
  assert.equal(desktopPreferences(other).audible,100)
  assert.equal(desktopPreferences(other).decided,false)
  assert.equal(savePreferences(key,{toRemote:false,fileFromRemote:false,path:"private",ticket:"private"}),true)
  assert.equal(savePreferences(key,{fromRemote:false}),true)
  assert.deepEqual(readPreferences(key),{toRemote:false,fromRemote:false,fileToRemote:true,fileFromRemote:false})
  assert.deepEqual(desktopPreferences(key).automatic,readPreferences(key))
  assert.doesNotMatch(JSON.stringify([...saved]),/example-user|server\.invalid|EXAMPLE|private|ticket|path/)
  for(const patch of [{id:13},{port:"3391"},{addr:"other.invalid"},{username:"second"},{rdp_profile:{domain:"OTHER"}}])
    assert.deepEqual(readPreferences(await preferenceKey({...host,...patch})),sharingDefaults())
  saved.set(key,'{"toRemote":"true","fromRemote":1}')
  assert.deepEqual(readPreferences(key),sharingDefaults(false))
  saved.set(key,"invalid")
  assert.deepEqual(readPreferences(key),sharingDefaults(false))
  saved.delete(key)
  localStorage.setItem=()=>{throw Error("denied")}
  assert.equal(savePreferences(key,{toRemote:false}),false)
  assert.deepEqual(readPreferences(key),sharingDefaults(false))
})

test("a paste preserves Chinese text and surrogate pairs within the WS Unicode limit",()=>{
  const value=("文".repeat(1023)+"🌐\r\n").repeat(32)
  assert.ok(validPaste(value))
  assert.ok(validPaste("🌐".repeat(32768)))
  for(const value of ["","a\0b","a".repeat(131073),"文".repeat(50000)])assert.equal(validPaste(value),false)
})

test("create identity preserves raw strings and only defaults a missing domain",()=>{
  const host={id:1,protocol:"rdp",addr:"Guest.Example",port:"03389",username:"Alice"}
  assert.deepEqual(expectedHost(host),{addr:host.addr,port:host.port,username:host.username,domain:""})
  assert.ok(sameHost(host,{...host,rdp_profile:{domain:""}}))
  for(const changed of [{id:2},{protocol:"ssh"},{addr:"guest.example"},{port:"3389"},{username:"alice"},{rdp_profile:{domain:" "}}])
    assert.equal(sameHost(host,{...host,...changed}),false)
})

test("one-time attach and stale or foreign control events", () => {
  assert.deepEqual(JSON.parse(attachTicket("ticket","v")), {type:"attach",ticket:"ticket",viewId:"v"})
  assert.throws(() => attachTicket("", "v"))
  const event = JSON.parse(rdpEnvelope("s","v",1,"ready",{width:1280,height:720}))
  assert.equal(readEvent(JSON.stringify(event),"s","v").payload.width,1280)
  for (const bad of [{version:2},{viewId:"other"},{sid:"other"},{generation:0},{requestId:null},{payload:[]}])
    assert.throws(() => readEvent(JSON.stringify({...event,...bad}),"s","v"))
})
