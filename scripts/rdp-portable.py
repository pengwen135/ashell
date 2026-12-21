"""Assemble the x64 portable ZIP from one clean Actions build, then verify its contents."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import mmap
import os
from pathlib import Path
import runpy
import shutil
import socket
import stat
import struct
import subprocess
import tarfile
import tempfile
import tomllib
import zipfile

stage = runpy.run_path(str(Path(__file__).with_name("rdp-stage.py")))
ROOT, TAURI = stage["ROOT"], stage["TAURI"]
require, sha = stage["require"], stage["sha"]
TARGET = "x86_64-pc-windows-msvc"
RELEASE = TAURI / "target" / TARGET / "release"
RESOURCES = TAURI / "resources/rdp"
SKILL = Path("resources/agent/skills/ashell-cli/SKILL.md")
LOADER = "WebView2Loader.dll"
SCRATCH = "ASHELL_RDP_SCRATCH"
MODULES = "OPENSSL_MODULES"


def build_key(commit):
    # Tauri embeds asset lookup keys even when it compresses the actual files.
    # Include the exact manifest (including Helper hash) and this Actions run.
    fingerprint = "\n".join([commit, os.environ["GITHUB_RUN_ID"], os.environ["GITHUB_RUN_ATTEMPT"],
                             sha(RESOURCES / "rdp-manifest.json"),
                             sha(ROOT / "public/rdp-wasm/SHA256SUMS")])
    return "rdp-wasm/build-" + hashlib.sha256(fingerprint.encode()).hexdigest() + ".txt"


def check_markers(file, *markers):
    with file.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as data:
        for marker in markers:
            require(any(data.find(marker.encode(enc)) >= 0 for enc in ("ascii", "utf-16le")),
                    f"{file.name} lacks {marker}")


def loader_bytes():
    lock = tomllib.loads((TAURI / "Cargo.lock").read_text(encoding="utf-8"))
    packages = [p for p in lock["package"] if p["name"] == "webview2-com-sys"]
    require(len(packages) == 1 and packages[0]["source"] ==
            "registry+https://github.com/rust-lang/crates.io-index", "ambiguous WebView2 source")
    package = packages[0]
    name = "webview2-com-sys-" + package["version"]
    cargo = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")
    matches = [p for p in (cargo / "registry/cache").glob(f"*/{name}.crate")
               if sha(p) == package["checksum"]]
    require(matches, "missing Cargo.lock-matched " + name)
    with tarfile.open(matches[0], "r:gz") as archive:
        members = [m for m in archive if m.name == f"{name}/x64/{LOADER}"]
        require(len(members) == 1 and members[0].isfile(), "invalid loader member")
        data = archive.extractfile(members[0]).read()
    print(name, package["checksum"], LOADER, hashlib.sha256(data).hexdigest())
    return data


def windows_images(folder, *, provision=False):
    main = folder / "ashell.exe"
    stage["machine"](main)
    dynamic = LOADER.lower() in set(stage["pe_imports"](main))
    loader = folder / LOADER
    if dynamic:
        data = loader_bytes()
        if provision:
            with loader.open("xb") as out:
                out.write(data)
        require(loader.read_bytes() == data, "wrong dynamic WebView2 loader")
    else:
        require(not loader.exists(), "unexpected WebView2 loader")
    # Include delay imports. Never search PATH or borrow DLLs from the SDK.
    system = Path(os.environ["SystemRoot"]) / "System32"
    for image in folder.rglob("*"):
        if image.suffix.lower() not in (".dll", ".exe"):
            continue
        stage["machine"](image)
        for dep in stage["pe_imports"](image):
            require(Path(dep).name == dep, f"invalid import {dep}")
            if (folder / dep).is_file() or dep.startswith(("api-ms-win-", "ext-ms-win-")):
                continue
            require(dep != LOADER.lower() and (system / dep).is_file(),
                    f"{image.name} missing {dep}")
    print("WebView2Loader:", "locked dynamic DLL" if dynamic else "no DLL import")


def check_events(output):
    events = []
    while output:
        length, kind = struct.unpack_from("<IB", output)
        require(kind == 1 and 1 < length <= len(output) - 4, "bad probe IPC")
        events.append(json.loads(output[5:4 + length]))
        output = output[4 + length:]
    require([e["type"] for e in events] == ["error", "closed"], "unexpected probe events")
    code = events[0]["payload"]["code"]
    require(code in {"RDP_CONNECT_FAILED", "RDP_CONNECTION_FAILED", "RDP_NLA_REQUIRED",
                     "RDP_TLS_FAILED"}, f"unexpected loopback result {code}")


def checked_directory(path, parent, label):
    info = stage["unlinked_stat"](path, label)
    require(stat.S_ISDIR(info.st_mode), f"{label}: not a directory")
    resolved = path.resolve(strict=True)
    require(resolved.parent == parent, f"{label}: resolves outside its parent")
    return resolved


@contextmanager
def private_temp(parent, label):
    with tempfile.TemporaryDirectory(prefix="ashell-", dir=parent) as tmp:
        yield checked_directory(Path(tmp), parent, label)


def runner_temp():
    parent = Path(os.environ.get("RUNNER_TEMP", ""))
    require(parent.is_absolute(), "RUNNER_TEMP must be absolute")
    try:
        resolved = parent.resolve(strict=True)
    except OSError as exc:
        raise SystemExit(f"RDP staging failed: cannot resolve RUNNER_TEMP (errno {exc.errno})") from None
    require(resolved.is_dir() and (os.name != "nt" or
            len(resolved.drive) == 2 and resolved.drive[1] == ":"), "RUNNER_TEMP must be a local directory")
    print(f"RUNNER_TEMP path normalized: {str(parent) != str(resolved)}")
    return resolved


def loopback(folder, base):
    with private_temp(base, "loopback scratch") as scratch, socket.socket(socket.AF_INET) as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(15)
        host, port = listener.getsockname()
        payload = dict(host=host, port=port, username="portable-probe", domain="",
                       password="synthetic-only", width=800, height=600,
                       textClipboard=False, fileClipboard=False)
        msg = json.dumps(dict(type="connect", payload=payload)).encode()
        env = stage["clean_env"](folder)
        scratch_path = str(scratch)
        env.update(TEMP=scratch_path, TMP=scratch_path, ASHELL_RDP_SCRATCH=scratch_path,
                   ASHELL_RDP_CURSOR="1")
        require(env[MODULES] == str(folder / "ossl-modules"), "provider path")
        with subprocess.Popen([folder / stage["HELPER"]], cwd=folder, env=env,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL) as child:
            try:
                # stdin EOF would cancel the connection. Keep it open until native exit.
                child.stdin.write(struct.pack("<IB", len(msg) + 1, 1) + msg)
                child.stdin.flush()
                try:
                    peer, addr = listener.accept()
                except TimeoutError:
                    if child.poll() is not None:
                        check_events(child.stdout.read())
                    raise SystemExit("Helper did not reach isolated TCP listener")
                peer.close()  # No response, negotiation, credentials or certificate exchange.
                listener.close()
                require(addr[0] == host, "unexpected loopback peer")
                exit_code = child.wait(timeout=20)
                check_events(child.stdout.read())
                require(exit_code == 1, f"unexpected loopback Helper exit ({exit_code})")
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()
        require(not list(scratch.glob("ashell-freerdp-*")), "scratch left behind")
        print("Extracted Helper reached the isolated loopback listener and cleaned its scratch")


def assemble(folder, key, version):
    folder.mkdir()
    for name in ("ashell.exe", "app-ai.exe", "OpenConsole.exe", "conpty.dll",
                 "winpty.dll", "winpty-agent.exe", stage["HELPER"]):
        shutil.copyfile(RELEASE / name, folder / name)
    ai = TAURI / "binaries" / f"app-ai-{TARGET}.exe"
    require(sha(ai) == sha(folder / "app-ai.exe") and ai.stat().st_size > 1024 * 1024,
            "missing or placeholder AI sidecar")
    for group, files in {"winpty": ["winpty.dll", "winpty-agent.exe"],
                         "conpty": ["conpty.dll", "OpenConsole.exe"]}.items():
        for name in files:
            require(sha(folder / name) == sha(TAURI / "resources" / group / "x86_64" / name), name)
    manifest = json.loads((RESOURCES / "rdp-manifest.json").read_text(encoding="utf-8"))
    licenses = {"rdp-licenses/" + item + ".txt" for item in ("FreeRDP-WinPR", "Go", "openssl", "zlib")}
    expected = stage["DLLS"] | licenses | {stage["PROVIDER"], stage["HELPER"]}
    require(set(manifest["files"]) == expected, "unexpected manifest inventory")
    for path in sorted(expected - {stage["HELPER"]} | {"rdp-manifest.json"}):
        (folder / path).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(RESOURCES / path, folder / path)
    require(sha(TAURI / SKILL) == sha(ROOT / "skills/ashell-cli/SKILL.md"), "skill mismatch")
    (folder / SKILL).parent.mkdir(parents=True)
    shutil.copyfile(TAURI / SKILL, folder / SKILL)
    readme = (ROOT / ".github/portable-readme.txt").read_text(encoding="utf-8")
    (folder / "使用说明.txt").write_text(readme.replace("{{VERSION}}", version), encoding="utf-8")
    check_markers(folder / "ashell.exe", key, SCRATCH, MODULES)
    check_markers(folder / stage["HELPER"], SCRATCH, "ashell-freerdp-")
    # OpenSSL, not the Go wrapper, consumes the private provider path.
    check_markers(folder / "libcrypto-4-x64.dll", MODULES)
    windows_images(folder, provision=True)


def inventory(root):
    files = {}
    for directory, dirs, names in os.walk(root, followlinks=False):
        for name in dirs + names:
            path = Path(directory) / name
            label = path.relative_to(root).as_posix()
            mode = stage["unlinked_stat"](path, label).st_mode
            if name in dirs:
                require(stat.S_ISDIR(mode), f"{label}: not a directory")
            else:
                require(stat.S_ISREG(mode), f"{label}: not a regular file")
                files[label] = sha(path)
    return files


def package(commit, key):
    require((ROOT / "dist" / key).read_text(encoding="ascii") == commit, "stale frontend build")
    require(sha(RELEASE / "rdp-manifest.json") == sha(RESOURCES / "rdp-manifest.json"),
            "release manifest differs from staged Helper manifest")
    version = json.loads((TAURI / "tauri.conf.json").read_text(encoding="utf-8"))["version"]
    name = f"AShell_{version}_windows_x64_portable.zip"
    with private_temp(runner_temp(), "package temp directory") as base:
        folder = base / "AShell"
        assemble(folder, key, version)
        expected = inventory(folder)
        with zipfile.ZipFile(base / name, "x", zipfile.ZIP_DEFLATED) as z:
            for path in sorted(expected):
                z.write(folder / path, "AShell/" + path)
        check = base / "check"
        check.mkdir()
        check = checked_directory(check, base, "ZIP extraction directory")
        with zipfile.ZipFile(base / name) as z:
            require(z.namelist() == ["AShell/" + p for p in sorted(expected)], "ZIP layout")
            z.extractall(check)
        extracted = checked_directory(check / "AShell", check, "extracted AShell directory")
        actual = inventory(extracted)
        helper = stage["HELPER"]
        helper_sha = sha(RELEASE / helper)
        require(actual.get(helper) == helper_sha, "extracted Helper SHA-256 differs from release Helper")
        require(actual == expected, "ZIP content mismatch")
        print(f"Extracted Helper matches release Helper (SHA-256 {helper_sha})")
        windows_images(extracted)
        stage["embedded"](extracted / "ashell.exe")
        stage["validate"](extracted)
        loopback(extracted, base)
        with (ROOT / name).open("xb") as out, (base / name).open("rb") as src:
            shutil.copyfileobj(src, out)
        digest = sha(ROOT / name)
        require(digest == sha(base / name), "ZIP changed during copy")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
        print("zip=" + name, file=out)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print(f"### {name}\n\nCommit {commit}\n\nSHA-256 {digest}", file=out)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=["prepare", "package"])
    args = parser.parse_args()
    require(stage["TARGET"] == TARGET, "native Windows x64 required")
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    require(commit == os.environ["GITHUB_SHA"], "unexpected checkout")
    subprocess.run(["git", "diff", "--exit-code", "--quiet", "HEAD", "--",
                    "src-tauri/Cargo.lock", "crates/ashell-rdp", "crates/rdp-web/Cargo.lock"],
                   cwd=ROOT, check=True)
    key = build_key(commit)
    if args.mode == "prepare":
        with (ROOT / "public" / key).open("x", encoding="ascii") as marker:
            marker.write(commit)
    else:
        package(commit, key)
