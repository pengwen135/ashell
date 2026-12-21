"""Bounded WSS lifecycle tests for the disposable Windows Axum harness only."""
from contextlib import ExitStack, closing
import ctypes as ct
from ctypes import wintypes as wt
import hashlib
import json
from pathlib import Path
import re
import sys
import tempfile
from time import monotonic, sleep

from websockets.exceptions import ConnectionClosed
from run import BASE, CAP, check, digest, start, until


def snapshot(work):
    base = work/"src-tauri"
    paths = ["Cargo.lock", "Cargo.toml", "src/server.rs", "src/routers/mod.rs",
             "src/middleware/auth.rs", "src/handlers/rdp.rs"]
    paths += [p.relative_to(base).as_posix() for p in (base/"src/service/rdp").rglob("*.rs")]
    manifest = "".join(f"{digest(base/name)}  {name}\n" for name in sorted(paths))
    (work/"recovery.sha256").write_bytes(manifest.encode())
    print("snapshot", work.name, len(paths), hashlib.sha256(manifest.encode()).hexdigest())


class Child:
    """Observe the exact fixture process without acquiring termination rights."""
    def __init__(self, stack, c):
        self.marker, = c.root.glob("ashell-helper-*/fixture.pid")
        self.pid = int(self.marker.read_text())
        check(self.pid != c.server.pid, "helper distinct from server")
        dll = ct.WinDLL("kernel32", use_last_error=True)
        dll.OpenProcess.restype = wt.HANDLE
        self.handle = wt.HANDLE(dll.OpenProcess(0x100000 | 0x1000, False, self.pid))
        check(self.handle.value, "open helper handle")
        stack.callback(dll.CloseHandle, self.handle)
        buf = ct.create_unicode_buffer(32768)
        size = wt.DWORD(len(buf))
        check(dll.QueryFullProcessImageNameW(self.handle, 0, buf, ct.byref(size))
              and Path(buf.value).resolve() == c.root/"ui-router.exe", "fixture image")
        self.dll = dll

    def running(self):
        status = self.dll.WaitForSingleObject(self.handle, 0)
        check(status in (0, 258), "helper wait")
        return status == 258

    def exited(self):
        until(lambda: not self.running(), "helper still running")
        code = wt.DWORD()
        check(self.dll.GetExitCodeProcess(self.handle, ct.byref(code)), "helper exit code")
        return code.value


def ticket(c, status=200):
    return c.api("POST", c.path+"/tickets", dict(viewId="home", generation=1, purpose="resume"), status)


def denied(c):
    check(c.api("GET", CAP)["available"], "host not healthy")
    ticket(c, 403)
    c.api("GET", c.tasks, status=403)


def attach(ws, grant):
    ws.send(json.dumps(dict(type="attach", viewId="home", ticket=grant["ticket"])))


def closed(ws):
    events = []
    try:
        for _ in range(12):
            row = json.loads(ws.recv(timeout=4))
            events.append(row["payload"]["code"] if row["type"] == "error" else row["type"])
    except ConnectionClosed:
        return events
    raise RuntimeError("WSS not closed")


def stop(c, abrupt=False):
    check(c.server.poll() is None and c.server.args == [str(c.root/"ui-router.exe")],
          "owned host process")
    if abrupt:
        c.server.kill()  # exact Popen handle, never a PID lookup
    else:
        c.server.stdin.write(b"stop\n")
        c.server.stdin.flush()
    check((c.server.wait(timeout=8) != 0) == abrupt, "host exit")
    c.proxy.stdin.close()
    check(c.proxy.wait(timeout=5) == 0, "proxy exit")


def inventory(root):
    return dict(exchange=len(list(root.glob("ashell-rdp-*"))),
                lease=len(list((root/"rdp-leases").glob("*"))),
                scratch=len(list(root.glob("ashell-helper-*"))))


def elapsed(t):
    return round(monotonic()-t, 3)


