const fields=["drawMs","queueMs","merged","rttMs"]
const positive=n=>Number.isInteger(n) && n>0 && n<=0xffffffff

export function validPresentation(payload, cursor=false) {
  if(!payload || typeof payload!=="object" || Array.isArray(payload) ||
      !positive(payload.epoch) || !positive(payload.seq) || typeof payload.full!=="boolean" ||
      payload.backend!=="DX12") return false
  if(cursor && payload.cursorVersion!==1) return false
  if(Object.hasOwn(payload,"cursorVersion") && payload.cursorVersion!==1) return false
  if(!Object.keys(payload).every(key=>["epoch","seq","full","backend","cursorVersion","perf"].includes(key))) return false
  if(!Object.hasOwn(payload,"perf")) return true
  const perf=payload.perf
  return !!perf && typeof perf==="object" && !Array.isArray(perf) &&
    Object.entries(perf).every(([key,value])=>fields.includes(key) && Number.isFinite(value) && value>=0)
}
