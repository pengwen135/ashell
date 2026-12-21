"""Regression checks on a real Windows ARM64 stage, with no target execution on x64."""
import errno
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

stage = Path(sys.argv[1]).resolve()
script = Path(__file__).with_name("rdp-stage.py")
api = runpy.run_path(str(script))
tauri = api["TAURI"]
native = api["ARCH"] == "aarch64"
mode = "check" if native else "inspect-arm64"
cmd = [sys.executable, script, mode]
subprocess.run([*cmd, stage], check=True)
meta = json.loads((stage / "rdp-manifest.json").read_text())
licenses = ["rdp-manifest.json", *[n for n in meta["files"] if n.startswith("rdp-licenses/")]]
mapping = api["windows_resources"]("aarch64", licenses)
require = api["require"]
require({"conpty.dll", "OpenConsole.exe", "libssl-4-arm64.dll", "libcrypto-4-arm64.dll", api["PROVIDER"],
         *licenses} <= set(mapping.values()), "missing ARM64 resources")
require("winpty.dll" not in mapping.values(), "x64 winpty in ARM64 package")
require("winpty.dll" in api["windows_resources"]("x86_64", licenses).values(), "x64 winpty lost")
if native:
    config = json.loads((tauri / "tauri.rdp.generated.json").read_text())["bundle"]
    require(config["resources"] == mapping, "generated NSIS resources")
    require(config["externalBin"] == ["binaries/app-ai", "binaries/ashell-rdp"], "sidecars")
    require(api["sha"](tauri / "binaries/ashell-rdp-aarch64-pc-windows-msvc.exe")
            == meta["files"]["ashell-rdp.exe"], "staged sidecar")


def reject(folder, reason, *, exact_line=False):
    result = subprocess.run([*cmd, folder], capture_output=True, text=True)
    matches = reason in result.stderr.splitlines() if exact_line else reason in result.stderr
    require(result.returncode and matches, result.stderr or "unexpected success")
    print("Rejected:", reason)


def reject_missing(folder, name):
    reject(folder, f"RDP staging failed: {name}: cannot inspect entry (errno {errno.ENOENT})",
           exact_line=True)


with tempfile.TemporaryDirectory() as tmp:
    folder = Path(tmp) / "negative"
    provider = api["PROVIDER"]
    shutil.copytree(stage, folder, ignore=shutil.ignore_patterns("legacy.dll"))
    reject_missing(folder, provider)
    module = folder / provider
    shutil.copyfile(stage / provider, module)
    with module.open("ab") as stream:
        stream.write(b"changed")
    reject(folder, provider)
    changed = dict(meta, files={**meta["files"], provider: api["sha"](module)})
    (folder / "rdp-manifest.json").write_text(json.dumps(changed))
    reject(folder, "wrong private OpenSSL provider")
    folder = Path(tmp) / "negative-machine"
    dll = "libz-1.dll"
    shutil.copytree(stage, folder, ignore=shutil.ignore_patterns(dll))
    reject_missing(folder, dll)
    # Use a real x64 PE and update the digest to exercise the machine check.
    shutil.copyfile(tauri / "resources/conpty/x86_64/conpty.dll", folder / dll)
    meta["files"][dll] = api["sha"](folder / dll)
    (folder / "rdp-manifest.json").write_text(json.dumps(meta))
    reject(folder, "expected PE Machine 0xaa64")
