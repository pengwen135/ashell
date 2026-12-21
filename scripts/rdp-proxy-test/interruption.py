"""Windows x64, pinned offline Axum fixture. Run with python -B -s -u."""
from contextlib import ExitStack, redirect_stdout
import hashlib
import json
from pathlib import Path
import re
import shutil
import socket
import sys
import tempfile
import traceback
import zipfile

import run
from collision import fingerprint, tree
from recovery import Child, closed, denied, inventory, stop
from run import BASE, CHUNK, MIB, check, digest, start, until

HERE = Path(__file__).resolve().parent
NAME = "同名.bin"
LIVE = dict(exchange=1, lease=2, scratch=1)


def fixture(args, *, building_fault=False):
    check(len(args) == 2 and re.fullmatch(r"ops-proxy-[0-9a-f]{8}", args[0])
          and re.fullmatch(r"[0-9a-f]{64}", args[1]), "expected build name and fixture SHA-256")
    source = BASE/args[0]
    check(source.resolve() == source and not source.is_junction(), "fixture location")
    check((source/"fixture.json").is_file() and not (source/"fixture.json").is_symlink(),
          "missing private build manifest")
    data = (source/"fixture.json").read_bytes()
    check(hashlib.sha256(data).hexdigest() == args[1], "fixture manifest digest")
    manifest = json.loads(data)
    files = manifest["files"]
    required = set(run.HOST_INPUTS)
    check(manifest["format"] == 1 and required <= files.keys() and
          {"src-tauri/Cargo.lock", "src-tauri/Cargo.toml", "src-tauri/src/lib.rs",
           "src-tauri/src/bin/ui-router.rs", "src-tauri/src/handlers/rdp.rs",
           "src-tauri/src/service/rdp/files.rs", "src-tauri/src/service/rdp/storage.rs",
           "src-tauri/src/service/rdp/files/snapshot.rs", "src-tauri/src/service/rdp/cleanup.rs",
           "harness/build.mjs", "harness/build.ps1", "harness/test-rdp-ui-rust.mjs"} <= files.keys()
          and any(k.startswith("cargo/registry/cache/") and k.endswith(".crate") for k in files)
          and any(k.endswith("/winpty-rs-1.0.8/target/debug/conpty.lib") for k in files),
          "incomplete fixture manifest")
    for name, sha in files.items():
        path = source/name
        check(not Path(name).anchor and ".." not in Path(name).parts
              and path.resolve().is_relative_to(source) and digest(path) == sha, "fixture input "+name)
    if "storage-fault.diff" in files:
        check({"control.json", "storage-inputs.json", "storage-fault-build.py"} <= files.keys(),
              "incomplete injection provenance")
        control = json.loads((source/"control.json").read_bytes())["files"]
        check("storage-fault.diff" not in control and
              control[run.HOST_INPUTS[0]] != files[run.HOST_INPUTS[0]], "expected distinct injected router")
    if not building_fault:
        print("verified", source.name, len(files), "inputs", args[1])
    return source, {"fixture.json": args[1], **{k: files[k] for k in sorted(required)}}


def prepare(work, args):
    check(sys.platform == "win32" and BASE.resolve() == BASE and not BASE.is_junction(),
          "unexpected fixture base")
    source, pins = fixture(args)
    for name, sha in pins.items():
        check(digest(source/name) == sha, "fixture digest "+name)
    for name, sha in pins.items():
        target = work/name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source/name, target)
        check(digest(target) == sha, "copy integrity")
        print(sha, name)
    # Keep run.start's isolated launch, redirect only its script location.
    run.HERE = work/"scripts/observer"
    run.HERE.mkdir(parents=True)
    for name in ("interruption.py", "interruption.mjs", "proxy.mjs", "run.py",
                 "recovery.py", "collision.py", "../rdp-loopback/packaged.py",
                 "../test-rdp-ui-loopback/build.py"):
        target = work/"scripts/rdp-proxy-test"/name
        target.parent.mkdir(exist_ok=True, parents=True)
        shutil.copyfile(HERE/name, target)
        check(digest(target) == digest(HERE/name), "script snapshot")
        print(digest(target), name)
    shutil.copyfile(work/"scripts/rdp-proxy-test/interruption.mjs", run.HERE/"proxy.mjs")


