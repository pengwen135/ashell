"""Windows x64, offline: python -I -B scripts/rdp-loopback/cursor.py"""
import base64
import hashlib
import json
import os
from pathlib import Path
import queue
import runpy
import secrets
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
BASE = Path("D:/tools/ashell-rdp-build")
SDK = BASE/"loopback"
STEPS = ("new", "position", "hidden", "default", "cached")


def check(ok, label):
    if not ok:
        raise RuntimeError(label)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def freeze(repo):
    paths = ["scripts/rdp-loopback/"+name for name in
             ("peer.c", "channels.h", "run.py", "cursor-peer.h", "cursor.py")]
    paths.append("scripts/test-rdp-ui-loopback/build.py")
    paths.extend(str(p.relative_to(ROOT)) for p in (ROOT/"crates/ashell-rdp").iterdir()
                 if p.suffix in (".go", ".c", ".h", ".mod", ".sum"))
    for name in paths:
        (repo/name).parent.mkdir(exist_ok=True, parents=True)
        shutil.copyfile(ROOT/name, repo/name)
    for name in paths:
        check(sha(ROOT/name) == sha(repo/name), "source changed during freeze")


def build(work):
    # Keep the stock SDK gates, DLL hashes, compiler flags and Go build.
    # Only the peer in this private directory gets a pointer sender.
    repo = work/"repo"
    ui = repo/"scripts/test-rdp-ui-loopback"
    source = (ui/"build.py").read_text(encoding="utf8")
    a = source.index('if files:\n    # Keep')
    b = source.index('(base/"peer.c").write_text', a)
    patch = '''header = (repo/"scripts/rdp-loopback/cursor-peer.h").read_text(encoding="utf8")
peer = replace(peer, '#include "channels.h"', '#include "channels.h"'+chr(10)+header)
peer = replace(peer, "HANDLE handles[32];", "CHECK(cursor_step(p)); HANDLE handles[32];")
peer = replace(peer, "{ 10, 0 }", "{ 60, 0 }")
peer = replace(peer, "GetTickCount64() + 20000", "GetTickCount64() + 90000")
env.update(GOTELEMETRY="off", GOMAXPROCS="3")
'''
    entry = ui/"cursor-build.py"
    entry.write_text(source[:a]+patch+source[b:], encoding="utf8")
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "ComSpec", "PATHEXT")}
    env.update(PATH=os.pathsep.join([str(SDK/"ucrt64/bin"), str(Path(shutil.which("go")).parent),
                                     str(Path(env["SystemRoot"])/"System32")]),
               RDP_UI_SDK=str(SDK), GOPROXY="off", GOSUMDB="off", GOTOOLCHAIN="local")
    env.update({k: str(work) for k in ("TEMP", "TMP", "APPDATA", "LOCALAPPDATA", "HOME", "USERPROFILE")})
    with (work/"go.log").open("xb") as log:
        subprocess.run([sys.executable, "-I", "-B", entry, work/"built"], env=env, cwd=work,
                       stdout=log, stderr=subprocess.STDOUT, check=True)
    for p in (work/"built/helper").iterdir():
        check(sha(p) == sha(repo/"crates/ashell-rdp"/p.name), "product source mismatch")
    artifacts = [*repo.rglob("*"), *work.glob("built/bin/**/*"), work/"built/peer.c"]
    (work/"cursor.sha256").write_text("".join(
        f"{sha(p)}  {p.relative_to(work).as_posix()}\n" for p in sorted(artifacts) if p.is_file()), encoding="utf8")
    for name in ("ashell-rdp.exe", "peer.exe"):
        print(name, sha(work/"built/bin"/name), flush=True)


def expected():
    pixels = bytearray(16*16*4)
    for y in range(1, 15):
        for x in range(1, 15):
            i = (16*y+x)*4
            pixels[i:i+4] = bytes([255 if (x, y) == (3, 5) else 96, 32+x, 128+y, 128 if y == 14 else 255])
    image = dict(kind="rgba", width=16, height=16, hotX=3, hotY=5,
                 pixels=base64.b64encode(pixels).decode("ascii"))
    print("expected RGBA8 sha256", hashlib.sha256(pixels).hexdigest())
    pos = dict(x=171, y=93)
    return [dict(epoch=1, position=None, shape={"kind": "default"}),
            dict(epoch=1, position=None, shape=image),
            dict(epoch=1, position=pos),
            dict(epoch=1, position=pos, shape={"kind": "hidden"}),
            dict(epoch=1, position=pos, shape={"kind": "default"}),
            dict(epoch=1, position=pos, shape=image)]


