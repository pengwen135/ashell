// The only persisted values are scenario indices, epochs, sequence numbers
// and revisions. Never forward a message, identity, token or exception.
export function observeCursor({guest,marker,until,sleep}){
  const sockets=new WeakMap(), peers=new Map()
  const positive=n=>Number.isInteger(n) && n>0 && n<=0xffffffff
  const exact=(value,keys)=>value && typeof value==="object" && !Array.isArray(value) &&
    keys.length===Object.keys(value).length && keys.every(k=>Object.hasOwn(value,k))
  let failed=false
  function fail(reason){
    if(!failed)void marker(999,reason)
    failed=true
  }
  function focus(){
    if(document.hasFocus() || document.querySelector("[data-native-pointer]"))fail(1)
  }
  window.addEventListener("focus",()=>fail(1))
  new MutationObserver(records=>{
    if(records.some(r=>r.oldValue!==null || r.target.hasAttribute("data-native-pointer")))fail(2)
  }).observe(document,{subtree:true,attributes:true,attributeOldValue:true,attributeFilter:["data-native-pointer"]})
  const code=(base,s)=>base+10*s.peer+s.generation
  function attach(socket,view){
    if(!view || typeof view!=="string" || sockets.has(socket))return fail(3)
    sockets.set(socket,{view,generation:1,active:!guest})
  }
  function receive(socket,msg){
    const {type,payload:p,sid,viewId,generation,requestId}=msg
    if(msg.pixels!==undefined || p?.pixels!==undefined || p?.shape?.pixels!==undefined)return fail(12)
    if(!["nativePresented","nativeCursor","cursor","certificate","ownership","ready","nativeFallback"].includes(type))return
    focus()
    const s=sockets.get(socket)
    if(!s || msg.version!==1 || viewId!==s.view || !sid || typeof sid!=="string" ||
        generation!==s.generation+Number(type==="ownership") ||
        !(typeof requestId==="string" || Number.isSafeInteger(requestId)) || !p)return fail(4)
    if(!s.peer){
      if(guest ? type!=="ready" || p.preview!==true : type!=="certificate")return fail(5)
      s.peer=socket.second?2:1
      if(peers.has(s.peer) || [...peers.values()].some(other=>other.sid===sid))return fail(6)
      s.sid=sid
      peers.set(s.peer,s)
    }
    if(s.sid!==sid || s.peer!==(socket.second?2:1))return fail(7)
    if(type==="ownership"){
      if(s.peer!==1 || generation>3 || p.active!==!s.active || p.active!==!!p.controlToken ||
          (p.active && !s.preview))return fail(8)
      Object.assign(s,{generation,active:p.active,preview:false,epoch:0,revision:0})
      return
    }
    if(type==="ready" && p.preview===true){
      if(s.active || s.preview)return fail(9)
      s.preview=true
      void marker(code(500,s))
      return
    }
    if(type==="certificate" || type==="ready")return
    if(!s.active || s.preview)return fail(10)
    if(type==="nativeFallback"){
      s.epoch=s.revision=0
      return
    }
    if(!positive(p.epoch) || !exact(msg,["version","type","payload","sid","viewId","generation","requestId"]))return fail(11)
    if(type==="cursor"){
      // A detached canvas can receive the fixture's default snapshot.
      if(!exact(p,["epoch","shape","position"]) || !exact(p.shape,["kind"]) ||
          !["default","hidden"].includes(p.shape.kind) ||
          !(p.position===null || exact(p.position,["x","y"]) &&
            [p.position.x,p.position.y].every(n=>Number.isInteger(n) && n>=0 && n<8192)))return fail(12)
      void marker(code(600,s),p.epoch)
      return
    }
    if(type==="nativePresented"){
      if(!exact(p,["epoch","seq","full","backend","cursorVersion"]) || p.backend!=="DX12" ||
          p.cursorVersion!==1 || typeof p.full!=="boolean" || !positive(p.seq))return fail(13)
      if(p.full){s.epoch=p.epoch;s.revision=0}
      if(s.epoch!==p.epoch)return fail(14)
      void marker(code(p.full?100:700,s),p.epoch,p.seq)
      return
    }
    if(!exact(p,["epoch","revision","hideLocal"]) || p.hideLocal!==false ||
        s.epoch!==p.epoch || !positive(p.revision))return fail(15)
    s.revision=p.revision
    void marker(code(200,s),p.epoch,p.revision)
  }
  async function settle(peer){
    const s=await until(()=>failed || (peers.get(peer)?.revision && peers.get(peer)))
    focus()
    if(failed || !s.active)throw Error("cursor")
    const {epoch,revision}=s
    await marker(code(300,s),epoch,revision)
    await sleep(220)
    focus()
    if(failed || !s.active || s.epoch!==epoch || s.revision!==revision)throw Error("cursor")
    await marker(code(400,s),epoch,revision)
  }
  return {start(){focus();return marker(100,1,0)},attach,receive,settle}
}