def relay(c):
    log = c.root/"relay.log"
    return log.read_text().splitlines() if log.exists() else []


def observed(c, offset, method, down, up):
    try:
        until(lambda: len(relay(c)) >= offset+2, "missing relay close events")
    finally:
        actual = relay(c)[offset:]
        print("proxy", actual)
    check(sorted(actual) == sorted([method+" downstream "+down, method+" upstream "+up]),
          "unexpected relay completion")


def entries(c):
    return set(c.share.parent.rglob("*"))


def begin(c, **plan):
    task = c.api("POST", c.tasks, plan)
    check(task["status"] == "queued" and task["sid"] == c.sid, "queued task")
    tid = task["transferId"]
    return tid, c.tasks+"/"+tid+"/content"


def interrupted(c, tid, total, low, stage):
    until(lambda: c.task(tid)["status"] != "running", "task stuck running")
    row = c.task(tid)
    print("Rust", row["status"], row["stage"], row["bytesDone"], row["bytesTotal"], row["errorCode"])
    check(row["status"] == "failed" and row["stage"] == stage and not row.get("placedPath")
          and row["errorCode"] == "RDP_TRANSFER_INTERRUPTED"
          and low <= row["bytesDone"] < total == row["bytesTotal"], "interrupted task state")
    return row


def resume(c, child):
    check(child.running() and inventory(c.root) == LIVE, "session lost")
    c.send("refresh")
    c.frame(2)
    until(lambda: (c.root/"events").read_text().splitlines().count("ack") == 2, "refresh ACK")
    print("same Helper, WSS full frame 2 and ACK")


def teardown(c, child, crash=False):
    if crash:
        c.send("text", text="fixture-exit-73")
    else:
        check(c.api("DELETE", c.path)["closed"], "DELETE session")
    code = child.exited()
    events = closed(c.socket)
    check(code == (73 if crash else 0) and "closed" in events
          and ("RDP_HELPER_EXITED" in events) == crash, "helper exit or WSS")
    print("Helper exit", code, "WSS closed, RDP_HELPER_EXITED", crash)
    denied(c)
    print("post-close tasks and ticket HTTP 403, final task state inaccessible")


