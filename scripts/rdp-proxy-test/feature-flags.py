"""AT-12: restart a pinned, headless loopback fixture with isolated child settings."""
from contextlib import ExitStack, redirect_stdout
import json
from pathlib import Path
import shutil
import sys
import tempfile
import traceback

from interruption import prepare, teardown
from recovery import Child, attach, inventory, stop
from run import BASE, CAP, CHUNK, RUNTIME_CASES, SESSIONS, check, digest, start, until

UNAVAILABLE = {
    "rdp-off": (403, "forbidden: RDP_DISABLED"),
    "missing-helper": (400, "RDP_HELPER_UNAVAILABLE: ashell-rdp is not installed or executable"),
    **dict.fromkeys(RUNTIME_CASES, (400, "RDP_RUNTIME_UNAVAILABLE")),
}
DENIED = (403, "forbidden: RDP_ACCESS_DENIED")
HOSTS = "/api/hosts"


def seed(c):
    check(c.api("GET", HOSTS) == [], "expected empty fixture database")
    records = {}
    for protocol, addr, port in (("ssh", "127.0.0.1", "22"), ("rdp", "rdp.invalid", "3389")):
        host = dict(gid=0, name="fixture "+protocol, addr=addr, port=port,
                    username="fixture", protocol=protocol)
        row = c.api("POST", HOSTS, host)
        records[protocol] = dict(host, id=row["id"])
    return records


def readonly(c, records):
    with c.http() as conn:
        conn.request("GET", "/health")
        response = conn.getresponse()
        health = json.loads(response.read())
        check(response.status == 200 and health["status"] == "ok" and health["version"], "health")
    rows = c.api("GET", HOSTS)
    check(len(rows) == len(records), "host count")
    for row in rows:
        expected = records[row["protocol"]]
        check(all(row[k] == v for k, v in expected.items()), "host readback")
    check({row["protocol"] for row in rows} == records.keys(), "host protocols")
    print("GET health and authenticated hosts OK")
    return health["version"]


def capabilities(c, phase):
    caps = c.api("GET", CAP)
    available = phase not in UNAVAILABLE
    files = phase != "files-off"
    reason = UNAVAILABLE[phase][1] if not available else None
    print("caps", {k: caps.get(k) is True for k in
                   ("available", "fileTransfer", "directoryDownload", "nativeWindow")},
          "reason matches", caps.get("reason") == reason)
    check(caps["available"] is available and caps["fileTransfer"] is (available and files)
          and caps["textClipboard"] is available and caps["dynamicResolution"] is available,
          "capabilities")
    # This field reflects directory policy, even when no session can be created.
    check(caps["directoryDownload"] is files, "directory policy")
    check(caps["renderers"] == (["canvas2d"] if available else [])
          and caps.get("nativeWindow", False) is False, "headless renderers")
    check(caps.get("reason") == reason, "capability diagnostic")


def request(host_id, drive):
    return dict(hostId=host_id, width=640, height=360, password="fixture",
                sharing=dict(drive=drive, textClipboard=True, textToRemote=False, textFromRemote=True))


def reject(c, expected, method, path, body=None):
    status, reason = expected
    error = json.loads(c.api(method, path, body, status))
    check(error["code"] == status and error["message"] == reason and not error.get("data"),
          "rejection diagnostic")
    print(method, path.rsplit("/", 1)[-1], status, reason)


def empty(root):
    until(lambda: not any(inventory(root).values()), "exchange, scratch or lease residue")


def live(stack, c, host_id, drive, phase):
    session = c.api("POST", SESSIONS, request(host_id, drive))
    c.sid = session["sid"]
    c.path = SESSIONS+"/"+c.sid
    c.tasks = c.path+"/transfers"
    c.headers["X-RDP-Control"] = session["controlToken"]
    c.socket = c.ws(c.origin)
    stack.callback(c.socket.close)
    attach(c.socket, session)
    c.frame(1)
    child = Child(stack, c)
    marker = c.root/"drive"
    check(inventory(c.root) == dict(exchange=int(drive), lease=1+int(drive), scratch=1),
          "unexpected live resources")
    if drive:
        c.share = Path(marker.read_text(encoding="utf8")).resolve()
        check(c.share.parent.parent == c.root and c.share.name == "share", "private exchange")
        c.up = c.share/"上传"
        c.put("fixture.bin", CHUNK)
        target = c.root/(phase+".bin")
        c.download("existing.bin", target)
        check(target.read_bytes() == bytes([3, 1, 4, 1, 5]), "download content")
    else:
        check(not marker.exists(), "unexpected drive")
        reject(c, DENIED, "GET", c.path+"/files")
        reject(c, DENIED, "GET", c.tasks)
        reject(c, DENIED, "POST", c.tasks, dict(direction="upload", name="fixture.bin", size=CHUNK))

    c.send("text", text="中文")
    c.send("mouse", x=0, y=0, flags=0x9000)
    c.send("mouse", x=0, y=0, flags=0x1000)
    c.send("refresh")
    c.frame(2)
    events = c.root/"events"
    until(lambda: events.read_text().splitlines().count("ack") == 2, "two ACKs")
    rows = events.read_text().splitlines()
    check(child.running() and all(rows.count(k) == 1 for k in
          ("connect true", "decision true", "text", "mouse")), "Helper input receipt")
    print("WSS two full frames, two ACKs, text and mouse OK")
    teardown(c, child)
    c.socket.close()
    empty(c.root)


