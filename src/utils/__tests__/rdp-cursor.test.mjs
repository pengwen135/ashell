import assert from "node:assert/strict"
import {test} from "node:test"
import {CursorOverlay,parseCursor} from "../rdpCursor.ts"
import {rdpEnvelope,readEvent} from "../rdp.ts"

const shape={kind:"rgba",width:1,height:1,hotX:0,hotY:0,pixels:"/wCAgA=="}
const message={epoch:7,position:{x:639,y:359},shape}
const parse=value=>parseCursor(value,7,640,360)

test("remote hint survives layout until movement or a null hint",t=>{
  const box={left:10,top:20,width:320,height:180,right:330,bottom:200}
  const picture={getBoundingClientRect:()=>box,hasAttribute:()=>false,setAttribute(){},removeAttribute(){},append(){}}
  const layer={style:{},setAttribute(){},addEventListener(){},getContext:()=>({putImageData(){}})}
  const globals={document:{elementFromPoint:()=>picture,createElement:()=>layer},ImageData:class {}}
  for(const [name,value] of Object.entries(globals)){
    const prior=Object.getOwnPropertyDescriptor(globalThis,name)
    Object.defineProperty(globalThis,name,{value,configurable:true})
    t.after(()=>{if(prior)Object.defineProperty(globalThis,name,prior);else delete globalThis[name]})
  }
  const overlay=new CursorOverlay(picture)
  overlay.move(30,40)
  overlay.update(message,7,640,360)
  overlay.layout()
  assert.equal(layer.style.transform,"translate3d(319.5px,179.5px,0)")
  overlay.move(31,41)
  assert.equal(layer.style.transform,"translate3d(21px,21px,0)")
  overlay.update(message,7,640,360)
  overlay.update({...message,position:null},7,640,360)
  assert.equal(layer.style.transform,"translate3d(21px,21px,0)")
})

test("cursor accepts straight RGBA, maximum size, null position and both system states",()=>{
  assert.deepEqual([...parse(message).shape.pixels],[255,0,128,128])
  for(const kind of ["default","hidden"]){
    const snapshot={shape:{kind},position:null}
    assert.deepEqual(parse({...snapshot,epoch:7}),snapshot)
  }
  const max={...shape,width:96,height:96,hotX:95,hotY:95,pixels:Buffer.alloc(96*96*4).toString("base64")}
  assert.equal(parse({...message,shape:max}).shape.pixels.length,36864)
  assert.ok(parseCursor({...message,epoch:0xffffffff},0xffffffff,640,360))
})
test("cursor rejects out of bounds positions, hotspots, shapes and noncanonical Base64",()=>{
  for(const position of [undefined,[],{},false,{x:0,y:360},{x:640,y:0},{x:-1,y:0},{x:1.2,y:2},{x:0,y:"1"}])
    assert.equal(parse({...message,position}),null)
  for(const change of [{kind:"system"},{width:0},{height:-1},{width:97},{height:97},{width:"1"},
    {height:0.5},{hotX:-1},{hotX:1},{hotY:1},{hotY:0.2},{hotX:null},
    ...[undefined,{},[],0,"","/wCAgA","/wCAgB==","_wCAgA==","/wCAgA= ","AAAAAAAA","A".repeat(50000)].map(pixels=>({pixels}))])
    assert.equal(parse({...message,shape:{...shape,...change}}),null)
  for(const value of [null,[],{},false,{...message,shape:null},{...message,shape:[]}]) assert.equal(parse(value),null)
})
test("foreign epochs and owners cannot replace or clear the current cursor",()=>{
  for(const epoch of [0,-1,0x100000000,1.5,"7"]) assert.equal(parse({...message,epoch}),null)
  for(const epoch of [6,8]) assert.equal(parse({...message,epoch}),undefined)
  const raw=rdpEnvelope("s","v",1,"cursor",null,3)
  for(const args of [["s","v",2],["other","v",3],["s","other",3]]) assert.throws(()=>readEvent(raw,...args))
  assert.equal(parse(readEvent(raw,"s","v",3).payload),null)
})