def scenario(work, case):
    print("CASE", case)
    with tempfile.TemporaryDirectory(dir=work/"tmp") as tmp, ExitStack() as stack:
        root = Path(tmp).resolve()
        c = start(stack, work, root)
        stack.callback(lambda: hasattr(c, "socket") and c.socket.close())
        c.open()
        child = Child(stack, c)
        blob = c.put("恢复/样本.bin", 65537)
        task, = c.api("GET", c.tasks)
        identity = blob.stat()
        sha = digest(blob)
        exchange, scratch = c.share.parent, child.marker.parent
        for directory, prefix in ((exchange, "ashell-rdp-"), (scratch, "ashell-helper-")):
            check(directory.parent == root and re.fullmatch(prefix+r"[a-zA-Z0-9]{24}", directory.name),
                  "independent temporary root")
        lease, private = [root/"rdp-leases"/d.name for d in (exchange, scratch)]
        owners = [(d/".owner").read_bytes() for d in (exchange, scratch)]
        check(owners[0] != owners[1] and all(re.fullmatch(rb"[0-9a-f]{32}", v) for v in owners),
              "independent ownership markers")

        def intact():
            check(child.running() and int(child.marker.read_text()) == child.pid and
                  blob.stat().st_ino == identity.st_ino and digest(blob) == sha and
                  inventory(root) == dict(exchange=1, lease=2, scratch=1), "session continuity")
            # Windows locks the live records. Compare their contents after forced host exit.
            for record, directory, owner in zip((lease, private), (exchange, scratch), owners):
                check(record.is_file() and record.stat().st_size == 32 and
                      (directory/".owner").read_bytes() == owner, "missing or changed lease")

        def events():
            return (root/"events").read_text().splitlines()

        intact()
        print("verified independent exchange and scratch leases", inventory(root))
        if case in ("resume", "expiry"):
            t = monotonic()
            # No WebSocket Close handshake. The TLS proxy must propagate transport loss.
            c.socket.interrupt()
            c.socket.close()
            sleep(max(0, t+(5 if case == "resume" else 28)-monotonic()))
            intact()
            c.api("GET", c.tasks, status=403)
            issued = monotonic()
            grant = ticket(c)
            check(grant["generation"] == 1 and grant["expiresIn"] == 15, "resume ticket")
            print("detached, file intact, ticket issued s", elapsed(t))
            if case == "resume":
                c.socket = c.ws(c.origin)
                attach(c.socket, grant)
                c.frame(2, resume=True)
                frame = elapsed(t)
                c.send("text", text="中文")
                until(lambda: "text" in events(), "resumed input")
                intact()
                check(frame < 30 and events().count("decision true") == 1 and
                      c.task(task["transferId"]) == task, "resume state")
                print("same helper, full frame s", frame, "input observed s", elapsed(t))
            else:
                sleep(max(0, t+29.8-monotonic()))
                intact()
                print("helper and file retained s", elapsed(t))
                sleep(max(0, t+30.2-monotonic()))
                ticket(c, 403)
                with closing(c.ws(c.origin)) as ws:
                    attach(ws, grant)
                    check(not closed(ws) and monotonic()-issued < grant["expiresIn"],
                          "still-valid ticket accepted after grace")
                print("expired session, fresh request and unexpired attach denied s", elapsed(t))

        if case in ("stop", "crash"):
            # No lease, so even a matching directory name must be left untouched.
            sentinels = []
            for name in ("ashell-rdp-"+"A"*24, "ashell-helper-"+"B"*24):
                other = root/name
                other.mkdir()
                sentinel = other/"keep"
                sentinel.write_bytes(b"test")
                (other/".owner").write_bytes(b"f"*32)
                sentinels.append(sentinel)
            t = monotonic()
            stop(c, abrupt=case == "crash")
            code = child.exited()
            c.socket.close()
            print("stopped s", elapsed(t), "child exit", code, "exchange/file/lease/scratch/private",
                  exchange.exists(), blob.exists(), lease.exists(), scratch.exists(), private.exists())
            if case == "crash":
                check(child.marker.exists() and blob.exists() and
                      [lease.read_bytes(), private.read_bytes()] == owners, "missing crash evidence")
            else:
                check(not any(p.exists() for p in (exchange, scratch, lease, private)) and
                      inventory(root) == dict(exchange=1, lease=0, scratch=1),
                      "graceful stop left leased directories before restart")
            t = monotonic()
            new = c.restart()
            new.path, new.tasks = c.path, c.tasks
            new.headers["X-RDP-Control"] = c.headers["X-RDP-Control"]
            denied(new)
            for sentinel in sentinels:
                check(sentinel.read_bytes() == b"test" and
                      (sentinel.parent/".owner").read_bytes() == b"f"*32, "unleased directory changed")
            remaining = inventory(root)
            remaining["exchange"] -= 1
            remaining["scratch"] -= 1
            print("restarted and checked s", elapsed(t), "old SID denied, unleased intact",
                  remaining, "old file", blob.exists(), "marker", child.marker.exists())
            stop(new)
            check(not blob.exists() and not lease.exists() and not c.share.parent.exists(),
                  "leased exchange survived restart")
            residue = any(remaining.values()) or scratch.exists() or private.exists() or child.marker.exists()
        else:
            if case == "helper":
                t = monotonic()
                c.send("text", text="fixture-exit-73")
                check(child.exited() == 73, "fixture exit 73")
                messages = closed(c.socket)
                check("RDP_HELPER_EXITED" in messages and "closed" in messages, "helper failure WSS")
                print("exit 73, RDP_HELPER_EXITED and closed")
            elif case != "expiry":
                t = monotonic()
                check(c.api("DELETE", c.path)["closed"], "active disconnect")
                check("closed" in closed(c.socket), "disconnect notification")
            code = child.exited()
            until(lambda: not any(inventory(root).values()), "session residue")
            print("child exit", code, "exchange, lease and scratch gone s", elapsed(t))
            denied(c)
            stop(c)
            residue = False
        check(events().count("connect true") == 1, "unexpected extra helper connection")
    check(not Path(tmp).exists(), "private directory cleanup")
    print("test directory removed")
    check(not residue, "residue after restart")


def main():
    check(len(sys.argv) == 2 and re.fullmatch(r"ops-proxy-[0-9a-f]{8}", sys.argv[1]), "build name")
    work = BASE/sys.argv[1]
    check(work.resolve().parent == BASE.resolve() and not work.is_junction() and
          (work/"tmp").resolve().parent == work.resolve(), "work directory")
    check("fixture.pid" in (work/"src-tauri/src/bin/ui-router.rs").read_text(encoding="utf8"),
          "rebuild with recovery fixture")
    snapshot(work)
    failures = []
    for case in ("resume", "delete", "helper", "stop", "crash", "expiry"):
        try:
            scenario(work, case)
            print("PASS", case)
        except Exception as err:
            trace = err.__traceback__
            if isinstance(err, TimeoutError):
                import traceback
                print("timeout stack", [(Path(f.filename).name, f.lineno) for f in traceback.extract_tb(trace)])
            while trace.tb_next and Path(trace.tb_next.tb_frame.f_code.co_filename).parent == Path(__file__).parent:
                trace = trace.tb_next
            print("FAIL", case, Path(trace.tb_frame.f_code.co_filename).name, trace.tb_lineno,
                  type(err).__name__, str(err) if type(err) is RuntimeError else "")
            failures.append(case)
    print("failed cases", failures)
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
