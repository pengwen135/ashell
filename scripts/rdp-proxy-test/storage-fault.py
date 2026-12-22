"""AT-09 synthetic Windows disk-full test. Only isolated, pinned proxy builds."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, redirect_stdout
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import sys
import tempfile
import traceback
import zipfile

from collision import fingerprint, tree
from interruption import LIVE, NAME, begin, entries, prepare, resume, teardown
from recovery import Child, inventory, stop
from run import BASE, CHUNK, MIB, check, digest, start, until

SIZE = MIB + CHUNK
FOLDER = "归档"
EXPECTED = "RDP_FILE_IO"
MESSAGE = EXPECTED + ": check space, permissions and open files"


def request(c, kind, plan, source, before_tail=None):
    if kind == "zip":
        method, path = "POST", c.tasks
    else:
        method = "PUT"
        tid, path = begin(c, **plan)
    with c.http() as conn:
        if kind == "zip":
            conn.request(method, path, json.dumps(plan).encode(),
                         {**c.headers, "Content-Type": "application/json"})
        else:
            # Split at the exact boundary. Wait for Axum to consume the prefix.
            with source.open("rb") as data:
                conn.request(method, path, data.read(MIB), {**c.headers, "Content-Length": str(SIZE)})
                until(lambda: c.task(tid)["bytesDone"] == MIB, "no PUT prefix progress")
                if before_tail is not None:
                    before_tail(tid)
                conn.send(data.read())
        with conn.getresponse() as response:
            check(response.getheader("Cache-Control") == "no-store", "HTTP cache policy")
            return response.status, response.read()


def success(c, kind, plan, src, before, old):
    status, raw = request(c, kind, plan, src)
    check(status == 200, "expected successful transfer")
    task = json.loads(raw)["data"]
    tid = task["transferId"]
    check(task["sid"] == c.sid and c.task(tid) == task, "successful task identity")
    if kind == "upload":
        placed = task["placedPath"]
        check(task["status"] == "completed" and task["stage"] == "placed"
              and task["bytesDone"] == task["bytesTotal"] == SIZE
              and re.fullmatch(r"[0-9a-f]{8}-同名\.bin", placed)
              and digest(c.up/placed) == digest(src)
              and tree(c) == {**old, placed: fingerprint(c.up/placed)}
              and entries(c) == before | {c.up/placed}, "PUT contents, collision or residue")
        print("HTTP 200 placed, original preserved, verified", SIZE, digest(src))
    else:
        check(task["status"] == "queued" and task["stage"] == "download", "ZIP not queued")
        out = c.root/"result.zip"
        with c.http() as conn, out.open("xb") as stream:
            conn.request("GET", c.tasks+"/"+tid+"/content", headers=c.headers)
            with conn.getresponse() as response:
                check(response.status == 200 and int(response.getheader("Content-Length"))
                      == task["bytesTotal"], "ZIP GET")
                shutil.copyfileobj(response, stream)
        done = c.task(tid)
        check(done["status"] == "completed" and done["stage"] == "sentToBrowser"
              and done["bytesDone"] == out.stat().st_size == task["bytesTotal"], "ZIP state")
        with zipfile.ZipFile(out) as z:
            name = FOLDER+"/"+NAME
            check(sorted(z.namelist()) == [FOLDER+"/", name] and z.testzip() is None
                  and z.read(name) == src.read_bytes(), "ZIP entries, CRC or bytes")
        check(entries(c) == before and tree(c) == old, "ZIP residue or overwritten control")
        print("HTTP 200 ZIP retry/control", out.stat().st_size, "CRC and bytes OK", digest(src))
    return tid


def inject(c, kind, plan, src, before, old, listing, work):
    marker = c.root/("fault."+kind)
    hit, release = c.root/"fault.hit", c.root/"fault.release"
    stage = "upload" if kind == "upload" else "snapshot"

    def progress(tid=None):
        row, = [x for x in c.api("GET", c.tasks) if x["status"] == "running"]
        check(row["stage"] == stage and row["sid"] == c.sid
              and (tid is None or row["transferId"] == tid)
              and row["bytesDone"] == (MIB if kind == "upload" else 0)
              and row["bytesTotal"] == (SIZE if kind == "upload" else None)
              and not row.get("placedPath") and row.get("errorCode") is None
              and tree(c) == old and c.api("GET", c.path+"/files") == listing,
              "wrong progress or partial published")
        return row

    # The upload fault blocks the router worker. A GET during that pause
    # can return only after the fault times out, when the PUT has failed.
    def before_tail(tid):
        nonlocal upload_row
        upload_row = progress(tid)
        check(not hit.exists() and not release.exists(), "premature fault")

    upload_row = None
    marker.touch(exist_ok=False)
    with ThreadPoolExecutor(max_workers=1) as pool:
        pending = pool.submit(request, c, kind, plan, src, before_tail)
        try:
            until(lambda: pending.done() or (hit.exists() and hit.stat().st_size == 3), "no fault hit")
            if pending.done():
                pending.result()
                raise RuntimeError("request finished before prefix verification")
            check(hit.read_bytes() == b"112", "wrong raw OS error")
            part, = entries(c) - before
            check(part.parent == c.share.parent and part.is_file() and not part.is_symlink(),
                  "unexpected private staging")
            data = part.read_bytes()
            prefix = src.read_bytes()[:MIB]
            if kind == "upload":
                check(data == prefix, "upload prefix")
            else:
                check(data.startswith(b"PK\x03\x04") and data.endswith(prefix)
                      and MIB < len(data) < SIZE, "ZIP prefix or header")
            row = upload_row if kind == "upload" else progress()
            check(row is not None and tree(c) == old and not pending.done()
                  and not release.exists(), "request completed or partial published during fault")
            print("raw_os_error 112", stage, "running before release, private bytes", len(data),
                  "verified payload prefix", len(prefix), hashlib.sha256(prefix).hexdigest())
        finally:
            release.touch()
        status, raw = pending.result(timeout=15)
    marker.unlink()
    release.unlink()
    hit.unlink()
    tid = row["transferId"]
    failed = c.task(tid)
    # Save only the expected non-sensitive error response. Never log headers,
    # session IDs or successful response bodies.
    print("HTTP", status, "GET task", failed["status"], failed["stage"],
          failed["errorCode"], failed["bytesDone"], failed["bytesTotal"])
    body = json.loads(raw)
    if body == {"code": 400, "message": MESSAGE}:
        (work/(kind+"-response.json")).write_bytes(raw)
        print("raw HTTP body", raw.decode())
    snapshot = {k: failed[k] for k in ("status", "stage", "bytesDone", "bytesTotal", "errorCode")}
    (work/(kind+"-task.json")).write_text(json.dumps(snapshot), encoding="utf8")
    check(failed == {**row, "status": "failed", "errorCode": failed["errorCode"]},
          "unexpected task mutation")
    until(lambda: entries(c) == before, "private fragment survived")
    check(tree(c) == old and c.api("GET", c.path+"/files") == listing, "partial published")
    check(b"RDP_FILE_NOT_READY" in c.api("GET", c.tasks+"/"+tid+"/content", status=409),
          "partial downloadable")
    print("GET content 409, staging removed, listing and old file unchanged")
    return failed, status, body


def scenario(work, kind, fault):
    with tempfile.TemporaryDirectory(dir=work, prefix="runtime-") as tmp, ExitStack() as stack:
        root = Path(tmp).resolve()
        src = root/NAME
        src.write_bytes(hashlib.shake_256(b"storage-fault-112").digest(SIZE))
        identity = fingerprint(src)
        c = start(stack, work, root, fault=fault)
        stack.callback(lambda: hasattr(c, "socket") and c.socket.close())
        c.open()
        child = Child(stack, c)
        check(child.running() and inventory(root) == LIVE, "initial leases")
        original = c.put(NAME, CHUNK)
        old = {NAME: fingerprint(original)}
        if kind == "zip":
            folder = c.down/FOLDER
            folder.mkdir()
            copy = folder/NAME
            shutil.copyfile(src, copy)
            stamp = fingerprint(copy)
        listing = c.api("GET", c.path+"/files")
        if kind == "zip":
            entry, = [x for x in listing if x["name"] == FOLDER]
            check(entry["ready"] and entry["directory"] and entry["size"] == SIZE, "directory")
            plan = dict(direction="download", fileId=entry["fileId"], confirmSnapshot=True)
        else:
            plan = dict(direction="upload", name=NAME, relativePath=NAME, size=SIZE)
        before = entries(c)

        def intact():
            check(fingerprint(src) == identity and fingerprint(original) == old[NAME]
                  and (kind != "zip" or fingerprint(copy) == stamp), "source or original changed")

        if fault:
            failed, status, body = inject(c, kind, plan, src, before, old, listing, work)
            intact()
            resume(c, child)
        tid = success(c, kind, plan, src, before, old)
        intact()
        check(not list(root.glob("fault.*")), "synchronization residue")
        if fault:
            check(tid != failed["transferId"] and c.task(failed["transferId"]) == failed,
                  "retry changed failed task")
        teardown(c, child)
        until(lambda: not any(inventory(root).values()), "lease residue")
        check(fingerprint(src) == identity and not c.share.parent.exists() and not child.marker.exists()
              and (root/"events").read_text().splitlines().count("connect true") == 1, "cleanup")
        print("single connect, source unchanged, cleanup", inventory(root))
        stop(c)
    check(not root.exists(), "runtime residue")
    # Evaluate the strict comparison after retry/cleanup so the mismatch cannot
    # hide independent evidence or prevent the other case from running.
    if fault:
        check(status == 400 and body == {"code": 400, "message": MESSAGE}, "unexpected HTTP error")
        http_code = body["message"].split(":", 1)[0]
        check(failed["errorCode"] == http_code == EXPECTED,
              "HTTP "+http_code+" != GET task "+str(failed["errorCode"]))


def main():
    check(len(sys.argv) == 4 and sys.argv[1] in ("control", "fault"),
          "control|fault build-name trusted-fixture-sha256")
    wasm = runpy.run_path(str(Path(__file__).resolve().parents[1]/"rdp-acceptance/wasm.py"))
    wasm["inputs"](os.environ)
    mode = sys.argv[1]
    work = Path(tempfile.mkdtemp(dir=BASE, prefix="ops-storage-"+mode+"-"))
    print("Evidence", work/"storage.log", flush=True)
    failures = []
    with (work/"storage.log").open("x", encoding="utf8", buffering=1) as log, redirect_stdout(log):
        prepare(work, sys.argv[2:])
        files = json.loads((work/"fixture.json").read_bytes())["files"]
        check(("storage-fault.diff" in files) == (mode == "fault"), "wrong fixture mode")
        shutil.copyfile(__file__, work/"scripts/rdp-proxy-test/storage-fault.py")
        print("test", digest(Path(__file__)), "mode", mode)
        for kind in ("upload", "zip"):
            print("CASE", kind)
            try:
                scenario(work, kind, mode == "fault")
                print("PASS", kind)
            except Exception as exc:
                failures.append(kind)
                print("FAIL", kind, type(exc).__name__, str(exc) if type(exc) is RuntimeError else "")
                for frame in traceback.extract_tb(exc.__traceback__):
                    print(Path(frame.filename).name, frame.name, frame.lineno)
        print("failed cases", failures)
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
