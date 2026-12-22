"""Single-use Windows FreeRDP interop test. No host, credential or file parameters."""
from datetime import datetime, timezone
import hashlib
import io
import json
import os
from pathlib import Path
import queue
import re
import secrets
import ssl
import struct
import subprocess as sp
import sys
import tempfile
import winreg
import threading
import time
from PIL import Image

WORK = Path("D:/tools/ashell-rdp-build/loopback")
# The backend regression suite uses a second, isolated copy of the SDK.
ISOLATED = WORK.parent / "target-backend/cap-loop"
if Path(__file__).resolve().parent.parent == ISOLATED:
    WORK = ISOLATED
HOST = "127.0.0.1"


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


def certificate(folder, env):
    exe = WORK / "ucrt64/bin/openssl.exe"
    conf = folder / "empty.cnf"
    conf.touch()
    def openssl(*args):
        sp.run([exe, *args], cwd=folder, env=dict(env, OPENSSL_CONF=str(conf)),
               stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=sp.DEVNULL, check=True, timeout=15)
    openssl("req", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1",
            "-subj", "/CN=AShell-Loopback", "-addext", "subjectAltName=IP:" + HOST,
            "-addext", "extendedKeyUsage=serverAuth", "-addext", "basicConstraints=CA:FALSE",
            "-keyout", "key.pem", "-out", "cert.pem")
    openssl("verify", "-check_ss_sig", "-verify_ip", HOST, "-purpose", "sslserver",
            "-trusted", "cert.pem", "cert.pem")
    der = ssl.PEM_cert_to_DER_cert((folder / "cert.pem").read_text())
    dates = sp.check_output([exe, "x509", "-in", "cert.pem", "-noout", "-dateopt", "iso_8601", "-dates"],
                            cwd=folder, env=dict(env, OPENSSL_CONF=str(conf)), stderr=sp.DEVNULL,
                            stdin=sp.DEVNULL, text=True, timeout=10)
    start, end = [datetime.fromisoformat(line.split("=",1)[1]) for line in dates.splitlines()]
    check(start <= datetime.now(timezone.utc) < end, "certificate lifetime")
    return hashlib.sha256(der).hexdigest().upper(), start, end


def receive(pipe, events):
    try:
        while header := pipe.read(5):
            n, kind = struct.unpack("<IB", header)
            check(1 < n <= 2**20, "packet length")
            data = pipe.read(n-1)
            check(len(data) == n-1, "truncated packet")
            if kind == 1:
                msg = json.loads(data)
                events.put((msg["type"], msg["payload"]))
            elif kind == 2:
                events.put(("frame", data))
            else:
                raise ValueError()
    except Exception:
        events.put(("bad_packet", None))
    finally:
        events.put(("eof", None))


def decode(data, canvas, previous):
    version, epoch, seq, base, full, count = struct.unpack_from("<6I", data)
    check(version == 1 and epoch == 1 and seq == previous+1 and base == previous, "frame order")
    check(full == int(not previous) and 1 <= count <= 4, "frame flags")
    offset, tiles = 24, set()
    for _ in range(count):
        x, y, w, h, encoding, size = struct.unpack_from("<6I", data, offset)
        offset += 24
        check((x,y) not in tiles and x in (0,128) and y in (0,128) and
              w == 128 and h == min(128,240-y), "tile geometry")
        tiles.add((x,y))
        buf = data[offset:offset+size]
        offset += size
        if encoding == 1:
            img = Image.open(io.BytesIO(buf), formats=["PNG"])
            check(img.size == (w,h), "PNG dimensions")
            img = img.convert("RGBA")
        else:
            check(encoding == 0 and size == w*h*4, "raw tile")
            img = Image.frombytes("RGBA", (w,h), buf)
        canvas.paste(img,(x,y))
    check(offset == len(data) and (previous or len(tiles) == 4), "frame coverage")
    return seq


def verified_rows(canvas):
    # The peer sends twenty top-to-bottom strips. Any not-yet-painted rows
    # must be opaque black, including in the first full coverage frame.
    done = 0
    for y in range(0, 240, 12):
        strip = canvas.crop((0, y, 256, y+12))
        if strip.getcolors(1) == [(3072, (0,0,0,255))]:
            continue
        check(y == done and
              strip.crop((0,0,128,12)).getcolors(1) == [(1536,(52,122,81,255))] and
              strip.crop((128,0,256,12)).getcolors(1) == [(1536,(194,122,81,255))],
              "unexpected synthetic pixels")
        done += 12
    return done