def put(c, child, case, src):
    original = c.put(NAME, CHUNK)
    old = tree(c)
    check(old == {NAME: fingerprint(original)}, "old upload")
    files = c.api("GET", c.path+"/files")
    before = entries(c)
    size = src.stat().st_size
    plan = dict(direction="upload", name=NAME, relativePath=NAME, size=size)
    tid, path = begin(c, **plan)
    observed(c, 0, "PUT", "1 1", "1 1")
    offset = len(relay(c))
    with c.http() as conn:
        conn.request("PUT", path, src.read_bytes()[:MIB], {**c.headers, "Content-Length": str(size)})
        until(lambda: c.task(tid)["bytesDone"] == MIB, "no partial upload")
        row = c.task(tid)
        parts = entries(c)-before
        check(len(parts) == 1, "expected private staging file")
        part, = parts
        check(not part.is_relative_to(c.share) and part.is_file() and
              row["status"] == "running" and not row.get("placedPath") and row["bytesTotal"] == size
              and tree(c) == old and c.api("GET", c.path+"/files") == files, "partial visibility")
        print("PUT running", MIB, "of", size, "one private fragment, original intact")
        if case != "put-http":
            teardown(c, child, case == "put-helper")
            response = conn.getresponse()
            body = response.read()
            print("pending PUT HTTP", response.status)
            check(response.status == 409 and b"RDP_FILE_NOT_READY" in body, "pending PUT conflict")
            until(lambda: not part.exists(), "staging residue on close")
            conn.close()
            observed(c, offset, "PUT", "0 1", "0 1")
            return
        conn.sock.shutdown(socket.SHUT_RDWR)
        conn.close()
    failed = interrupted(c, tid, size, MIB, "upload")
    observed(c, offset, "PUT", "0 0", "0 0")
    check(failed["bytesDone"] == MIB, "unsent bytes")
    until(lambda: entries(c) == before, "staging residue")
    check(tree(c) == old and c.api("GET", c.path+"/files") == files, "failed PUT published")
    offset = len(relay(c))
    c.api("GET", path, status=409)
    observed(c, offset, "GET", "1 1", "1 1")
    resume(c, child)
    offset = len(relay(c))
    new, path = begin(c, **plan)
    with c.http() as conn, src.open("rb") as stream:
        conn.request("PUT", path, stream, {**c.headers, "Content-Length": str(size)})
        response = conn.getresponse()
        check(response.status == 200, "retry PUT")
        placed = json.loads(response.read())["data"]
    name = placed["placedPath"]
    check(new != tid and placed == c.task(new) and placed["status"] == "completed"
          and placed["stage"] == "placed" and placed["bytesDone"] == size
          and re.fullmatch(r"[a-f0-9]{8}-同名\.bin", name) and digest(c.up/name) == digest(src)
          and tree(c) == {**old, name: fingerprint(c.up/name)} and c.task(tid) == failed
          and entries(c)-before == {c.up/name}, "retry overwrite, residue or task mutation")
    print("PUT retry placed, original unchanged, SHA-256", digest(src))
    observed(c, offset, "PUT", "1 1", "1 1")
    teardown(c, child)


def buffered_control(c):
    # Let the relay finish while the client consumes only one chunk.
    path = c.down/"buffer.bin"
    path.write_bytes(b"B" * (2*CHUNK))
    prior = fingerprint(path)
    entry = next(x for x in c.api("GET", c.path+"/files") if x["name"] == path.name)
    tid, url = begin(c, direction="download", fileId=entry["fileId"], confirmSnapshot=False)
    offset = len(relay(c))
    with c.http() as conn:
        conn.request("GET", url, headers=c.headers)
        with conn.getresponse() as response:
            check(response.status == 200 and int(response.getheader("Content-Length")) == 2*CHUNK
                  and response.read(CHUNK) == b"B"*CHUNK, "control partial read")
            observed(c, offset, "GET", "1 1", "1 1")
            done = c.task(tid)
            check(done["status"] == "completed" and done["stage"] == "sentToBrowser"
                  and done["bytesDone"] == 2*CHUNK, "control backend completion")
    check(c.task(tid) == done and fingerprint(path) == prior, "buffered task changed")
    print("buffered control client", CHUNK, "Rust completed sentToBrowser", 2*CHUNK)


