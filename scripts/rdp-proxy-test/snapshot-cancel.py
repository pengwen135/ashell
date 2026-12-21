"""AT-09: cancel an in-progress stored ZIP on a verified Windows proxy build."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager, redirect_stdout
import ctypes as ct
from ctypes import wintypes as wt
import hashlib
from pathlib import Path
import shutil
import sys
import tempfile
from time import monotonic, sleep
import traceback
import zipfile

from collision import fingerprint
from interruption import LIVE, entries, prepare, resume, teardown
from recovery import Child, inventory, stop
from run import BASE, CHUNK, MIB, check, digest, start, until

FOLDER = "归档"
COUNT = 224
SIZE = 2 * CHUNK
PAYLOAD = COUNT * SIZE


@contextmanager
def observe(path):
    # Keep the same file identity even after the worker unlinks the name.
    # FILE_SHARE_READ | WRITE | DELETE permits the normal tempfile cleanup.
    dll = ct.WinDLL("kernel32", use_last_error=True)
    create = dll.CreateFileW
    create.argtypes = [wt.LPCWSTR, wt.DWORD, wt.DWORD, wt.LPVOID, wt.DWORD, wt.DWORD, wt.HANDLE]
    create.restype = wt.HANDLE
    handle = wt.HANDLE(create(str(path), 0x80000000, 7, None, 3, 0, None))
    if handle.value == wt.HANDLE(-1).value:
        raise ct.WinError(ct.get_last_error())

    def size():
        result = ct.c_longlong()
        check(dll.GetFileSizeEx(handle, ct.byref(result)), "ZIP length unavailable")
        return result.value

    try:
        yield size
    finally:
        check(dll.CloseHandle(handle), "release ZIP observation")


def partial(c, post, before):
    limit = monotonic()+8
    while monotonic() < limit and not post.done():
        paths = set(c.share.parent.iterdir()) - before
        if paths:
            path, = paths
            check(path.is_file() and not path.is_symlink(), "unexpected staging entry")
            return path
        sleep(.001)
    raise RuntimeError("no temporary archive observed before POST finished")


def cancel(c, plan):
    before = set(c.share.parent.iterdir())
    check(not c.api("GET", c.tasks), "expected empty task list")
    with ThreadPoolExecutor(max_workers=1) as pool:
        post = pool.submit(c.api, "POST", c.tasks, plan, 409)
        path = partial(c, post, before)
        with observe(path) as size:
            first = size()
            until_growth = monotonic()+5
            while size() < max(MIB, first+CHUNK) and not post.done() and monotonic() < until_growth:
                sleep(.001)
            grown = size()
            print("private ZIP first", first, "grown", grown, "payload", PAYLOAD)
            check(first < grown < PAYLOAD and grown >= MIB and not post.done(), "no ZIP growth")
            row, = c.api("GET", c.tasks)
            check(row["sid"] == c.sid and row["direction"] == "download"
                  and row["stage"] == "snapshot" and row["status"] == "running"
                  and row["bytesTotal"] is None and row["bytesDone"] == 0, "no running snapshot")
            tid = row["transferId"]
            route = c.tasks+"/"+tid
            at_delete = size()
            check(grown <= at_delete < PAYLOAD and not post.done(), "ZIP already written")
            canceled = c.api("DELETE", route)
            result = post.result(timeout=10)
            final = size()
            print("running snapshot before DELETE", at_delete, "after POST", final,
                  "DELETE", canceled["status"], canceled["stage"], "POST 409")
            # Stored ZIP cannot contain all payload bytes in a shorter file.
            check(at_delete <= final < PAYLOAD, "cannot prove cancellation during write")
            check(canceled == {**row, "status": "canceled"} and b"RDP_FILE_NOT_READY" in result,
                  "cancel or POST outcome")
    until(lambda: set(c.share.parent.iterdir()) == before, "ZIP residue")
    check(b"RDP_FILE_NOT_READY" in c.api("GET", route+"/content", status=409)
          and c.task(tid) == canceled, "canceled ZIP downloadable or task changed")
    print("canceled snapshot GET 409, private directory restored")
    return canceled


def retry(c, plan, sources, canceled):
    queued = c.api("POST", c.tasks, plan)
    tid = queued["transferId"]
    check(tid != canceled["transferId"] and queued["status"] == "queued"
          and queued["stage"] == "download", "retry snapshot not queued")
    out = c.root/"retry.zip"
    with c.http() as conn, out.open("xb") as stream:
        conn.request("GET", c.tasks+"/"+tid+"/content", headers=c.headers)
        with conn.getresponse() as response:
            check(response.status == 200 and response.getheader("Cache-Control") == "no-store"
                  and int(response.getheader("Content-Length")) == queued["bytesTotal"],
                  "retry HTTP response")
            shutil.copyfileobj(response, stream)
    size = out.stat().st_size
    check(PAYLOAD < size == queued["bytesTotal"], "ZIP length")
    with zipfile.ZipFile(out) as archive:
        expected = {FOLDER+"/", FOLDER+"/二级/", *sources}
        check(len(archive.infolist()) == len(expected) and set(archive.namelist()) == expected
              and archive.testzip() is None, "ZIP membership or CRC")
        for name, identity in sources.items():
            info = archive.getinfo(name)
            check(info.file_size == SIZE and info.compress_type == zipfile.ZIP_STORED, "ZIP entry")
            with archive.open(info) as f:
                check(hashlib.file_digest(f, "sha256").hexdigest() == identity[-1], "ZIP content")
    done = c.task(tid)
    check(done["status"] == "completed" and done["stage"] == "sentToBrowser"
          and done["bytesDone"] == size and c.task(canceled["transferId"]) == canceled
          and len(c.api("GET", c.tasks)) == 2, "retry or canceled state changed")
    print("retry completed", size, "bytes", COUNT, "files, CRC and SHA-256 OK", digest(out))


def exercise(work):
    with tempfile.TemporaryDirectory(dir=work, prefix="runtime-") as tmp, ExitStack() as stack:
        root = Path(tmp).resolve()
        c = start(stack, work, root)
        stack.callback(lambda: hasattr(c, "socket") and c.socket.close())
        c.open()
        child = Child(stack, c)
        check(child.running() and inventory(root) == LIVE, "initial leases")
        folder = c.down/FOLDER/"二级"
        folder.mkdir(parents=True)
        for i in range(COUNT):
            (folder/f"{i:03}.bin").write_bytes(hashlib.shake_256(f"AT09-{i}".encode()).digest(SIZE))

        def inspect():
            return {p.relative_to(c.down).as_posix(): fingerprint(p) for p in folder.iterdir()}

        sources = inspect()
        baseline = entries(c)
        entry, = [r for r in c.api("GET", c.path+"/files") if r["name"] == FOLDER]
        check(entry["ready"] and entry["directory"] and entry["size"] == PAYLOAD, "source listing")
        plan = dict(direction="download", fileId=entry["fileId"], confirmSnapshot=True)
        canceled = cancel(c, plan)
        check(entries(c) == baseline and inspect() == sources, "source changed after DELETE")
        resume(c, child)
        retry(c, plan, sources, canceled)
        check(entries(c) == baseline and inspect() == sources, "source changed after retry")
        teardown(c, child)
        until(lambda: not any(inventory(root).values()), "lease residue")
        check(not c.share.parent.exists() and not child.marker.exists()
              and (root/"events").read_text().splitlines().count("connect true") == 1,
              "helper residue or relogin")
        print("source fingerprints unchanged, one connect, cleanup", inventory(root))
        stop(c)
    check(not root.exists(), "runtime residue")


def main():
    check(len(sys.argv) == 3, "expected build name and fixture SHA-256")
    work = Path(tempfile.mkdtemp(dir=BASE, prefix="ops-snapshot-cancel-"))
    print("Evidence", work/"cancel.log", flush=True)
    with (work/"cancel.log").open("x", encoding="utf8", buffering=1) as log, redirect_stdout(log):
        try:
            prepare(work, sys.argv[1:])
            shutil.copyfile(__file__, work/"scripts/rdp-proxy-test/snapshot-cancel.py")
            exercise(work)
            print("PASS ZIP canceled during write, runtime removed")
            return 0
        except Exception as exc:
            print("FAIL", type(exc).__name__, str(exc) if type(exc) is RuntimeError else "",
                  getattr(exc, "winerror", None))
            for frame in traceback.extract_tb(exc.__traceback__):
                print(Path(frame.filename).name, frame.name, frame.lineno)
            return 1


if __name__ == "__main__":
    sys.exit(main())
