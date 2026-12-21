"""Windows x64, offline only. Run from a shell prepared by scripts/rdp-env.ps1."""
import json
import os
from pathlib import Path
import shutil
import sys

repo = Path(__file__).resolve().parents[2]
work = Path(os.environ["RDP_TAURI_TMP"]).resolve()
if sys.platform != "win32" or sys.version_info < (3, 13) or work.exists():
    raise SystemExit("Set RDP_TAURI_TMP to a new external Windows directory (Python >= 3.13)")
if work.is_relative_to(repo) or work.is_relative_to(Path(os.environ["CARGO_HOME"]).resolve().parent):
    raise SystemExit("Work directory must be outside repository and SDK")
work.mkdir(mode=0o700)
cargo = work/"cargo"
for name in ("index", "cache"):
    shutil.copytree(Path(os.environ["CARGO_HOME"])/"registry"/name, cargo/"registry"/name)
src = work/"src-tauri"
for name in ("src-tauri/src","src-tauri/assets","src-tauri/icons","src-tauri/resources",
             "src-tauri/build.rs","src-tauri/Cargo.toml","src-tauri/Cargo.lock",
             "crates/rdp-renderer/src","crates/rdp-renderer/Cargo.toml"):
    source = repo/name
    if source.is_dir():
        shutil.copytree(source, work/name)
    else:
        shutil.copyfile(source, work/name)
target = work/"target/debug"
target.mkdir(parents=True)
for path in (src/"resources/winpty/x86_64").iterdir():
    if path.suffix in (".exe",".dll",".lib"):
        shutil.copyfile(path,target/path.name)
for name in ("OpenConsole.exe","conpty.dll"):
    shutil.copyfile(src/"resources/conpty/x86_64"/name,target/name)
config = src/"src/config/mod.rs"
text = config.read_text(encoding="utf-8")
start = text.index("let home = dirs::home_dir()")
end = text.index('let dir = home.join(".ashell");', start)
text = text[:start]+'let dir = PathBuf::from(std::env::var_os("UI_DATA").unwrap());'+text[end+len('let dir = home.join(".ashell");'):]
assert "dirs::home_dir()" not in text
config.write_text(text,encoding="utf-8")
manifest = src/"Cargo.toml"
manifest.write_text(manifest.read_text(encoding="utf-8").replace('["staticlib", "cdylib", "rlib"]','["rlib"]'),encoding="utf-8")
(src/"tauri.conf.json").write_text(json.dumps({
    "identifier":"local.rdp.integration","productName":"RdpProbe","version":"0.1.0",
    "build":{"frontendDist":"../dist"},"app":{"windows":[],"macOSPrivateApi":True,"security":{
        "assetProtocol":{"enable":True,"scope":[]},"capabilities":[
        {"identifier":"probe","windows":["main","ashell-rdp-*"],"permissions":["core:event:default","core:window:allow-close"]}]}},
    "bundle":{"active":False,"icon":["icons/icon.ico"]}}))
(work/"dist").mkdir()
(work/"dist/index.html").write_text("<!doctype html>")
(work/"probe-root").write_text(str(repo))
