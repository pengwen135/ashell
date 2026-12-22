import assert from "node:assert/strict"
import { mkdtempSync, mkdirSync, rmSync, rmdirSync, lstatSync, symlinkSync, writeFileSync, readFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { matchesHost, pasteFixture, rejectLoopbackError, textLimit } from "./test-rdp-ui-contract.mjs"
import { privateProfile } from "./test-rdp-ui-cleanup.mjs"
import { validPresentation } from "./test-rdp-tauri/presentation.mjs"
import { observePaste } from "./test-rdp-ui-loopback/paste.mjs"

test("host identity uses the raw strings and normalizes only absent domain",()=>{
  const host={addr:"fixture.invalid",port:"03389",username:"user"}
  const expected={...host,domain:""}
  assert.ok(matchesHost(host,expected))
  for(const value of [null,[],{...expected,port:3389},{...expected,port:"3389"},
    {...expected,addr:"FIXTURE.INVALID"},{...expected,username:"user "},{...expected,unrelated:""}])
    assert.equal(matchesHost(host,value),false)
  host.rdp_profile={domain:"LAB"}
  assert.equal(matchesHost(host,expected),false)
  assert.ok(matchesHost(host,{...expected,domain:"LAB"}))
})

test("positive loopback rejects every session error code",()=>{
  for(const event of [{type:"error",payload:{code:"RDP_INPUT_FAILED"}},{type:"error",payload:{code:"unknown"}},
    {type:"error"},{type:"handoverFailed"}]) assert.throws(()=>rejectLoopbackError(event),/session error/)
  assert.doesNotThrow(()=>rejectLoopbackError({type:"fileWarning",payload:{code:"RDP_FILE_IO"}}))
})

test("loopback records only exact paste receipts and request IDs",()=>{
  const rows=[]
  const request={type:"textPaste",payload:{id:1,text:"中文\n再一行😀",confirm:true}}
  observePaste(rows,"out",request)
  observePaste(rows,"in",{type:"textPasteReady",payload:{id:1}})
  observePaste(rows,"out",{type:"textPasteCommit",payload:{id:1}})
  observePaste(rows,"in",{type:"textPasteResult",payload:{id:1,ok:true}})
  assert.deepEqual(rows,[["textPaste",1],["textPasteReady",1],["textPasteCommit",1],["textPasteResult",1,true]])
  for(const payload of [{...request.payload,confirm:false},{id:1,text:request.payload.text},
    {...request.payload,id:0},{...request.payload,other:true}]){
    assert.throws(()=>observePaste(rows,"out",{type:"textPaste",payload}),/Invalid/)
  }
  assert.throws(()=>observePaste(rows,"out",{type:"textPasteReady",payload:{id:1}}),/direction/)
  assert.equal(rows.length,4)
})

test("paste receipt is exact, bounded and scoped to a single owner",()=>{
  let now=0
  const paste=pasteFixture(()=>now)
  const owner={}, guest={}
  const offer=(id,text="一\n二",view=owner,generation=1)=>paste.begin({id,text,confirm:true},view,generation)
  const result=(id,ok)=>({type:"textPasteResult",payload:{id,ok}})
  const ready=id=>({type:"textPasteReady",payload:{id}})
  assert.equal(paste.begin({id:1,text:"a",confirm:false},owner,1),false)
  assert.equal(paste.begin({id:1,text:"a",other:true},owner,1),false)
  assert.equal(offer(0),false)
  assert.equal(offer(2.5),false)
  assert.equal(offer(0x100000000),false)
  assert.equal(offer(1,"中".repeat(43691)),false)
  assert.equal(offer(2,"中".repeat(43690)+"x".repeat(textLimit-131070)),true)
  assert.equal(paste.receipt(1,true,owner,1,true),undefined)
  assert.equal(paste.commit({id:2},owner,1,true),undefined)
  assert.deepEqual(paste.receipt(2,true,owner,1,true),ready(2))
  assert.equal(paste.receipt(2,true,owner,1,true),undefined)
  assert.equal(paste.commit({id:2},guest,2,true),undefined)
  assert.equal(paste.commit({id:2,extra:true},owner,1,true),undefined)
  assert.equal(paste.cancel({id:2},guest,2),undefined)
  assert.deepEqual(paste.commit({id:2},owner,1,true),result(2,true))
  assert.equal(paste.commit({id:2},owner,1,true),undefined)
  assert.equal(offer(2),false)
  assert.equal(offer(3),true)
  assert.deepEqual(paste.receipt(3,false,owner,1,true),result(3,false))
  assert.equal(offer(4),true)
  now+=5000
  assert.deepEqual(paste.receipt(4,true,owner,1,true),result(4,false))
  assert.equal(offer(5),true)
  assert.deepEqual(paste.receipt(5,true,guest,2,true),result(5,false))
  assert.equal(offer(6),true)
  assert.deepEqual(paste.receipt(6,true,owner,1,false),result(6,false))
  assert.equal(offer(7),true)
  assert.deepEqual(paste.cancel({id:7},owner,1),result(7,false))
  assert.equal(paste.receipt(7,true,owner,1,true),undefined)
  assert.equal(paste.begin({id:8,text:"legacy"},guest,2),true)
  assert.deepEqual(paste.receipt(8,true,guest,2,true),result(8,true))
  assert.equal(offer(9),true)
  assert.deepEqual(paste.receipt(9,true,owner,1,true),ready(9))
  now+=5000
  assert.deepEqual(paste.commit({id:9},owner,1,true),result(9,false))
})

test("only Edge's exact private cache junction can be unlinked", {skip:process.platform!=="win32"},async t=>{
  const parent=mkdtempSync(join(process.env.RDP_UI_TMP||tmpdir(),"rdp-clean-"))
  const junctions=[]
  t.after(()=>{
    for(const removeJunction of junctions)removeJunction()
    rmSync(parent,{recursive:true})
  })
  const profile=join(parent,"profile"), neighbor=join(parent,"neighbor")
  const cache=join(profile,"AppData","Local","Microsoft","Windows","INetCache")
  mkdirSync(cache,{recursive:true})
  mkdirSync(join(neighbor,"child"),{recursive:true})
  writeFileSync(join(neighbor,"guard"),"retained")
  function fixtureJunction(path){
    symlinkSync(neighbor,path,"junction")
    const created=lstatSync(path,{bigint:true})
    const removeJunction=()=>{
      const entry=lstatSync(path,{bigint:true,throwIfNoEntry:false})
      if(!entry)return
      assert.ok(entry.isSymbolicLink() && entry.dev===created.dev && entry.ino===created.ino &&
        entry.birthtimeNs===created.birthtimeNs,"fixture junction replaced")
      rmdirSync(path)
    }
    junctions.push(removeJunction)
    return removeJunction
  }
  const expected=join(cache,"Content.IE5")
  fixtureJunction(expected)
  await assert.rejects(privateProfile(profile,{browser:"chrome.exe"})(),/unexpected profile entry/)
  const foreign=join(cache,"unexpected")
  const removeForeign=fixtureJunction(foreign)
  assert.throws(()=>privateProfile(join(foreign,"child"),{browser:"msedge.exe"}),/physical temporary directory/)
  const clean=privateProfile(profile,{browser:"msedge.exe"})
  await assert.rejects(clean(),/unexpected profile entry/)
  assert.ok(lstatSync(expected).isSymbolicLink())
  removeForeign()
  await clean()
  assert.equal(lstatSync(profile,{throwIfNoEntry:false}),undefined)
  assert.equal(readFileSync(join(neighbor,"guard"),"utf8"),"retained")
})

test("old native presentations and optional finite metrics are accepted",()=>{
  const base={epoch:1,seq:2,full:true,backend:"DX12",cursorVersion:1}
  assert.ok(validPresentation(base,true))
  assert.ok(validPresentation({...base,perf:{drawMs:0,queueMs:1.5,merged:2,rttMs:10}},true))
  assert.ok(validPresentation({...base,perf:{drawMs:1}},true))
  for(const perf of [null,[],{drawMs:-1},{queueMs:Infinity},{merged:"1"},{rttMs:NaN},{other:0}])
    assert.equal(validPresentation({...base,perf},true),false)
  assert.equal(validPresentation({...base,pixels:[]},true),false)
})

test("cleanup retries one locked profile and leaves its neighbor alone",async t=>{
  const parent=mkdtempSync(join(process.env.RDP_UI_TMP||tmpdir(),"rdp-clean-"))
  t.after(()=>rmSync(parent,{recursive:true}))
  const profile=join(parent,"profile"), neighbor=join(parent,"neighbor")
  mkdirSync(profile)
  mkdirSync(neighbor)
  let calls=0
  await privateProfile(profile,{intervalMs:1,deadlineMs:1000,remove(path,options){
    if(++calls===1) throw Object.assign(Error("locked fixture"),{code:"EPERM"})
    rmSync(path,options)
  }})()
  assert.equal(calls,2)
  assert.equal(lstatSync(profile,{throwIfNoEntry:false}),undefined)
  assert.ok(lstatSync(neighbor).isDirectory())
})
