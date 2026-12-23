// Dedicated Windows x64 Helper / CLIPRDR fixture. No browser or desktop clipboard.
import {execFileSync} from "node:child_process"
import {mkdirSync,realpathSync,readdirSync} from "node:fs"
import {dirname,isAbsolute,join,relative,resolve,sep} from "node:path"
import {fileURLToPath} from "node:url"
import {privateProfile} from "../test-rdp-ui-cleanup.mjs"
import {startPeer} from "./peer.mjs"
import {runTextPublish} from "./text-publish.mjs"

const [output]=process.argv.slice(2)
if(process.platform!=="win32" || process.arch!=="x64" || process.argv.length!==3 || !isAbsolute(output))
  throw Error("Usage on Windows x64: node text-publish-run.mjs <new absolute private directory>")
const work=resolve(output)
const parent=dirname(work)
const repo=realpathSync.native(fileURLToPath(new URL("../../",import.meta.url)))
const sdk=realpathSync.native(process.env.RDP_UI_SDK || "D:/tools/ashell-rdp-build/loopback")
const outside=(root,path)=>{
  const rel=relative(root,path)
  return isAbsolute(rel) || rel===".." || rel.startsWith(".."+sep)
}
if(realpathSync.native(parent).toLowerCase()!==parent.toLowerCase() || !outside(repo,work) || !outside(sdk,work))
  throw Error("Use a new private directory under an existing physical parent outside the repository and SDK")

// Python 3.13+ gives mode 0700 a private ACL on Windows. mkdir fails if
// the caller supplies an existing path, including any previous evidence.
execFileSync("python",["-I","-B","-c","import os,sys;os.mkdir(sys.argv[1],0o700)",work],{windowsHide:true})
const clean=privateProfile(work)
let peer, failure
try{
  const scratch=join(work,"scratch")
  const loop=join(work,"loop")
  mkdirSync(scratch)
  peer=await startPeer(loop,"text-publish")
  await runTextPublish(peer,scratch,join(loop,"bin","ossl-modules"))
  if(readdirSync(scratch).length) throw Error("Helper left files in private scratch")
}catch(error){
  failure=error
}finally{
  for(const finish of [()=>peer?.close(),clean]){
    try{await finish()}
    catch(error){
      console.error("Private fixture teardown failed")
      failure??=error
    }
  }
}
if(failure) throw failure
