import assert from "node:assert/strict"
import {readFileSync} from "node:fs"
import {Readable} from "node:stream"
import {test} from "node:test"
import {publicationReceipts,readHelperPackets,requireTextPublishReady,textPublishSetup} from "./text-publish.mjs"

test("text publication uses the desktop stamped handshake with only outbound text",()=>{
  const ipc=readFileSync(new URL("../../src-tauri/src/service/rdp/ipc.rs",import.meta.url),"utf8")
  const stamp=ipc.match(/if stamp_text\s*\{\s*command\.env\(\s*"(ASHELL_RDP_[A-Z_]+)"\s*,\s*"([^"]+)"\s*\)/)
  const paste=ipc.match(/const PASTE_V1:\s*&str\s*=\s*"([^"]+)"/)
  const sync=ipc.match(/const SYNC_V1:\s*&str\s*=\s*"([^"]+)"/)
  assert.ok(stamp && paste && sync,"Desktop Helper handshake changed")

  const {env,clipboard}=textPublishSetup("private scratch","fixture provider")
  assert.equal(env[stamp[1]],stamp[2])
  assert.deepEqual(clipboard,{textClipboard:true,textToRemote:true,textFromRemote:false,fileClipboard:false})

  const ready={textPasteV1:paste[1],textClipboardSyncV1:sync[1]}
  requireTextPublishReady(ready)
  assert.throws(()=>requireTextPublishReady({textClipboardSyncV1:ready.textClipboardSyncV1}),
    /did not negotiate textPasteV1/)
  for(const marker of [undefined,true,"ashell-cliprdr-sync-v1"])
    assert.throws(()=>requireTextPublishReady({...ready,textClipboardSyncV1:marker}),
      /did not negotiate stamped textClipboardSyncV1/)
})

test("text publication receipts require an armed gate, exact ID and result",()=>{
  const rows=[]
  const receipts=publicationReceipts(row=>rows.push(row))
  assert.throws(()=>receipts.accept({id:1,ok:true}),/Unexpected textPublished/)
  receipts.expect(1,false)
  assert.throws(()=>receipts.expect(2,true),/still pending/)
  assert.throws(()=>receipts.accept({id:1,ok:true}),/Unexpected textPublished/)
  receipts.accept({id:1,ok:false})
  receipts.expect(2,true)
  assert.throws(()=>receipts.accept({id:1,ok:true}),/Unexpected textPublished/)
  assert.throws(()=>receipts.accept({id:2,ok:true,text:"private marker"}),
    {message:"Invalid textPublished envelope"})
  receipts.accept({id:2,ok:true})
  assert.throws(()=>receipts.accept({id:2,ok:true}),/Unexpected textPublished/)
  assert.equal(receipts.count,2)
  assert.deepEqual(rows,["textPublished id=1 ok=false","textPublished id=2 ok=true"])
})

function packet(kind,body){
  const header=Buffer.alloc(5)
  header.writeUInt32LE(body.length+1)
  header[4]=kind
  return Buffer.concat([header,body])
}

test("text publication IPC separates fragmented receipts and frame ACK sequences",async()=>{
  const message={type:"textPublished",payload:{id:4,ok:true}}
  const receipt=packet(1,Buffer.from(JSON.stringify(message)))
  const frame=Buffer.alloc(24)
  frame.writeUInt32LE(1)
  frame.writeUInt32LE(12,8)
  const input=Readable.from([receipt.subarray(0,4),receipt.subarray(4,8),
    Buffer.concat([receipt.subarray(8),packet(2,frame)])])
  const observed=[]
  await readHelperPackets(input,(type,payload)=>observed.push({type,payload}),seq=>observed.push(seq))
  assert.deepEqual(observed,[message,12])
})

test("text publication IPC rejects malformed and truncated packets without logging body",async()=>{
  const fail=()=>assert.fail("Invalid packet reached a callback")
  for(const [bytes,message] of [
    [packet(3,Buffer.from("private marker")),"Invalid Helper packet header"],
    [packet(1,Buffer.from("private marker")),"Invalid Helper JSON packet"],
    [packet(1,Buffer.from([0x22,0xc0,0x22])),"Invalid Helper JSON packet"],
    [packet(1,Buffer.from("{}")).subarray(0,6),"Truncated Helper packet"],
  ]) await assert.rejects(readHelperPackets(Readable.from([bytes]),fail,fail),{message})
})