def exercise(folder, scenario, processes, mode):
    accept = scenario in ("once", "drive-denied", "silent", "display")
    display = scenario == "display"
    silent = scenario == "silent"
    reject_drive = scenario == "drive-denied"
    env = {k: os.environ[k] for k in ("SystemRoot","WINDIR")}
    env.update({k:str(folder) for k in ("TEMP","TMP","HOME","APPDATA","LOCALAPPDATA",
                                        "USERPROFILE","ASHELL_RDP_SCRATCH")})
    # The peer still needs a private Windows profile. In sdk mode this is
    # completely separate from the helper's own, initially absent profile.
    peer_home = folder / "peer-home" if mode == "sdk" else folder
    for sub in ("Roaming","Local"):
        (peer_home / "AppData" / sub).mkdir(parents=True)
    pin, start_date, end_date = certificate(folder, env)
    share = Path(tempfile.mkdtemp(dir=folder, prefix="ashell-rdp-")) / "share"
    (share / "上传").mkdir(parents=True)
    (share / "下载").mkdir()
    content = b"ashell-loopback-file"
    (share / "上传/from-client.bin").write_bytes(content)
    def start(name):
        child_env = dict(env, WLOG_FILTER="com.freerdp.*:WARN,com.winpr.*:WARN")
        if name == "peer":
            if display:
                child_env["ASHELL_FIXTURE_DISP"] = "1"
            if reject_drive:
                child_env["ASHELL_FIXTURE_DENY_DRIVE"] = "1"
            if silent:
                child_env["ASHELL_FIXTURE_SILENT_CHANNELS"] = "1"
            child_env.update(HOME=str(peer_home), USERPROFILE=str(peer_home),
                             APPDATA=str(peer_home/"AppData/Roaming"), LOCALAPPDATA=str(peer_home/"AppData/Local"))
        if name == "ashell-rdp" and mode == "sdk":
            # Match the supervisor: no inherited user profile. Only this SDK
            # needs its own verified OpenSSL modules in the helper environment.
            for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "WLOG_FILTER"):
                child_env.pop(key)
        if name == "peer" or mode in ("profile","reference","sdk"):
            child_env["OPENSSL_MODULES"] = str(WORK / "ucrt64/lib/ossl-modules")
        p = sp.Popen([WORK / "bin" / (name+".exe")], env=child_env, cwd=share.parent if name=="reference" else folder,
                     stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE)
        processes.append(p)
        def diagnostics():
            # Never persist raw stderr, addresses, identity or credential material.
            for raw in p.stderr:
                for tag in re.findall(rb"ERRCONNECT_[A-Z_]+|ConfigPath missing|freerdp_settings_enforce_consistency|OpenSSL LEGACY provider failed to load|10093", raw):
                    events.put(("diagnostic", name + " " + tag.decode()))
        threading.Thread(target=diagnostics,daemon=True).start()
        return p

    pwd = secrets.token_hex(32)
    events = queue.Queue()
    peer = start("peer")
    def peer_lines():
        for line in peer.stdout:
            events.put(("peer", line.decode("ascii", errors="replace").strip()))
        events.put(("peer_eof", None))
    threading.Thread(target=peer_lines, daemon=True).start()
    peer.stdin.write(pwd.encode())
    peer.stdin.close()
    event, line = events.get(timeout=10)
    check(event == "peer" and line.startswith("PORT "), "server startup")
    port = int(line[5:])
    check(0 < port < 65536, "port")
    print("exclusive loopback")
    if mode == "reference":
        ref = start("reference")
        ref.stdin.write(f"{port} {pin} {pwd}\n".encode())
        ref.stdin.close()
        def reference_lines():
            for line in ref.stdout:
                events.put(("reference",line.decode("ascii",errors="replace").strip()))
            events.put(("reference_eof",None))
        threading.Thread(target=reference_lines,daemon=True).start()
        seen = set()
        end = time.monotonic()+15
        while time.monotonic()<end:
            try:
                src, item = events.get(timeout=.25)
            except queue.Empty:
                continue
            if src == "diagnostic":
                print(item)
            elif item is None or item in {"NLA","CONNECTED","EXIT","PAINT","KEY_DOWN","KEY_UP",
                    "MOUSE_DOWN","MOUSE_UP","CLIP_IN","FILE_IN","FILE_OUT","PIN","PIXELS","CLIP_OUT",
                    "SELECTED_2_NLA_1_TLS_OPTION_0","DRIVE_READY","CLIP_READY","CLIP_JOINED","DRIVE_JOINED"}:
                print(src,item)
                seen.add((src,item))
            if {("peer_eof",None),("reference_eof",None)} <= seen:
                break
        a,b = ref.wait(timeout=2),peer.wait(timeout=2)
        print("reference exits",a,b)
        required = {("peer",x) for x in ("NLA","CONNECTED","EXIT","PAINT","KEY_DOWN","KEY_UP",
                                           "MOUSE_DOWN","MOUSE_UP","CLIP_IN","FILE_IN","FILE_OUT")}
        required.update(("reference",x) for x in ("PIN","PIXELS","CLIP_OUT","SELECTED_2_NLA_1_TLS_OPTION_0"))
        check(a==b==0 and required<=seen, "reference missing "+str(sorted(required-seen)))
        check((share/"下载/from-server.bin").read_bytes()==content,"download mismatch")
        return
    helper = start("ashell-rdp")
    threading.Thread(target=receive, args=(helper.stdout,events), daemon=True).start()
    def send(kind, **args):
        body = json.dumps(dict(type=kind,payload=args)).encode()
        helper.stdin.write(struct.pack("<IB",len(body)+1,1) + body)
        helper.stdin.flush()
    # WinPR on Windows asks the Shell for existing profile subdirectories.
    def profile():
        end = time.monotonic()+3
        while time.monotonic()<end and helper.poll() is None:
            for scratch in folder.glob("ashell-freerdp-*"):
                if scratch.is_dir() and not scratch.is_junction() and not scratch.is_symlink():
                    try:
                        (scratch / "AppData").mkdir(exist_ok=True)
                        for sub in ("Roaming","Local"):
                            (scratch / "AppData" / sub).mkdir(exist_ok=True)
                    except FileNotFoundError:
                        pass
                    return
            time.sleep(.001)
    if mode in ("profile","directories"):
        threading.Thread(target=profile,daemon=True).start()
    if scenario == "wrong-password":
        pwd = ("1" if pwd[0]=="0" else "0") + pwd[1:]
    send("connect", host=HOST, port=port, username="fixture", domain="LOOP", password=pwd,
         width=256, height=240, drivePath=str(share), textClipboard=True,
         textToRemote=True, textFromRemote=True, fileClipboard=False)
    del pwd
    canvas = Image.new("RGBA",(256,240))
    required = {"NLA","CONNECTED","PAINT","CLIP_JOINED","DRIVE_JOINED","CLIP_READY","DRIVE_READY",
                "KEY_DOWN","KEY_UP","MOUSE_DOWN","MOUSE_UP",
                "CLIP_IN","CLIP_OUT","FILE_IN","FILE_OUT","PIXELS"}
    if display:
        required.add("DISP_LAYOUT")
    if reject_drive:
        required -= {"DRIVE_READY","FILE_IN","FILE_OUT"}
        required.add("DRIVE_DENIED")
    if silent:
        required -= {"DRIVE_READY","FILE_IN","FILE_OUT","CLIP_READY","CLIP_IN","CLIP_OUT"}
    caps = None
    def confirmed():
        if not caps or caps["dynamicResolution"] is not display:
            return False
        if silent:
            return caps["fileTransfer"] is None and caps["textClipboard"] is None
        return caps["fileTransfer"] is (not reject_drive) and caps["textClipboard"] is True
    seen = set()
    seq = rows = 0
    decision = ready = inputs = closing = False
    deadline = time.monotonic()+16
    while time.monotonic() < deadline:
        try:
            typ, data = events.get(timeout=.2)
        except queue.Empty:
            if accept and not closing and ready and time.monotonic() > deadline-4:
                closing = True
                send("disconnect")
            continue
        if typ == "diagnostic":
            print(data)
        elif typ == "peer":
            if data.startswith("FAIL") or data.startswith("ERROR"):
                raise RuntimeError("peer failure")
            if data in required - {"PIXELS", "CLIP_OUT"} or data == "EXIT":
                print("peer",data)
                seen.add(data)
            else:
                raise RuntimeError("unexpected peer event")
        elif typ == "certificate":
            check(not decision and data["host"] == HOST and data["port"] == port and
                  data["fingerprint"] == pin and data["changed"] is False and
                  data["issuer"] == data["subject"] == "CN=AShell-Loopback", "certificate mismatch")
            check(data.get("validFrom") == start_date.strftime("%Y-%m-%dT%H:%M:%SZ") and
                  data.get("validTo") == end_date.strftime("%Y-%m-%dT%H:%M:%SZ") and
                  data.get("pinEligible") is True, "invalid certificate dates or pin eligibility")
            if mode == "sdk":
                homes = list(folder.glob("ashell-freerdp-*"))
                check(len(homes)==1 and homes[0].is_dir() and not homes[0].is_junction() and
                      not homes[0].is_symlink(), "private scratch")
                for sub in ("AppData", "AppData/Local", "AppData/Roaming", "AppData/Roaming/FreeRDP",
                            "AppData/Roaming/FreeRDP/licenses"):
                    path = homes[0] / sub
                    check(path.is_dir() and not path.is_junction() and not path.is_symlink(),
                          "private profile layout")
            decision = True
            print("verified certificate", scenario)
            if scenario == "cancel":
                send("disconnect")
            else:
                send("certificateDecision",accept=scenario != "reject",remember=False)
        elif typ == "ready":
            expected = {"width":256, "height":240}
            # All direct Helper modes launch the same pinned binary and enable text.
            expected["textPasteV1"] = "ashell-cliprdr-paste-v1"
            if "sharedFrames" in data:
                check(type(data["sharedFrames"]) is int and data["sharedFrames"] == 1,
                      "invalid sharedFrames")
                expected["sharedFrames"] = 1
            check(not ready and decision and accept and data == expected and
                  type(data["width"]) is int and type(data["height"]) is int and
                  (mode != "sdk" or "sharedFrames" in data), "unexpected ready")
            print("ready", "sharedFrames=1" if "sharedFrames" in data else "legacy")
            ready = True
        elif typ == "capabilities":
            check(ready and data != caps and type(data) is dict and len(data) == 6, "capability order")
            for key in ("fileTransfer", "textClipboard", "dynamicResolution"):
                state = data.get(key+"State")
                check(state in ("negotiating","allowed","denied","unknown"), "invalid capability state")
                expected = {"allowed":True, "denied":False}.get(state)
                if key == "dynamicResolution":
                    check(state in ("unknown","negotiating") or (display and state == "allowed"),
                          "unexpected DISP")
                    expected = state == "allowed"
                check(key in data and data[key] is expected, "capability mismatch")
            check(data["textClipboard"] is not False and
                  (data["fileTransfer"] is None or data["fileTransfer"] is (not reject_drive)),
                  "unexpected remote policy")
            if silent:
                check(data["textClipboard"] is data["fileTransfer"] is None, "join is not consent")
            caps = data
            print("capabilities", *(caps[k+"State"] for k in ("fileTransfer","textClipboard","dynamicResolution")))
        elif typ == "frame":
            check(ready and caps is not None, "frame before ready or capabilities")
            seq = decode(data,canvas,seq)
            current = verified_rows(canvas)
            check(current > 0 and current >= rows, "blank or regressing desktop")
            rows = current
            send("ack",seq=seq)
            if seq == 1:
                print("full frame decoded and acknowledged, painted rows", rows)
            if rows == 240:
                seen.add("PIXELS")
            if not inputs and "PIXELS" in seen:
                print("synthetic pixels verified after", seq, "ACK(s)")
                for down in (True,False):
                    send("key",scanCode=30,extended=False,down=down)
                for flags in (0x9000,0x1000):
                    send("mouse",x=51,y=62,flags=flags)
                inputs = True
        elif typ == "clipboard":
            check(data["text"]=="server-text", "CLIPRDR mismatch")
            seen.add("CLIP_OUT")
            print("clipboard remote to local")
        elif typ == "error":
            check(re.fullmatch(r"RDP_[A-Z_]{1,60}",data["code"]), "bad helper status")
            print("helper",data["code"])
            seen.add(data["code"])
        elif typ in ("closed","peer_eof","eof"):
            seen.add(typ)
            if typ == "eof" and not decision:
                raise RuntimeError("helper exited before certificate callback")
            if {"peer_eof","eof"} <= seen:
                break
        elif typ == "bad_packet":
            raise RuntimeError("malformed IPC")
        else:
            raise RuntimeError("unexpected helper event")
        if inputs and display and caps["dynamicResolution"] and "RESIZE_SENT" not in seen:
            send("resize",width=320,height=240)
            seen.add("RESIZE_SENT")
        if inputs and "CLIP_READY" in seen and caps["textClipboard"] is True and "SENT" not in seen:
            send("clipboard",text="client-text")
            seen.add("SENT")
        if accept and not closing and ((required <= seen and confirmed()) or time.monotonic() > deadline-4):
            closing = True
            print("disconnect, missing", sorted(required-seen))
            send("disconnect")
    rc = helper.wait(timeout=3)
    server_rc = peer.wait(timeout=3)
    print("exits",rc,server_rc)
    check(decision and {"closed","EXIT","peer_eof","eof"} <= seen and server_rc == 0, "shutdown")
    check(not list(folder.glob("ashell-freerdp-*")), "scratch leak")
    print("helper scratch removed")
    if accept:
        check(ready and not any(x.startswith("RDP_") for x in seen),
              "helper failure or no ready event after certificate acceptance")
        check(closing and rc == 0 and required <= seen, "missing " + str(sorted(required-seen)))
        check(confirmed(), "missing negotiated capability snapshot")
        if silent or reject_drive:
            check(not (share / "下载/from-server.bin").exists(), "unexpected drive write")
        else:
            check((share / "下载/from-server.bin").read_bytes() == content, "download mismatch")
    else:
        check(not ready and not ({"NLA","CONNECTED","PAINT"} & seen), "unexpected activation")
        failures = {x for x in seen if x.startswith("RDP_")}
        if scenario == "cancel":
            check(rc == 0 and not failures, "cancel failed")
        elif scenario == "wrong-password":
            check(rc == 1 and failures == {"RDP_AUTHENTICATION_FAILED"}, "authentication status")
        else:
            check(rc == 1 and failures == {"RDP_CERTIFICATE_REJECTED"}, "reject failed")


