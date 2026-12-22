import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { lstatSync, readdirSync, realpathSync, rmSync } from "node:fs"
import { basename, join, resolve } from "node:path"
import { setTimeout as sleep } from "node:timers/promises"

const edgeCache=["AppData","Local","Microsoft","Windows","INetCache","Content.IE5"]
const windowsProfile=String.raw`
import os, stat, sys
from pathlib import Path

def physical_directory(path):
    for folder in (*reversed(path.parents), path):
        entry = folder.lstat()
        if not stat.S_ISDIR(entry.st_mode) or entry.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError("redirected profile directory")

root = Path(sys.argv[1])
if len(sys.argv) == 2:
    physical_directory(root)
    sys.exit(0)
if sys.argv[2:] != ["unlink"]:
    raise ValueError("unexpected profile operation")

path = root.joinpath("AppData", "Local", "Microsoft", "Windows", "INetCache", "Content.IE5")
physical_directory(path.parent)
entry = path.lstat()
if entry.st_reparse_tag != stat.IO_REPARSE_TAG_MOUNT_POINT or not entry.st_file_attributes & stat.FILE_ATTRIBUTE_DIRECTORY:
    raise ValueError("expected directory junction")
try:
    os.rmdir(path)
except PermissionError:
    sys.exit(3)
`

function checkTree(path,knownJunction,junctions) {
  const entry=lstatSync(path)
  if(path===knownJunction && entry.isSymbolicLink()){
    junctions.push(path)
    return
  }
  assert.ok(entry.isDirectory() || entry.isFile(),"unexpected profile entry")
  assert.equal(realpathSync.native(path),path,"profile entry redirected")
  if(entry.isDirectory()) for(const name of readdirSync(path)) checkTree(join(path,name),knownJunction,junctions)
}

export function privateProfile(path, {browser,deadlineMs=15000, intervalMs=350, remove=rmSync}={}) {
  const requested=resolve(path)
  const windows=process.platform==="win32"
  if(windows){
    // Check the original path before realpath can resolve a reparse point.
    try{
      execFileSync("python",["-I","-B","-c",windowsProfile,requested],{
        windowsHide:true,stdio:"ignore",timeout:15000,
      })
    }catch(error){
      throw Error("use a physical temporary directory",{cause:error})
    }
  }
  const created=lstatSync(requested,{bigint:true})
  assert.ok(created.isDirectory())
  function sameProfile(entry){
    return entry?.isDirectory() && entry.dev===created.dev && entry.ino===created.ino &&
      entry.birthtimeNs===created.birthtimeNs
  }
  const root=realpathSync.native(requested)
  assert.ok(windows || root===requested,"use a physical temporary directory")
  assert.ok(sameProfile(lstatSync(root,{bigint:true})),"profile directory replaced")
  const knownJunction=windows && browser && basename(browser).toLowerCase()==="msedge.exe"
    ? join(root,...edgeCache) : undefined
  return async function clean() {
    const deadline=performance.now()+deadlineMs
    let reported=false
    for(;;) {
      try {
        const current=lstatSync(root,{bigint:true,throwIfNoEntry:false})
        if(!current) return
        assert.ok(sameProfile(current),"profile directory replaced")
        const junctions=[]
        checkTree(root,knownJunction,junctions)
        if(junctions.length){
          try{
            execFileSync("python",["-I","-B","-c",windowsProfile,root,"unlink"],{
              windowsHide:true,stdio:"ignore",timeout:Math.max(1,Math.ceil(deadline-performance.now())),
            })
          }catch(error){
            if(error.status===3) throw Object.assign(Error("Edge profile junction locked"),{code:"EPERM"})
            throw Error("Unexpected Edge profile junction")
          }
          assert.equal(lstatSync(knownJunction,{throwIfNoEntry:false}),undefined,"profile junction remained")
          assert.ok(sameProfile(lstatSync(root,{bigint:true})),"profile directory replaced")
        }
        remove(root,{recursive:true,maxRetries:0})
        assert.equal(lstatSync(root,{throwIfNoEntry:false}),undefined,"profile remained after cleanup")
        return
      } catch(error) {
        if(!["EPERM","EACCES","EBUSY","ENOTEMPTY","ENOENT"].includes(error.code)) throw error
        if(performance.now()>=deadline) throw Error("Private browser profile cleanup timed out: "+error.code)
        if(!reported) console.log("Waiting for private browser profile handles",error.code)
        reported=true
        await sleep(Math.min(intervalMs,Math.max(0,deadline-performance.now())))
      }
    }
  }
}
