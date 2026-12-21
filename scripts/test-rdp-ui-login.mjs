// Synthetic Axum only. Observe the real HTTP response, WSS upgrade, CDP
// frames and private IPC receipt without forwarding any credentials to logs.
import assert from "node:assert/strict"

export function observeLogin(state,{click,evaluate,wait}){
  let active, index=0
  function mark(run,label){
    console.log("Axum login",run.index,label,Math.round(performance.now()-run.start),"ms")
  }
  function fail(run,label){
    if(!run.failure){
      run.failure=label
      mark(run,label)
      state.errors.push("Axum login "+label)
    }
  }
  function request(method,path){
    const run=active
    if(!run) return
    const kind=method==="GET" && path==="/api/rdp/capabilities"?"caps":
      method==="POST" && path==="/api/rdp/sessions"?"create":null
    if(!kind) return
    if(run.kind!==kind || run.sent) return fail(run,"unexpected request")
    run.sent=true
    mark(run,kind+" request")
    return {
      fail:()=>fail(run,kind+" transport error"),
      finish(status,body){
        mark(run,kind+" HTTP "+status)
        let reply
        try{reply=JSON.parse(body)}catch{return fail(run,kind+" invalid JSON")}
        const data=reply?.data
        if(status!==200 || reply?.code!==0 || !data) return fail(run,kind+" rejected")
        if(kind==="caps"){
          if(data.available!==true || data.clipboardDirections!==true || data.fileTransfer!==true ||
             data.textClipboard!==true) return fail(run,"capabilities unavailable")
        }else{
          if(![data.sid,data.ticket,data.controlToken].every(s=>typeof s==="string" && s.length))
            return fail(run,"invalid session response")
          run.sid=data.sid
          run.ticket=data.ticket
        }
        run.done=true
      }
    }
  }
  function upgrade(status){
    const run=active
    if(run?.kind!=="create") return
    if(!run.done || run.upgraded || status!==101) return fail(run,"unexpected upgrade")
    run.upgraded=true
    mark(run,"WSS 101")
  }
  function sent(id,event){
    const run=active
    if(run?.kind!=="create" || event.type!=="attach") return
    if(!run.upgraded || run.socket || !id || event.ticket!==run.ticket || !event.viewId)
      return fail(run,"invalid attach")
    run.ticket=undefined
    run.socket=id
    run.view=event.viewId
    mark(run,"attach")
  }
  function received(id,event){
    const run=active
    if(run?.kind!=="create" || !run.socket || id!==run.socket) return
    if(event.type==="error"){
      const code=event.payload?.code
      return fail(run,["RDP_HELPER_EXITED","RDP_ACCESS_DENIED","RDP_RUNTIME_UNAVAILABLE"].includes(code)
        ?code:"session error")
    }
    if(event.type==="closed") return fail(run,"session closed")
    if(event.type!=="certificate" && event.type!=="ready") return
    if(event.version!==1 || event.generation!==1 || event.sid!==run.sid || event.viewId!==run.view ||
       run.result || event.type!==run.expected) return fail(run,"unexpected certificate or ready")
    run.result=event.type
    mark(run,event.type)
  }
  async function observe(kind,trigger,options){
    assert.ok(!active)
    const run=active={kind,index:++index,start:performance.now(),...options}
    const step=(check,label,ms)=>wait(()=>{
      if(run.failure) throw Error("Axum login "+run.failure)
      return check()
    },"Axum "+label,ms)
    try{
      await trigger()
      await step(()=>run.sent,kind+" request")
      // Match the Web client's 30s HTTP budget only for runtime verification.
      // The socket, certificate and Vue assertions retain their own deadlines.
      await step(()=>run.done,kind+" response",process.platform==="win32"?30000:6500)
      if(kind==="caps") return
      await step(()=>run.upgraded,"WSS upgrade")
      await step(()=>run.socket,"attach")
      const receipt=()=>state.events().slice(run.offset)
      await step(()=>{
        const invalid=/^invalid (target|credential|sharing|drive)$/m.exec(receipt())
        if(invalid) throw Error("Invalid IPC "+invalid[1])
        return /^connect (true|false)$/m.test(receipt())
      },"IPC connect")
      mark(run,"IPC connect observed")
      await step(()=>/^cert-sent (true|false)$/m.test(receipt()),"IPC certificate sent")
      mark(run,"IPC certificate observed")
      await step(()=>run.result,"WSS "+run.expected)
      const rows=receipt().split(/\r?\n/)
      assert.deepEqual(rows.filter(x=>x.startsWith("connect ")),["connect "+run.incoming])
      assert.deepEqual(rows.filter(x=>x.startsWith("cert-sent ")),["cert-sent "+run.drive])
      assert.equal(state.decisions.length,run.decisions,"unsolicited browser decision")
      const automatic=run.expected==="ready"
      assert.deepEqual(rows.filter(x=>x.startsWith("decision ")),automatic?["decision true"]:[])
      assert.equal(state.certs.length,run.certs+Number(!automatic))
      if(!automatic){
        const cert=state.certs.at(-1)
        assert.ok(cert.host==="rdp.invalid" && cert.port===3389 && cert.subject==="CN=rdp.invalid" &&
          cert.issuer==="IPC Test CA" && /^[0-9A-F]{64}$/.test(cert.fingerprint),"IPC certificate identity")
      }
    }catch(error){
      mark(run,"failed")
      throw error
    }finally{active=undefined}
  }
  async function submit({drive=false,incoming=false,automatic=false}={}){
    const choices=await evaluate(`Array.from(document.querySelectorAll('.rdp-view form input[type=checkbox]'))
      .filter(el=>el.getClientRects().length).map(el=>el.checked)`)
    assert.deepEqual(choices,[drive,!incoming,incoming],"drive and directional grants")
    await observe("create",()=>click(".rdp-view form button.primary"),{
      drive,incoming,expected:automatic?"ready":"certificate",
      offset:state.events().length,decisions:state.decisions.length,certs:state.certs.length
    })
  }
  return {request,upgrade,sent,received,submit,credentials:trigger=>observe("caps",trigger)}
}