def main():
    check(sys.platform=="win32" and sys.version_info >= (3,13), "Windows Python 3.13+")
    mode = sys.argv[1] if len(sys.argv)>1 else "baseline"
    check(len(sys.argv) <= 2 and mode in ("baseline","directories","profile","reference","sdk"),
          "invalid mode")
    validate_sdk()
    run_scenarios(mode)


def validate_sdk():
    # Refuse custom system SSPI modules, even if present on a developer machine.
    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\FreeRDP\Server",
                            0, winreg.KEY_READ | winreg.KEY_WOW64_64KEY) as key:
            winreg.QueryValueEx(key,"SspiModule")
            raise RuntimeError("custom SSPI module configured")
    except FileNotFoundError:
        pass
    manifest = json.loads((WORK/"manifest.json").read_text())
    for name in ("bin/ashell-rdp.exe","bin/peer.exe","bin/reference.exe","bin/libwinpr3.dll",
                 "bin/libfreerdp3.dll","bin/libfreerdp-client3.dll","bin/libfreerdp-server3.dll",
                 "bin/libssl-4-x64.dll","bin/libcrypto-4-x64.dll","bin/libz-1.dll",
                 "ucrt64/lib/ossl-modules/legacy.dll"):
        check(hashlib.sha256((WORK/name).read_bytes()).hexdigest()==manifest[name],"changed "+name)