def get(c, child, archive, src):
    name = "项目" if archive else NAME
    folder = c.down/name/"二级" if archive else c.down
    folder.mkdir(parents=True, exist_ok=True)
    source = folder/NAME
    shutil.copyfile(src, source)
    prior = fingerprint(source)
    before = entries(c)
    entry = next(x for x in c.api("GET", c.path+"/files") if x["name"] == name)
    check(entry["ready"] and bool(entry.get("directory")) == archive, "source not ready")
    plan = dict(direction="download", fileId=entry["fileId"], confirmSnapshot=archive)
    tid, path = begin(c, **plan)
    with c.http() as conn:
        conn.request("GET", path, headers=c.headers)
        response = conn.getresponse()
        total = int(response.getheader("Content-Length"))
        prefix = response.read(CHUNK)
        check(response.status == 200 and len(prefix) == CHUNK and
              (prefix.startswith(b"PK\x03\x04") if archive else prefix == src.read_bytes()[:CHUNK]),
              "partial GET body")
        row = c.task(tid)
        print("client GET", CHUNK, "of", total, "Rust", row["status"], row["bytesDone"])
        check(row["status"] == "running" and CHUNK <= row["bytesDone"] < total,
              "GET buffered before interruption")
        # Connection: close transfers socket ownership to the response.
        response.close()
        conn.close()
    failed = interrupted(c, tid, total, row["bytesDone"], "download")
    observed(c, 0, "GET", "1 0", "1 0")
    until(lambda: entries(c) == before, "GET snapshot residue")
    check(fingerprint(source) == prior, "source changed on abort")
    resume(c, child)
    new, path = begin(c, **plan)
    out = c.root/"received"
    with c.http() as conn, out.open("xb") as stream:
        conn.request("GET", path, headers=c.headers)
        response = conn.getresponse()
        check(response.status == 200, "retry GET status")
        shutil.copyfileobj(response, stream)
    done = c.task(new)
    check(new != tid and c.task(tid) == failed and done["status"] == "completed"
          and done["stage"] == "sentToBrowser" and done["bytesDone"] == out.stat().st_size == total,
          "retry GET task")
    if archive:
        with zipfile.ZipFile(out) as z:
            check([n for n in z.namelist() if not n.endswith("/")] == ["项目/二级/"+NAME]
                  and z.testzip() is None, "ZIP members or CRC")
            with z.open("项目/二级/"+NAME) as f:
                check(hashlib.file_digest(f, "sha256").hexdigest() == digest(src), "ZIP digest")
    else:
        check(digest(out) == digest(src), "file digest")
    until(lambda: entries(c) == before, "GET retry residue")
    check(fingerprint(source) == prior, "retry changed source")
    print("GET retry", total, "source intact, verified content SHA-256", digest(src))
    observed(c, 2, "GET", "1 1", "1 1")
    if not archive:
        buffered_control(c)
    teardown(c, child)


def exercise(work, case):
    with tempfile.TemporaryDirectory(dir=work, prefix="runtime-") as tmp, ExitStack() as stack:
        root = Path(tmp).resolve()
        src = root/NAME
        src.write_bytes(hashlib.shake_256(b"AT09").digest(10*MIB+123))
        prior = fingerprint(src)
        c = start(stack, work, root)
        stack.callback(lambda: hasattr(c, "socket") and c.socket.close())
        c.open()
        child = Child(stack, c)
        check(child.running() and inventory(root) == LIVE, "missing leases")
        if case.startswith("put"):
            put(c, child, case, src)
        else:
            get(c, child, case == "zip", src)
        until(lambda: not any(inventory(root).values()), "exchange/scratch/lease residue")
        check(not c.share.parent.exists() and not child.marker.exists() and fingerprint(src) == prior
              and (root/"events").read_text().splitlines().count("connect true") == 1,
              "source changed, surviving directory or relogin")
        print("source unchanged, one connect, cleanup", inventory(root), "relay", relay(c))
        stop(c)
    check(not root.exists(), "runtime residue")


def main():
    work = Path(tempfile.mkdtemp(dir=BASE, prefix="ops-interruption-"))
    print("Evidence", work/"interruption.log", flush=True)
    failures = []
    with (work/"interruption.log").open("x", encoding="utf8", buffering=1) as log, redirect_stdout(log):
        prepare(work, sys.argv[1:])
        for case in ("put-http", "put-delete", "put-helper", "get", "zip"):
            print("CASE", case)
            try:
                exercise(work, case)
                print("PASS", case)
            except Exception as exc:
                failures.append(case)
                print("FAIL", case, type(exc).__name__, str(exc) if type(exc) is RuntimeError else "")
                for frame in traceback.extract_tb(exc.__traceback__):
                    print(Path(frame.filename).name, frame.name, frame.lineno)
        print("failed cases", failures)
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
