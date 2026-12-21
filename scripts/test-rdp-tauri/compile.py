import os
from pathlib import Path
import runpy
import shutil
import subprocess

here = Path(__file__).resolve().parent
repo = here.parents[1]
work = Path(os.environ["RDP_TAURI_TMP"]).resolve()
assert work.name.startswith("rdp-tauri-") and not work.is_relative_to(repo)
assert (work/"probe-root").read_text() == str(repo)
src = work/"src-tauri"
target = work/"target/debug"
if not (work/"observed").exists():
    runpy.run_path(str(here/"observe.py"))["observe"](src)
    with (src/"src/lib.rs").open("a",encoding="utf-8") as f:
        f.write('\ninclude!("probe.rs");\n')
    (src/"src/bin/rdp-probe.rs").write_text('fn main() { ashell_lib::run_probe(); }\n')
    (work/"observed").touch()
runpy.run_path(str(here/"observe.py"))["identify"](src)
(src/"src/probe.rs").write_bytes((here/"host.rs").read_bytes())
env = dict(os.environ,CARGO_HOME=str(work/"cargo"),CARGO_TARGET_DIR=str(work/"target"),
           CARGO_NET_OFFLINE="true",CARGO_PROFILE_DEV_DEBUG="0",TEMP=str(work),TMP=str(work),
           PATH=str(target)+os.pathsep+os.environ["PATH"])
# winpty-rs looks under its own extracted package, not CARGO_TARGET_DIR.
# Populate its offline inputs before build.rs can attempt a NuGet invocation.
rel = "registry/src/*/winpty-rs-1.0.8"
source = Path(os.environ["CARGO_HOME"])
cached, = source.glob(rel)
original = cached/"target/debug/conpty.lib"
package = work/"cargo"/cached.relative_to(source)
if not package.exists():
    shutil.copytree(cached,package,ignore=shutil.ignore_patterns("target"))
local = package/"target/debug"
local.mkdir(exist_ok=True,parents=True)
shutil.copyfile(original,local/"conpty.lib")
for name in ("conpty.dll","OpenConsole.exe"):
    shutil.copyfile(target/name,local/name)
subprocess.run(["cargo","build","--offline","--locked","--bin","rdp-probe",
                "--features","tauri/custom-protocol","-j","6"],cwd=src,env=env,check=True)