def exercise(work, folder, children):
    # Reuse run.py's certificate, IPC and desktop checks without enabling any
    # clipboard or drive directions. No secret is passed on the command line.
    runner = runpy.run_path(str(work/"repo/scripts/rdp-loopback/run.py"))
    runner["certificate"].__globals__["WORK"] = SDK
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR")}
    env.update(TEMP=str(folder), TMP=str(folder), OPENSSL_MODULES=str(work/"built/bin/ossl-modules"))
    home = folder/"peer-home"
    for name in ("Roaming", "Local"):
        (home/"AppData"/name).mkdir(parents=True)
    peer_env = dict(env, USERPROFILE=str(home), HOME=str(home), APPDATA=str(home/"AppData/Roaming"),
                    LOCALAPPDATA=str(home/"AppData/Local"), OPENSSL_CONF=str(folder/"empty.cnf"),
                    WLOG_FILTER="com.freerdp.*:WARN,com.winpr.*:WARN")
    pin, start, end = runner["certificate"](folder, peer_env)
    events = queue.Queue()

    def spawn(name, variables):
        child = subprocess.Popen([work/"built/bin"/name], env=variables, cwd=folder,
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        children.append(child)
        return child

    peer = spawn("peer.exe", peer_env)
    def lines():
        for line in peer.stdout:
            events.put(("peer", line.decode("ascii", errors="replace").strip()))
        events.put(("peer_eof", None))
    threading.Thread(target=lines, daemon=True).start()
    secret = secrets.token_hex(32)
    peer.stdin.write(secret.encode())
    peer.stdin.close()
    event, line = events.get(timeout=10)
    check(event == "peer" and line.startswith("PORT "), "loopback startup")
    port = int(line[5:])
    check(0 < port < 65536, "port")
    helper = spawn("ashell-rdp.exe", dict(env, ASHELL_RDP_SCRATCH=str(folder), ASHELL_RDP_CURSOR="1"))
    threading.Thread(target=runner["receive"], args=(helper.stdout, events), daemon=True).start()

    def send(kind, **args):
        body = json.dumps(dict(type=kind, payload=args)).encode()
        helper.stdin.write(struct.pack("<IB", len(body)+1, 1)+body)
        helper.stdin.flush()

    send("connect", host="127.0.0.1", port=port, username="fixture", domain="LOOP", password=secret,
         width=256, height=240, textClipboard=False, fileClipboard=False)
    del secret
    canvas = runner["Image"].new("RGBA", (256, 240))
    states = expected()
    seen = set()
    sent = received = seq = rows = 0
    stable = None
    closing = False
    deadline = time.monotonic()+35
    while time.monotonic() < deadline:
        try:
            typ, data = events.get(timeout=.05)
        except queue.Empty:
            typ = None
        if typ == "peer":
            check(data in {"NLA", "CONNECTED", "PAINT", "EXIT", *("cursor-"+s for s in STEPS[:sent])}
                  and data not in seen, "unexpected or repeated peer event")
            print("peer", data)
            seen.add(data)
        elif typ == "certificate":
            check("certificate" not in seen and data["fingerprint"] == pin and data["port"] == port
                  and data["host"] == "127.0.0.1" and data["changed"] is False
                  and data["issuer"] == data["subject"] == "CN=AShell-Loopback"
                  and data["validFrom"] == start.strftime("%Y-%m-%dT%H:%M:%SZ")
                  and data["validTo"] == end.strftime("%Y-%m-%dT%H:%M:%SZ")
                  and data["pinEligible"] is True, "certificate mismatch")
            seen.add(typ)
            send("certificateDecision", accept=True, remember=False)
        elif typ == "ready":
            check("certificate" in seen and typ not in seen and data == dict(width=256, height=240,
                  sharedFrames=1, cursor=1), "ready cursor opt-in")
            print("ready cursor=1 sharedFrames=1")
            seen.add(typ)
        elif typ == "capabilities":
            check("ready" in seen, "early capabilities")
        elif typ == "frame":
            check("ready" in seen and not sent, "extra desktop frame during cursor sequence")
            seq = runner["decode"](data, canvas, seq)
            current = runner["verified_rows"](canvas)
            check(0 < current <= 240 and current >= rows, "desktop pixels")
            rows = current
            send("ack", seq=seq)
            print("desktop ACK", seq, "painted rows", rows)
            stable = time.monotonic()
        elif typ == "cursor":
            check("ready" in seen and received <= sent and received < len(states), "unsolicited cursor")
            item = states[received]
            check(data == item, "unexpected IPC cursor at step "+str(received))
            print("IPC", received, data.get("shape", {}).get("kind", "position-only"), data["position"])
            received += 1
            stable = time.monotonic()
        elif typ in ("closed", "eof", "peer_eof"):
            check(closing and typ not in seen, "early or repeated close")
            seen.add(typ)
            if {"eof", "peer_eof"} <= seen:
                break
        elif typ is not None:
            raise RuntimeError("unexpected helper event")
        if (not closing and {"NLA", "CONNECTED", "PAINT"} <= seen and rows == 240 and
                received == sent+1 and (not sent or "cursor-"+STEPS[sent-1] in seen) and
                time.monotonic()-stable >= (.35 if sent in (0, len(STEPS)) else .06)):
            if sent == len(STEPS):
                closing = True
                send("disconnect")
            else:
                (folder/("cursor-"+STEPS[sent])).touch(exist_ok=False)
                sent += 1
    check({"closed", "EXIT", "peer_eof", "eof"} <= seen and closing, "timeout or incomplete teardown")
    check(helper.wait(timeout=5) == peer.wait(timeout=5) == 0, "nonzero exit")
    check(not list(folder.glob("ashell-freerdp-*")), "helper scratch leak")
    print("single login, 61440 pixels, baseline frames/ACKs", seq, "cursor-only frames/ACKs 0/0")


def verify(work):
    children = []
    with tempfile.TemporaryDirectory(dir=work, prefix="ashell-rdp-") as tmp:
        try:
            exercise(work, Path(tmp), children)
        finally:
            for proc in reversed(children):
                if proc.poll() is None:
                    proc.kill()
                proc.wait(timeout=10)
                proc.stdin.close()
                proc.stdout.close()
            print("children reaped", len(children))
    check(not Path(tmp).exists(), "private directory cleanup")
    print("PASS cursor peer to product helper")


if __name__ == "__main__":
    check(sys.platform == "win32" and sys.version_info >= (3, 13) and len(sys.argv) == 1, "Windows Python 3.13+")
    root = Path(tempfile.mkdtemp(prefix="cursor-ipc-", dir=BASE))
    print(root, flush=True)
    freeze(root/"repo")
    build(root)
    verify(root)
