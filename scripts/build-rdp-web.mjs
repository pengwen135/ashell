// Run before npm run build when shipping the optional browser GPU renderer.
// Requires an existing Rust wasm32-unknown-unknown target and a matching
// wasm-bindgen CLI. Neither npm nor this script installs tools.
import { execFileSync } from "node:child_process"
import { copyFileSync, mkdirSync, readFileSync } from "node:fs"
import { fileURLToPath } from "node:url"
import { join, resolve } from "node:path"

const root = fileURLToPath(new URL("../", import.meta.url))
const crate = join(root, "crates", "rdp-web")
const target = resolve(root, process.env.CARGO_TARGET_DIR || "crates/rdp-web/target")
const generated = join(target, "rdp-web-bindings")
const output = join(root, "public", "rdp-wasm")
const triple = "wasm32-unknown-unknown"
const options = { cwd: root, stdio: "inherit", windowsHide: true }
const bindgen = process.env.WASM_BINDGEN || "wasm-bindgen"

execFileSync(bindgen, ["--version"], options)
execFileSync(process.env.CARGO || "cargo", [
  "build", "--locked", "--release", "--target", triple, "--target-dir", target,
  "--manifest-path", join(crate, "Cargo.toml"),
], options)
execFileSync(bindgen, [
  join(target, triple, "release", "rdp_web.wasm"),
  "--target", "web", "--out-dir", generated, "--out-name", "rdp_web", "--no-typescript",
], options)
const binary = "rdp_web_bg.wasm"
const glue = "rdp_web.js"
if (!WebAssembly.validate(readFileSync(join(generated, binary))) ||
    !readFileSync(join(generated, glue), "utf8").includes("createDesktop")) {
  throw Error("Invalid rdp-web bindings")
}
mkdirSync(output, { recursive: true })
for (const name of [binary, glue]) copyFileSync(join(generated, name), join(output, name))
console.log("RDP Wasm bindings generated in public/rdp-wasm/")
