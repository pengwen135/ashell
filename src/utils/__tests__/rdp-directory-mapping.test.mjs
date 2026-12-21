import assert from "node:assert/strict"
import { test } from "node:test"
import { createDirectoryMapping, mappingPermission, mappingSupport } from "../rdpDirectoryMapping.ts"

const caps = { directoryMappingVersion:1, directoryMappingReadOnly:true, directoryMappingWrite:true,
  directoryMappingWriteScope:"createFiles", handover:true, fileTransfer:true }
const owner = { sid:"test", controlToken:"test", ticket:"never-forward" }
const mode = "readOnly", remoteName = "AShellDir", mappingId = "a".repeat(32)
const selected = { mappingId, mode, remoteName }
const bound = { mode, remoteName, status:"bound" }
function fixture(choose=()=>selected,bind=()=>bound) {
  const calls=[], states=[]
  const api=createDirectoryMapping(stage=>states.push(stage),async(command,args)=>{
    calls.push([command,args])
    if(command==="rdp_mapping_choose") return choose(args)
    if(command==="rdp_mapping_bind") return bind(args)
    return true
  })
  return { ...api,calls,states,select:()=>api.choose(1,mode),consume:()=>api.bind(owner,1,mode) }
}

test("requires exact desktop v1 guarantees, independent of clipboard and exchange grants",()=>{
  for(const key of Object.keys(caps)) for(const value of [undefined,null,false,"1",key==="directoryMappingVersion"?true:1]){
    const result=mappingSupport(true,{...caps,[key]:value})
    assert.deepEqual(result,{readOnly:key==="directoryMappingWrite"||key==="directoryMappingWriteScope",readWrite:false})
  }
  assert.deepEqual(mappingSupport(false,caps),{readOnly:false,readWrite:false})
  assert.deepEqual(mappingSupport(true,caps),{readOnly:true,readWrite:true})
  for(const value of [true,false,1,"Allowed","allowed ",null,{}]) assert.equal(mappingPermission(value),"unknown")
  for(const value of ["negotiating","allowed","denied","unknown"]) assert.equal(mappingPermission(value),value)
})

test("only an explicit createFiles scope paired with true enables writing on this desktop",()=>{
  const {directoryMappingWriteScope,directoryMappingWrite,...base}=caps
  const readOnly={readOnly:true,readWrite:false}
  for(const partial of [base,{...base,directoryMappingWrite},{...base,directoryMappingWriteScope},
    Object.assign(Object.create({directoryMappingWriteScope}),base,{directoryMappingWrite}),
    Object.assign(Object.create({directoryMappingWrite}),base,{directoryMappingWriteScope})])
    assert.deepEqual(mappingSupport(true,partial),readOnly)
  for(const value of ["createFiles ","CreateFiles","readWrite","all",true,["createFiles"],{}])
    assert.deepEqual(mappingSupport(true,{...caps,directoryMappingWriteScope:value}),readOnly)
  for(const value of ["true",1,{},[]])
    assert.deepEqual(mappingSupport(true,{...caps,directoryMappingWrite:value}),readOnly)
})

test("write requests never retry as read-only or accept extended native receipts",async()=>{
  const write={...selected,mode:"readWrite"},expected={...bound,mode:"readWrite"}
  for(const reply of [null,selected,{...write,remoteName:"ASHDIR"},{...write,scope:"createFiles"}]){
    const ui=fixture(()=>reply)
    await ui.choose(1,"readWrite")
    assert.equal(await ui.bind(owner,1,"readWrite"),false)
    assert.equal(await ui.consume(),false)
    assert.deepEqual(ui.calls,[["rdp_mapping_choose",{hostId:1,mode:"readWrite"}],
      ...(reply?[["rdp_mapping_discard",{mappingId}]]:[])])
  }
  for(const reply of [null,bound,{...expected,remoteName:"ASHDIR"},{...expected,status:"ok"},{...expected,path:"private"}]){
    const ui=fixture(()=>write,()=>reply)
    await ui.choose(1,"readWrite")
    assert.equal(await ui.bind(owner,1,"readWrite"),false)
    assert.equal(await ui.consume(),false)
    assert.deepEqual(ui.calls.map(c=>c[0]),["rdp_mapping_choose","rdp_mapping_bind","rdp_mapping_discard"])
  }
})

test("single-use binding only forwards the contracted fields, including write choice",async()=>{
  for(const mode of ["readOnly","readWrite"]){
    const ui=fixture(()=>({...selected,mode}),()=>({...bound,mode}))
    await ui.choose(1,mode)
    const saving=ui.bind(owner,1,mode)
    assert.equal(await ui.bind(owner,1,mode),false)
    assert.equal(await saving,true)
    assert.equal(await ui.bind(owner,1,mode),false)
    ui.clear()
    assert.deepEqual(ui.calls,[["rdp_mapping_choose",{hostId:1,mode}],
      ["rdp_mapping_bind",{sid:"test",controlToken:"test",mappingId}]])
    assert.deepEqual(ui.states,["idle","choosing","selected","binding","idle","idle"])
  }
})

test("strict responses, no paths or arbitrary errors reach view state",async()=>{
  for(const reply of [null,{},false,{...selected,mappingId:"A".repeat(32)},{...selected,mappingId:"0".repeat(31)},
    {...selected,mode:"readWrite"},{...selected,remoteName:"other"},{...selected,path:"private"}]){
    const ui=fixture(()=>reply)
    await ui.select()
    assert.equal(ui.states.at(-1),reply===null?"idle":"error")
    assert.equal(await ui.consume(),false)
    if(reply?.mappingId===mappingId) assert.deepEqual(ui.calls.at(-1),["rdp_mapping_discard",{mappingId}])
  }
  for(const reply of [null,true,{...bound,status:"ok"},{...bound,mode:"readWrite"},
    {...bound,remoteName:"other"},{...bound,path:"private"},new Error("private")]){
    const ui=fixture(undefined,()=>{if(reply instanceof Error) throw reply; return reply})
    await ui.select()
    assert.equal(await ui.consume(),false)
    assert.deepEqual(ui.calls.at(-1),["rdp_mapping_discard",{mappingId}])
    assert.equal(JSON.stringify(ui.states).includes("private"),false)
  }
})

test("invalid inputs, replacement, late chooser and interrupted bind cannot reuse a ticket",async()=>{
  const late=Promise.withResolvers(), next={...selected,mappingId:"b".repeat(32)}
  let n=0
  const ui=fixture(()=>++n===1?late.promise:next)
  await ui.choose(0,mode)
  await ui.choose(1,"write")
  assert.equal(ui.calls.length,0)
  const pending=ui.select()
  await ui.select()
  late.resolve(selected)
  await pending
  assert.deepEqual(ui.calls.at(-1),["rdp_mapping_discard",{mappingId}])
  assert.equal(ui.states.at(-1),"selected")
  assert.equal(await ui.bind(owner,2,mode),false)
  assert.deepEqual(ui.calls.at(-1),["rdp_mapping_discard",{mappingId:next.mappingId}])
  const response=Promise.withResolvers(), interrupted=fixture(undefined,()=>response.promise)
  await interrupted.select()
  const binding=interrupted.consume()
  interrupted.clear()
  assert.equal(await binding,false)
  response.resolve(bound)
  assert.equal(await interrupted.consume(),false)
  assert.equal(interrupted.calls.length,3)
})
