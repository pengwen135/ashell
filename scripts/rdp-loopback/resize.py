"""INP-01: isolated Windows x64 FreeRDP DISP reactivation on loopback."""
from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import struct
import subprocess
import sys
import tempfile

from PIL import Image
from files import BASE, GO, HERE, OLD, check, replace

WIDTHS = (256, 320, 256)


def build(work):
    for name in ("sdk", "ucrt64"):
        rc = subprocess.run([Path(os.environ["SystemRoot"])/"System32/robocopy.exe",
                             OLD/name, work/name, "/E", "/XJ", "/R:0", "/W:0"],
                            stdout=subprocess.DEVNULL).returncode
        check(rc < 8, "SDK copy")
    for name in ("build/CMakeCache.txt", "windows.cmake", "freerdp-3.35.0.tar.gz"):
        (work/name).parent.mkdir(exist_ok=True)
        shutil.copyfile(OLD/name, work/name)
    src = work/"fixture"
    src.mkdir()
    for name in ("build.py", "run.py", "windows.cmake", "reference.c", "channels.h",
                 "peer.c", "resize-peer.h", "resize.py", "files.py"):
        shutil.copyfile(HERE/name, src/name)
    header = (src/"channels.h").read_text(encoding="utf8")
    header = header[:header.index("static UINT layout_received(")] + (
        src/"resize-peer.h").read_text(encoding="utf8") + "\n" + header[header.index("static BOOL start_display("):]
    (src/"channels.h").write_text(replace(header, "= layout_received;", "= request_layout;"), encoding="utf8")
    peer = (src/"peer.c").read_text(encoding="utf8")
    peer = peer[:peer.index("static BOOL key(")] + peer[peer.index("static BOOL connected("):]
    peer = replace(peer, "if (status == WAIT_TIMEOUT) continue;",
                   "if (status == WAIT_TIMEOUT) { CHECK(apply_layout(p)); continue; }")
    peer = replace(peer, "if (active) CHECK(start_display(p));",
                   "if (active) CHECK(start_display(p));\n            CHECK(apply_layout(p));")
    (src/"peer.c").write_text(peer, encoding="utf8")
    main = runpy.run_path(str(src/"build.py"))["main"]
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


class Display:
    def __init__(self):
        self.phase = self.requested = self.seq = 0
        self.events = set()
        self.reset()

    def reset(self):
        w = WIDTHS[self.phase]
        self.canvas = Image.new("RGBA", (w, 240))
        self.rows = self.base = 0
        self.marked = False
        self.reference = Image.new("RGBA", (w, 240))
        for y in range(0, 240, 12):
            for x, red in zip(range(0, w, 128), (52, 194, 231)):
                self.reference.paste((red, y+1 if self.phase else 122, 81+self.phase, 255),
                                     (x, y, min(w, x+128), y+12))

    def peer(self, event):
        if event in ("NLA", "CONNECTED"):
            check(event not in self.events, "repeated authentication or connection")
            self.events.add(event)
            return False
        if not event.startswith(("LAYOUT ", "PAINTED ", "INPUT ")):
            return False
        print("peer", event)
        p = self.requested
        allowed = {f"PAINTED {p} {WIDTHS[p]}", *(f"INPUT {p} {n}" for n in range(4))}
        if p:
            allowed.add(f"LAYOUT {p} {WIDTHS[p]}")
        check(event in allowed and event not in self.events, "unexpected or repeated peer event")
        self.events.add(event)
        return True

    def resized(self, data):
        check(self.requested == self.phase+1 and data == {"width": WIDTHS[self.requested], "height": 240},
              "unexpected helper resize")
        self.phase = self.requested
        self.reset()
        print("helper resize", self.canvas.size)

    def frame(self, data, send):
        w = self.canvas.width
        version, epoch, seq, base, full, count = struct.unpack_from("<6I", data)
        print("frame epoch seq base full tiles", epoch, seq, base, full, count)
        check(not self.marked and version == 1 and epoch == self.phase+1 and seq == self.seq+1
              and base == self.base and full == int(not self.base), "stale frame or invalid ACK chain")
        remaining = {(x, y) for x in range(0, w, 128) for y in (0, 128)}
        check(1 <= count <= len(remaining), "tile count")
        offset = 24
        for _ in range(count):
            x, y, tw, th, codec, n = struct.unpack_from("<6I", data, offset)
            offset += 24
            check((x, y) in remaining and tw == min(128, w-x) and th == min(128, 240-y)
                  and 0 < n <= len(data)-offset, "tile geometry")
            remaining.remove((x, y))
            buf = data[offset:offset+n]
            offset += n
            if codec == 1:
                with Image.open(io.BytesIO(buf), formats=["PNG"]) as img:
                    check(img.size == (tw, th), "PNG dimensions")
                    tile = img.convert("RGBA")
            else:
                check(codec == 0 and n == tw*th*4, "raw tile")
                tile = Image.frombytes("RGBA", (tw, th), buf)
            self.canvas.paste(tile, (x, y))
        check(offset == len(data) and (not full or not remaining), "full coverage")
        raw = self.canvas.tobytes()
        if self.rows == 240:
            check(not full and raw == self.reference.tobytes(), "post-ACK input marker mismatch")
            self.marked = True
            print("ACK confirmed", base, "marker delta", seq, "corner", w-1, 239)
        else:
            # The first full batch may contain opaque black beyond the last
            # decoded strip. Reject old pixels even during partial repaint.
            ref = self.reference.tobytes()
            stride = 12*w*4
            end = 0
            while end < len(raw) and raw[end:end+stride] == ref[end:end+stride]:
                end += stride
            rows = end//(w*4)
            check(rows > 0 and rows >= self.rows and raw[end:] == b"\0\0\0\xff"*((240-rows)*w),
                  "stale, blank or regressing pixels")
            self.rows = rows
        self.seq = self.base = seq
        send("ack", seq=seq)
        if self.rows == 240 and not self.marked:
            print("verified pixels", w*240, "RGBA sha256", hashlib.sha256(raw).hexdigest())
            self.reference.paste((208+self.phase,)*3+(255,), (w-4, 236, w, 240))
            for down in (True, False):
                send("key", scanCode=30+self.phase, extended=False, down=down)
            for flags in (0x9000, 0x1000):
                send("mouse", x=w-1, y=239, flags=flags)

    def advance(self, send):
        p = self.phase
        needed = {f"PAINTED {p} {WIDTHS[p]}", *(f"INPUT {p} {n}" for n in range(4))}
        if p:
            needed.add(f"LAYOUT {p} {WIDTHS[p]}")
        if self.requested != p or not self.marked or not needed <= self.events:
            return False
        if p == 2:
            return True
        self.requested += 1
        print("request DISP", WIDTHS[self.requested], 240)
        send("resize", width=WIDTHS[self.requested], height=240)
        return False


