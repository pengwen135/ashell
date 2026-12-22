const identityKeys=["addr","port","username","domain"]
export const textLimit=131072
const exact=(value,keys)=>value && typeof value==="object" && !Array.isArray(value) &&
  Object.keys(value).length===keys.length && keys.every(key=>Object.hasOwn(value,key))

export function matchesHost(host, expected) {
  if(!expected || typeof expected!=="object" || Array.isArray(expected) ||
      Object.keys(expected).length!==identityKeys.length) return false
  const actual={addr:host.addr,port:host.port,username:host.username,domain:host.rdp_profile?.domain??""}
  return identityKeys.every(key=>Object.hasOwn(expected,key) && typeof expected[key]==="string" &&
    expected[key]===actual[key])
}

export function rejectLoopbackError(event) {
  if(event.type==="error" || event.type==="handoverFailed")
    throw Error("Unexpected loopback WebSocket session error")
}

// Model the wire receipt and the effect of the Helper using a controlled clock.
export function pasteFixture(now=()=>performance.now()) {
  let lastId=0, pending
  const current=(owner,generation,allowed)=>pending?.owner===owner &&
    pending.generation===generation && allowed===true && now()-pending.at<5000
  const finish=ok=>{
    const {id}=pending
    pending=undefined
    return {type:"textPasteResult",payload:{id,ok}}
  }
  return {
    begin(payload, owner, generation) {
      const {id,text,confirm}=payload??{}
      if(!(exact(payload,["id","text"]) || exact(payload,["id","text","confirm"]) && confirm===true) ||
          !Number.isInteger(id) || id<=lastId ||
          id>0xffffffff || typeof text!=="string" || !text || text.includes("\0")) return false
      lastId=id
      const bytes=Buffer.byteLength(text,"utf8")
      if(bytes>textLimit || pending) return false
      pending={id,confirm,owner,generation,at:now(),ready:false}
      return true
    },
    receipt(id,ok,owner,generation,allowed) {
      if(pending?.id!==id || pending.ready) return
      if(ok!==true || !current(owner,generation,allowed)) return finish(false)
      if(!pending.confirm) return finish(true)
      pending.ready=true
      return {type:"textPasteReady",payload:{id}}
    },
    commit(payload,owner,generation,allowed) {
      if(!exact(payload,["id"]) || pending?.id!==payload.id || !pending.ready ||
          pending.owner!==owner || pending.generation!==generation) return
      return finish(current(owner,generation,allowed))
    },
    cancel(payload,owner,generation) {
      if(!exact(payload,["id"]) || pending?.id!==payload.id ||
          pending.owner!==owner || pending.generation!==generation) return
      return finish(false)
    },
    reset() { pending=undefined },
  }
}
