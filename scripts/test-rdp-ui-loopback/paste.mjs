import assert from "node:assert/strict"
import {gesture} from "../test-rdp-ui-shortcuts.mjs"

const sample="中文\n再一行😀"
const success=["CTRL_DOWN","V_DOWN","V_UP","CTRL_UP"]

// Store only the validated message kind, ID and result. Never keep the body,
// socket identity, generation or clipboard text in the evidence.
export function observePaste(rows, direction, event) {
  const {type,payload}=event
  const keys=type==="textPaste"?["confirm","id","text"]:type==="textPasteResult"?["id","ok"]:["id"]
  if(JSON.stringify(Object.keys(payload).sort())!==JSON.stringify(keys) ||
     !Number.isInteger(payload.id) || payload.id<1 || payload.id>0xffffffff)
    throw Error("Invalid paste envelope")
  const incoming=type==="textPasteReady" || type==="textPasteResult"
  if(direction!==(incoming?"in":"out")) throw Error("Invalid paste direction")
  if(type==="textPaste" && (payload.confirm!==true || payload.text!==sample))
    throw Error("Invalid synthetic paste vector")
  if(type==="textPasteResult" && typeof payload.ok!=="boolean") throw Error("Invalid paste result")
  rows.push([type,payload.id,...(type==="textPasteResult"?[payload.ok]:[])])
}

export async function runPaste({peer,wait,find,click,evaluate,state,sleep}) {
  const expectedWire=[]
  const expectedPeer=[]
  const keyEdges=()=>peer.pasteEvents.filter(e=>/^(CTRL|V)_/.test(e))
  const wire=async(label,...rows)=>{
    expectedWire.push(...rows)
    await wait(()=>state.pasteWire.length>=expectedWire.length,label)
    assert.deepEqual(state.pasteWire,expectedWire)
  }
  const seen=async tag=>{
    await wait(()=>peer.pasteEvents.includes(tag),tag)
    expectedPeer.push(tag)
  }
  // The normal loopback flow already proved focus and key delivery by
  // requiring the ordinary A down/up canary at the peer.
  await wait(()=>evaluate(`document.hasFocus() &&
    document.activeElement===document.querySelector(".rdp-view .keyboard")`),"loopback shortcut focus")
  const submit=async id=>{
    await evaluate("("+gesture.toString()+")(null,"+JSON.stringify(sample)+",true)")
    await wire("confirmed paste request",["textPaste",id])
    await seen("OFFER "+id)
    await sleep(180)
    assert.deepEqual(state.pasteWire,expectedWire,"receipt gate")
    assert.deepEqual(keyEdges(),id===1?[]:success,"key edges before receipt")
  }
  await submit(1)
  peer.allowReceipt(1)
  await seen("RECEIPT_OK 1")
  await wire("ready, commit and completion",["textPasteReady",1],["textPasteCommit",1],["textPasteResult",1,true])
  for(const edge of success) await seen(edge)
  await seen("VECTOR_OK")
  assert.deepEqual(peer.pasteEvents,expectedPeer,"receipt before exact key edges and Unicode vector")

  await submit(2)
  peer.allowReceipt(2)
  await seen("RECEIPT_FAIL 2")
  await wire("negative receipt",["textPasteResult",2,false])
  const drawer=".rdp-view aside"
  await wait(()=>evaluate("!!("+find(drawer+" textarea:not([readonly])")+")"),"manual fallback")
  await click(drawer+" .dismiss")
  await wait(()=>evaluate(`document.hasFocus() &&
    document.activeElement===document.querySelector(".rdp-view .keyboard")`),"focus after fallback")

  await submit(3)
  await evaluate("document.querySelector('.rdp-view .keyboard').blur()")
  await wire("explicit cancellation",["textPasteCancel",3],["textPasteResult",3,false])
  peer.allowReceipt(3)
  await seen("RECEIPT_OK 3")
  await sleep(450)
  assert.deepEqual(state.pasteWire,expectedWire,"late receipt escaped cancellation")
  assert.deepEqual(peer.pasteEvents,expectedPeer,"additional offer, result or key edge")
  assert.equal(await evaluate("clip.reads+clip.writes.length+clip.fallback"),0)
  console.log("CLIPRDR receipt, Unicode vector, exact remote chord, refusal and late receipt verified")
  return ()=>{
    assert.deepEqual(state.pasteWire,expectedWire,"unexpected paste traffic through disconnect")
    assert.deepEqual(peer.pasteEvents,expectedPeer,"unexpected peer paste traffic through exit")
  }
}