def exercise(work, snapshot):
    # Keep run.py's real connection, certificate, channel and teardown checks.
    runner = (snapshot/"run.py").read_text(encoding="utf8")
    runner = replace(runner, '        required.add("DISP_LAYOUT")',
                     '        required -= {"PAINT","KEY_DOWN","KEY_UP","MOUSE_DOWN","MOUSE_UP"}\n'
                     '        required.add("ROUNDTRIP")')
    runner = replace(runner, '        elif typ == "peer":',
                     '        elif typ == "peer" and monitor.peer(data):\n            pass\n'
                     '        elif typ == "peer":\n            check(data != "ROUNDTRIP", "reserved event")')
    a = runner.index('        elif typ == "frame":')
    b = runner.index('        elif typ == "clipboard":', a)
    runner = runner[:a] + '''        elif typ == "resize":
            monitor.resized(data)
        elif typ == "frame":
            check(ready and caps is not None, "frame before ready or capabilities")
            monitor.frame(data, send)
            if monitor.marked:
                inputs = True
                seen.add("PIXELS")
''' + runner[b:]
    a = runner.index("        if inputs and display")
    b = runner.index('        if inputs and "CLIP_READY"', a)
    runner = runner[:a] + '''        if confirmed() and required-{"ROUNDTRIP"} <= seen and monitor.advance(send):
            seen.add("ROUNDTRIP")
''' + runner[b:]
    entry = work/"resize-run.py"
    entry.write_text(runner, encoding="utf8")
    monitor = Display()
    fn = runpy.run_path(str(entry), init_globals={"monitor": monitor})["exercise"]
    fn.__globals__["WORK"] = work
    fn.__globals__["validate_sdk"]()
    children = []
    with tempfile.TemporaryDirectory(dir=work, prefix="ashell-rdp-") as tmp:
        try:
            fn(Path(tmp), "display", children, "sdk")
            check(monitor.phase == 2 and monitor.marked and len(monitor.events) == 19,
                  "missing peer evidence")
        finally:
            for proc in reversed(children):
                if proc.poll() is None:
                    proc.kill()
                proc.wait(timeout=10)
                for pipe in (proc.stdin, proc.stdout, proc.stderr):
                    pipe.close()
            print("children reaped", len(children))
    check(not Path(tmp).exists(), "runtime cleanup")
    print("PASS INP-01 disposable peer resize")


def main():
    check(sys.platform == "win32" and sys.version_info >= (3, 13) and len(sys.argv) == 1,
          "Windows Python 3.13+ only, no arguments")
    work = Path(tempfile.mkdtemp(prefix="inp01-", dir=BASE))
    print(work, flush=True)
    os.environ.update(TEMP=str(work), TMP=str(work), APPDATA=str(work/"app"), LOCALAPPDATA=str(work/"local"))
    with (work/"resize.log").open("x", encoding="utf8", buffering=1) as log, redirect_stdout(log):
        try:
            exercise(work, build(work))
        except Exception as err:
            print("FAILED", type(err).__name__, str(err) if type(err) is RuntimeError else "")
            sys.exit(1)


if __name__ == "__main__":
    main()
