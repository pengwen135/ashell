import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { constants, copyFileSync, lstatSync, mkdirSync, readFileSync } from "node:fs"
import { basename, dirname, join, resolve } from "node:path"

const digest=file=>createHash("sha256").update(readFileSync(file)).digest("hex")

export function pinnedBinary(binary,manifest,names) {
  assert.ok(manifest && basename(binary)===names[0],"reuse requires a binary and its pinned manifest")
  const pins=JSON.parse(readFileSync(manifest,"utf8"))
  assert.deepEqual(Object.keys(pins).sort(),[...names].sort(),"unexpected router pin set")
  verifyPins(dirname(resolve(binary)),pins)
  return resolve(binary)
}

function verifyPins(directory,pins) {
  for(const [name,sha] of Object.entries(pins)){
    assert.ok(/^(?:ossl-modules\/)?[\w-][\w.-]*$/.test(name) && /^[0-9a-f]{64}$/.test(sha),
      "invalid artifact pin")
    const path=join(directory,name)
    assert.ok(lstatSync(path).isFile() && digest(path)===sha,"artifact digest mismatch")
  }
}

export function copyPinnedPeer(from,manifest,to) {
  assert.ok(manifest,"reuse requires a pinned peer manifest")
  const pins=JSON.parse(readFileSync(manifest,"utf8"))
  for(const name of ["peer.exe","ashell-rdp.exe","rdp-manifest.json","ossl-modules/legacy.dll"])
    assert.ok(Object.hasOwn(pins,name),"incomplete peer pin set")
  verifyPins(from,pins)
  mkdirSync(join(to,"ossl-modules"),{recursive:true})
  for(const name of Object.keys(pins)) copyFileSync(join(from,name),join(to,name),constants.COPYFILE_EXCL)
  verifyPins(to,pins)
}
