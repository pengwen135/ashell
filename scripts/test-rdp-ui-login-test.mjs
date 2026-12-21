// node --test scripts/test-rdp-ui-login-test.mjs (no browser or network).
import {test} from "node:test"
import assert from "node:assert/strict"
import {observeLogin} from "./test-rdp-ui-login.mjs"

const envelope={version:1,generation:1,sid:"synthetic",viewId:"home"}
const cert={host:"rdp.invalid",port:3389,subject:"CN=rdp.invalid",issuer:"IPC Test CA",fingerprint:"CD".repeat(32)}
const session={sid:envelope.sid,ticket:"private-ticket",controlToken:"private-control"}
const caps={available:true,clipboardDirections:true,textClipboard:true,fileTransfer:true}
const body=data=>Buffer.from(JSON.stringify({code:0,data}))

function fixture({choices=[true,true,false],receipt="connect false\ncert-sent true\n",
                  type="certificate",scope={},skip="",duplicate=false,browser=false,ticket=session.ticket}={}){
  let log="connect false\ncert-sent true\ndecision true\n"
  const state={errors:[],events:()=>log,decisions:[],certs:[]}
  const waits=[]
  const login=observeLogin(state,{
    evaluate:async()=>choices,
    async wait(check,label,ms=6500){
      waits.push([label,ms])
      if(!check()) throw Error(label)
    },
    async click(){
      const post=login.request("POST","/api/rdp/sessions")
      if(skip==="response") return
      post.finish(200,body(session))
      if(skip==="upgrade") return
      login.upgrade(101)
      if(skip==="attach") return
      login.sent("socket",{type:"attach",ticket,viewId:"home"})
      log+=receipt
      if(browser) state.decisions.push({accept:true})
      if(skip==="event") return
      const event={...envelope,...scope,type}
      login.received("socket",event)
      if(type==="certificate") state.certs.push(cert)
      if(duplicate) login.received("socket",event)
    }
  })
  return {login,state,waits}
}

test("capabilities, explicit drive and send, fresh IPC receipt and prompt",async()=>{
  const {login,state,waits}=fixture()
  await login.credentials(()=>login.request("GET","/api/rdp/capabilities").finish(200,body(caps)))
  await login.submit({drive:true})
  assert.deepEqual(state.errors,[])
  assert.deepEqual(waits.filter(([,ms])=>ms!==6500).map(([label])=>label),
    process.platform==="win32"?["Axum caps response","Axum create response"]:[])
})

test("receive-only and server-side pin replay use different receipts",async()=>{
  await fixture({choices:[false,false,true],receipt:"connect true\ncert-sent false\n"}).login.submit({incoming:true})
  const pinned={choices:[false,true,false],type:"ready",receipt:"connect false\ncert-sent false\ndecision true\n"}
  await fixture(pinned).login.submit({automatic:true})
  await assert.rejects(fixture({...pinned,browser:true}).login.submit({automatic:true}),/unsolicited/)
  await assert.rejects(fixture({...pinned,type:"certificate"}).login.submit({automatic:true}),/unexpected/)
  await assert.rejects(fixture({...pinned,receipt:"connect false\ncert-sent false\n"}).login.submit({automatic:true}))
})

test("reject wrong grants, stale receipts, missing stages, cross-session and automatic acceptance",async()=>{
  for(const bad of [
    {choices:[true,false,true]}, {receipt:""}, {receipt:"invalid credential\n"},
    {receipt:"connect true\ncert-sent true\n"}, {receipt:"connect false\ncert-sent false\n"},
    {receipt:"connect false\ncert-sent true\ndecision true\n"},
    {scope:{generation:2}}, {scope:{sid:"stale"}}, {scope:{viewId:"other"}},
    {ticket:"stale"}, {duplicate:true}, {browser:true}, {type:"ready"}, {type:"error"}, {type:"closed"},
    ...["response","upgrade","attach","event"].map(skip=>({skip}))
  ]) await assert.rejects(fixture(bad).login.submit({drive:true}))
})

test("capability errors are terminal and redact response content",async()=>{
  for(const response of [body({...caps,available:false,reason:"private-token"}),Buffer.from("private-token")]){
    const {login,state}=fixture()
    await assert.rejects(login.credentials(()=>login.request("GET","/api/rdp/capabilities").finish(200,response)),
      /capabilities unavailable|invalid JSON/)
    assert.doesNotMatch(state.errors.join(" "),/private-token/)
  }
})
