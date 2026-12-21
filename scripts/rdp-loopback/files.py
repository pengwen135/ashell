"""AT-07: disposable offline Windows x64 RDPDR file round trip."""
from contextlib import redirect_stdout
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
BASE = Path("D:/tools/ashell-rdp-build")
OLD = BASE/"loopback"
GO = Path("D:/tools/go1.25.1/go/bin")
CASES = (("项目/甲/空文件.bin", 0), ("项目/甲/同名.bin", 257),
         ("项目/乙/同名.bin", 4099), ("项目/乙/深层/大文件.bin", 8388731))


def check(ok, label):
    if not ok:
        raise RuntimeError(label)


def replace(text, old, new):
    check(text.count(old) == 1, "fixture interface changed")
    return text.replace(old, new)


def build(work):
    # Copy the SDK and compiler; do not write into the original tools or caches.
    for name in ("sdk", "ucrt64"):
        rc = subprocess.run([Path(os.environ["SystemRoot"])/"System32/robocopy.exe",
                             OLD/name, work/name, "/E", "/XJ", "/R:0", "/W:0"],
                            stdout=subprocess.DEVNULL).returncode
        check(rc < 8, "SDK copy")
    for name in ("build/CMakeCache.txt", "windows.cmake", "freerdp-3.35.0.tar.gz"):
        (work/name).parent.mkdir(exist_ok=True)
        shutil.copyfile(OLD/name, work/name)
    source = work/"inputs"
    source.mkdir()
    for name in ("build.py", "run.py", "windows.cmake", "reference.c", "channels.h",
                 "peer.c", "files-peer.h", "files.py"):
        shutil.copyfile(HERE/name, source/name)
    header = (source/"channels.h").read_text(encoding="utf8")
    a = header.index("static UINT attached(")
    b = header.index("static void channels_start(", a)
    derived = work/"fixture"
    derived.mkdir()
    for path in source.iterdir():
        shutil.copyfile(path, derived/path.name)
    (derived/"channels.h").write_text(header[:a]+(source/"files-peer.h").read_text(encoding="utf8")
                                      +header[b:], encoding="utf8")
    peer = (source/"peer.c").read_text(encoding="utf8")
    (derived/"peer.c").write_text(replace(peer, "GetTickCount64() + 20000",
                                          "GetTickCount64() + 90000"), encoding="utf8")
    main = runpy.run_path(str(derived/"build.py"))["main"]
    g = main.__globals__
    g.update(WORK=work, SDK=work/"sdk", TOOLS=work/"ucrt64", BIN=work/"bin", REPO=HERE.parents[1])
    g["run"].__kwdefaults__["cwd"] = work
    os.environ.update(PATH=str(GO), GOMAXPROCS="3", GOTELEMETRY="off",
                      USERPROFILE=str(work), HOME=str(work), GOSUMDB="off")
    sys.argv = ["build.py", "--sdk-ready"]
    main()
    old = json.loads((OLD/"manifest.json").read_text())
    manifest = json.loads((work/"manifest.json").read_text())
    for name, value in manifest.items():
        if name.endswith(".dll"):
            check(old[name] == value, "original SDK mismatch "+name)
    snapshot, = work.glob("source-*")
    for p in (snapshot/"crates/ashell-rdp").iterdir():
        check(p.read_bytes() == (HERE.parents[1]/"crates/ashell-rdp"/p.name).read_bytes(),
              "product source changed during build")
    return snapshot


def vectors():
    for idx, direction in enumerate(("上传", "下载")):
        yield idx*5, direction, ("from-server.bin" if idx else "from-client.bin"), b"ashell-loopback-file"
        for n, (name, size) in enumerate(CASES, 1):
            yield idx*5+n, direction, name, hashlib.shake_256(f"AT07-{idx}-{n}".encode()).digest(size)