def prepare_parent_test():
    # Called by the Rust integration test in a disposable, empty directory.
    # No account data or test credentials are passed to this preparatory step.
    import shutil
    validate_sdk()
    folder = Path.cwd()
    check(folder.parent == WORK and folder.name.startswith("parent-test-") and
          not any(folder.iterdir()), "unexpected fixture directory")
    env = {k: os.environ[k] for k in ("SystemRoot","WINDIR")}
    env.update({k:str(folder) for k in ("TEMP","TMP","HOME","APPDATA","LOCALAPPDATA","USERPROFILE")})
    for sub in ("Roaming","Local"):
        (folder / "AppData" / sub).mkdir(parents=True)
    certificate(folder,env)
    stage = folder / "stage"
    (stage / "ossl-modules").mkdir(parents=True)
    for name in ("ashell-rdp.exe","peer.exe","libwinpr3.dll","libfreerdp3.dll",
                 "libfreerdp-client3.dll","libfreerdp-server3.dll","libcrypto-4-x64.dll",
                 "libssl-4-x64.dll","libz-1.dll"):
        shutil.copyfile(WORK / "bin" / name,stage / name)
    shutil.copyfile(WORK/"ucrt64/lib/ossl-modules/legacy.dll",stage/"ossl-modules/legacy.dll")


def run_scenarios(mode):
    print("mode",mode)
    scenarios = ("once",) if mode == "reference" else ("reject","once")
    if mode == "sdk":
        scenarios += ("cancel", "wrong-password", "drive-denied", "silent", "display")
    for scenario in scenarios:
        children = []
        with tempfile.TemporaryDirectory(dir=WORK,prefix="ashell-rdp-") as tmp:
            try:
                exercise(Path(tmp), scenario, children, mode)
            finally:
                for p in reversed(children):
                    if p.poll() is None:
                        p.kill()
                    p.wait()
                    p.stdin.close()
                    p.stdout.close()
                    p.stderr.close()
                print("children reaped", len(children))
        check(not Path(tmp).exists(), "session cleanup")
    print("PASS")


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, sp.TimeoutExpired, queue.Empty) as err:
        print("FAILED",str(err) if isinstance(err,RuntimeError) else "timeout")
        sys.exit(1)