def damage(root, case):
    # Called only after the baseline host and Helper have both exited.
    target = root/RUNTIME_CASES[case]
    manifest = root/"rdp-manifest.json"
    originals = {target: target.read_bytes()}
    if case.startswith("missing-"):
        target.unlink()
        check(not target.exists(), "private component removal")
    elif case == "tamper-dll":
        with target.open("ab") as out:
            out.write(b"changed")
    else:
        originals[manifest] = manifest.read_bytes()
        meta = json.loads(originals[manifest])
        if case == "wrong-version":
            meta["freerdp"] = "0.0.0"
        elif case == "wrong-helper":
            meta["files"]["ashell-rdp.exe"] = digest(root/"libwinpr3.dll")
        elif case == "wrong-machine":
            # A matching digest must not hide an incorrect PE machine.
            data = bytearray(originals[target])
            machine = int.from_bytes(data[60:64], "little") + 4
            check(data[machine:machine+2] == b"\x64\x86", "baseline PE machine")
            data[machine:machine+2] = b"\x64\xaa"
            target.write_bytes(data)
            meta["files"][target.name] = digest(target)
        else:
            raise RuntimeError("unknown runtime case")
        manifest.write_text(json.dumps(meta), encoding="utf8")
    check(all(not p.exists() or p.read_bytes() != data for p, data in originals.items()),
          "fault did not alter private input")
    return originals


def exercise(work, case):
    with tempfile.TemporaryDirectory(dir=work) as tmp, ExitStack() as stack:
        root = Path(tmp).resolve()
        check(root.parent == work, "private runtime")
        c = start(stack, work, root)
        records = seed(c)
        version = readonly(c, records)
        host_id = records["rdp"]["id"]
        originals = {}
        for phase in ("baseline", case, "restored"):
            print("phase", phase)
            if phase in RUNTIME_CASES:
                originals = damage(root, phase)
            elif phase == "restored":
                for path, data in originals.items():
                    path.write_bytes(data)
                    check(path.read_bytes() == data, "private runtime restoration")
            if phase != "baseline":
                c = c.restart(feature_case=phase)
            check(readonly(c, records) == version, "version changed")
            capabilities(c, phase)
            if phase in UNAVAILABLE or phase == "files-off":
                for drive in ((True, False) if phase in UNAVAILABLE else (True,)):
                    print("reject drive", drive)
                    reject(c, UNAVAILABLE.get(phase, DENIED), "POST", SESSIONS, request(host_id, drive))
                    empty(root)
                    check(not (root/"events").exists() and not (root/"drive").exists(), "Helper started")
            if phase not in UNAVAILABLE:
                live(stack, c, host_id, phase != "files-off", phase)
            check(readonly(c, records) == version, "readback after RDP")
            stop(c)
            empty(root)
            check((root/"events").exists() == (phase not in UNAVAILABLE)
                  and (root/"drive").exists() == (phase in ("baseline", "restored")),
                  "unexpected Helper or drive evidence")
            # The synthetic Helper appends to events. Never reuse a previous phase's proof.
            for name in ("events", "drive"):
                (root/name).unlink(missing_ok=True)
            print("host and proxy exited, exchange, scratch and leases clear")
    check(not root.exists(), "runtime residue")


def main():
    check(len(sys.argv) == 3 and sys.platform == "win32" and BASE.resolve() == BASE
          and not BASE.is_junction(), "expected isolated Windows build and manifest SHA-256")
    work = Path(tempfile.mkdtemp(dir=BASE, prefix="ops-feature-flags-"))
    print("Evidence", work/"feature-flags.log", flush=True)
    failures = []
    with (work/"feature-flags.log").open("x", encoding="utf8", buffering=1) as log, redirect_stdout(log):
        prepare(work, sys.argv[1:])
        files = json.loads((work/"fixture.json").read_bytes())["files"]
        check("storage-fault.diff" not in files and
              {"src-tauri/src/service/rdp/"+name+".rs" for name in ("mod", "ipc", "files")} <= files.keys(),
              "expected non-injected fixture with RDP feature sources")
        script = Path(__file__).resolve()
        copy = work/"scripts/rdp-proxy-test"/script.name
        shutil.copyfile(script, copy)
        check(digest(script) == digest(copy), "script snapshot")
        print(digest(copy), script.name)
        for case in (*UNAVAILABLE, "files-off"):
            print("CASE", case)
            try:
                exercise(work, case)
                print("PASS", case)
            except Exception as exc:
                failures.append(case)
                print("FAIL", case, type(exc).__name__,
                      str(exc) if type(exc) is RuntimeError else "")
                for frame in traceback.extract_tb(exc.__traceback__):
                    print(Path(frame.filename).name, frame.name, frame.lineno)
        print("failed cases", failures)
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