def seed(folder, share):
    for i, direction, name, data in vectors():
        if i == 0:
            continue  # provided by the original runner
        target = share/direction/name if direction == "上传" else folder/f"peer-{i}.bin"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    check(not any((share/"下载").iterdir()), "download tree not empty")


def verify(folder, share, reports):
    expected = {"上传", "下载", "下载/项目/空目录"}
    for i, direction, name, data in vectors():
        path = share/direction/name
        expected.add(path.relative_to(share).as_posix())
        expected.update(p.relative_to(share).as_posix() for p in path.parents if share in p.parents)
        local = folder/f"peer-{i}.bin"
        n = len(data)
        calls = (n+65535)//65536
        calls = calls+1 if i < 5 else max(1, calls)
        check(reports[i] == (i, n, calls), "RDPDR completion count")
        sha = hashlib.sha256(data).hexdigest()
        for p in (local, path):
            check(p.is_file() and p.stat().st_size == n and p.read_bytes() == data and
                  hashlib.sha256(p.read_bytes()).hexdigest() == sha, "content mismatch "+name)
        print("READ" if i < 5 else "WRITE", direction, name, n, calls, sha)
    check(len(reports) == 10 and {p.relative_to(share).as_posix() for p in share.rglob("*")} == expected,
          "unexpected directory tree")
    check((share/"下载/项目/空目录").is_dir(), "empty directory")


def exercise(work, snapshot):
    # Preserve the SDK runner's certificate, NLA, input and shutdown assertions.
    runner = (snapshot/"run.py").read_text(encoding="utf8")
    runner = replace(runner, "    def start(name):", "    seed(folder, share)\n    def start(name):")
    runner = replace(runner, "deadline = time.monotonic()+16", "deadline = time.monotonic()+80")
    runner = replace(runner, '        elif typ == "peer":', '''        elif typ == "peer":
            if re.fullmatch(r"IO_DONE [0-9]+ [0-9]+ [0-9]+", data):
                reports.append(tuple(map(int, data.split()[1:])))
                print(data)
                continue
            if re.fullmatch(r"FAIL_IO [a-z]+ [0-9]+ [0-9]+ [0-9a-f]{8}", data):
                raise RuntimeError(data)''')
    entry = snapshot/"files-run.py"
    entry.write_text(runner, encoding="utf8")
    reports = []
    fn = runpy.run_path(str(entry), init_globals=dict(seed=seed, reports=reports))["exercise"]
    g = fn.__globals__
    g["WORK"] = work
    g["validate_sdk"]()
    children = []
    with tempfile.TemporaryDirectory(dir=work, prefix="ashell-rdp-") as tmp:
        folder = Path(tmp)
        try:
            fn(folder, "once", children, "sdk")
            share, = folder.glob("ashell-rdp-*/share")
            verify(folder, share, reports)
        finally:
            for proc in reversed(children):
                if proc.poll() is None:
                    proc.kill()
                proc.wait(timeout=10)
                for pipe in (proc.stdin, proc.stdout, proc.stderr):
                    pipe.close()
            print("children reaped", len(children))
    check(not folder.exists(), "test directory cleanup")
    print("PASS AT-07 RDPDR fixture")


def main():
    check(sys.platform == "win32" and sys.version_info >= (3, 13) and len(sys.argv) == 1,
          "Windows Python 3.13+ only, no arguments")
    work = Path(tempfile.mkdtemp(prefix="at07-", dir=BASE))
    print(work, flush=True)
    os.environ.update(TEMP=str(work), TMP=str(work), APPDATA=str(work/"app"), LOCALAPPDATA=str(work/"local"))
    with (work/"files.log").open("w", encoding="utf8", buffering=1) as log, redirect_stdout(log):
        try:
            snapshot = build(work)
            exercise(work, snapshot)
        except Exception as err:
            print("FAILED", type(err).__name__, str(err) if type(err) is RuntimeError else "")
            sys.exit(1)


if __name__ == "__main__":
    main()
