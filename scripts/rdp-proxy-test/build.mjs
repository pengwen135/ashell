// Only the disposable harness is extended. Product router and middleware stay intact.
import { prepare } from "../test-rdp-ui-rust.mjs"
import { realpathSync, readFileSync, writeFileSync, readdirSync, mkdirSync, copyFileSync } from "node:fs"
import { createHash } from "node:crypto"
import { basename, dirname, resolve, join } from "node:path"
import { fileURLToPath } from "node:url"
import assert from "node:assert/strict"

const work = resolve(process.argv[2])
const base=resolve(process.env.RDP_PROXY_TMP || "D:/tools/ashell-rdp-build")
assert.match(base,/^[A-Z]:\\/i)
assert.equal(dirname(work).toLowerCase(),base.toLowerCase())
assert.equal(realpathSync.native(work).toLowerCase(),work.toLowerCase())
assert.match(basename(work),/^ops-proxy-[0-9a-f]{8}$/)
const root = fileURLToPath(new URL("../../", import.meta.url))
assert.ok(!work.toLowerCase().startsWith(root.toLowerCase()))
const hash = data => createHash("sha256").update(data).digest("hex")
function inventory(dir) {
  const rows = {}
  for (const item of readdirSync(join(work,dir), {withFileTypes:true})) {
    const path = dir+"/"+item.name
    if (item.isDirectory()) Object.assign(rows,inventory(path))
    else {
      assert.ok(item.isFile())
      rows[path] = hash(readFileSync(join(work,path)))
    }
  }
  return rows
}
const inputs = () => ({...inventory("src-tauri"), ...inventory("crates"), ...inventory("harness")})
const manifest = join(work,"inputs.json")
if (process.argv[3] === "--manifest") {
  const files = JSON.parse(readFileSync(manifest,"utf8"))
  // build.rs stages resources under resources/*/bin. Check every original input.
  for (const [path,sha] of Object.entries(files))
    assert.equal(hash(readFileSync(join(work,path))),sha,path)
  Object.assign(files,inventory("cargo/registry/cache"))
  const registries = readdirSync(join(work,"cargo/registry/src"))
  assert.equal(registries.length,1)
  const sdk = "cargo/registry/src/"+registries[0]+"/winpty-rs-1.0.8/target/debug/"
  for (const path of ["target/debug/ui-router.exe","target/debug/conpty.dll","target/debug/winpty.dll",
                      sdk+"conpty.lib",sdk+"conpty.dll",sdk+"OpenConsole.exe"])
    files[path] = hash(readFileSync(join(work,path)))
  const data = JSON.stringify({format:1,files},null,2)+"\n"
  writeFileSync(join(work,"fixture.json"),data,{flag:"wx"})
  console.log("fixture.json SHA256",hash(data))
  process.exit(0)
}
prepare(root,work)
const lib = join(work,"src-tauri/src/lib.rs")
const source = readFileSync(lib,"utf8")
const start = source.indexOf("pub async fn ui_router()")
assert.ok(start>0)
const harness = source.slice(start)
  .replace("crypto_key: [42; 32]", "crypto_key: key.trim().as_bytes().try_into().unwrap()")
  .replace("    let listener", "    service::rdp::recover(&db_path);\n    let listener")
  .replace("    let config", "    let mut key = String::new(); std::io::stdin().read_line(&mut key).unwrap();\n    let config")
  .replace("        .await.unwrap();", `        .with_graceful_shutdown(async {
            tokio::task::spawn_blocking(|| {
                let mut cmd = String::new();
                std::io::stdin().read_line(&mut cmd).unwrap();
            }).await.unwrap();
            service::rdp::shutdown();
        }).await.unwrap();
    service::rdp::shutdown();`)
  .replace(/    service::ai_provider::list_engines[^\n]+/, "")
  .replace("    println!",'    let app = app.fallback_service(tower_http::services::ServeDir::new("dist").append_index_html_on_directories(true));\n    println!')
for (const marker of ["key.trim()", "let mut key", "ServeDir", "rdp::recover", "with_graceful_shutdown"])
  assert.ok(harness.includes(marker))
assert.ok(!harness.includes("list_engines("))
writeFileSync(lib,source.slice(0,start)+harness)
const bin = join(work,"src-tauri/src/bin/ui-router.rs")
const helper = readFileSync(bin,"utf8")
  .replace("    let mut input", `    let scratch = std::path::PathBuf::from(std::env::var_os("ASHELL_RDP_SCRATCH").unwrap());
    std::fs::write(scratch.join("fixture.pid"), std::process::id().to_string()).unwrap();
    let mut input`)
  .replace("        match kind {", `        match kind {
            "text" if accepted && p["text"] == "fixture-exit-73" => std::process::exit(73),`)
assert.ok(helper.includes("fixture.pid") && helper.includes("exit(73)"))
writeFileSync(bin,helper)
mkdirSync(join(work,"harness"))
for (const file of ["rdp-proxy-test/build.mjs","rdp-proxy-test/build.ps1","test-rdp-ui-rust.mjs"])
  copyFileSync(join(root,"scripts",file),join(work,"harness",file.split("/").at(-1)))
writeFileSync(manifest,JSON.stringify(inputs(),null,2)+"\n",{flag:"wx"})
