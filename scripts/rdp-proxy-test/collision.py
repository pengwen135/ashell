"""AT-07/09. python -B scripts/rdp-proxy-test/collision.py ops-proxy-<build-id>"""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, redirect_stdout
import hashlib
import json
from pathlib import Path
import re
import shutil
import sys
import tempfile
import traceback

from recovery import Child, closed, inventory, stop
from run import BASE, HOST_INPUTS, host_inputs, CHUNK, MIB, Client, check, digest, start, until

REL = Path("项目/中文二级/同名.bin")
SIZE = 2 * MIB + 123


def copy_host(source, work):
    check(source.resolve() == source and not source.is_junction(), "fixture path")
    pins = host_inputs(source)
    # No ordering dependency on recovery.py. Check the service sources against
    # the same build manifest as the router, including when run independently.
    for name in ("fixture.json", *HOST_INPUTS, "src-tauri/src/service/rdp/files.rs",
                 "src-tauri/src/service/rdp/storage.rs"):
        dest = work/name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source/name, dest)
        sha = digest(dest)
        check(sha == digest(source/name) and (name == "fixture.json" or sha == pins[name]),
              "copy or build integrity")
        print(sha, name)
    check(json.loads((work/"fixture.json").read_bytes())["files"] == pins, "fixture changed")
    shutil.copyfile(__file__, work/"collision.py")


def fingerprint(path):
    st = path.stat()
    return st.st_ino, st.st_size, st.st_mtime_ns, digest(path)


def tree(c):
    return {p.relative_to(c.up).as_posix(): fingerprint(p)
            for p in c.up.rglob("*") if p.is_file()}


def finish(conn, source, canceled):
    if not canceled:
        with source.open("rb") as stream:
            stream.seek(MIB)
            while block := stream.read(CHUNK):
                conn.send(block)
    response = conn.getresponse()
    body = response.read()
    check(response.getheader("Cache-Control") == "no-store", "PUT cache")
    return response.status, json.loads(body)


class Session:
    def __init__(self, stack, client, failures):
        self.c = client
        self.failures = failures
        self.sources = {}
        self.tasks = {}
        self.published = {}
        stack.callback(lambda: hasattr(client, "socket") and client.socket.close())
        client.open()
        check(not tree(client), "unexpected initial upload")

    def path(self, label, api, row, expected=None):
        actual = row.get("placedPath")
        if expected is None:
            if actual in (None, ""):
                return
            issue = "unexpected"
        elif actual == expected:
            print("PATH PASS", label, api, expected)
            return
        else:
            issue = "missing" if "placedPath" not in row else "null" if actual is None else "mismatch"
        self.failures.append((label, api, issue))
        print("PATH FAIL", label, api, issue, "expected", expected)

    def rows(self):
        rows = self.c.api("GET", self.c.tasks)
        by_id = {r["transferId"]: r for r in rows}
        check(len(by_id) == len(rows) and by_id.keys() == self.tasks.keys()
              and all(r["sid"] == self.c.sid for r in rows), "task isolation/count")
        return by_id

    def upload(self, *labels, status="completed"):
        c = self.c
        before = set(c.share.parent.rglob("*"))
        check(tree(c) == self.published, "prior content changed")
        active = {}
        with ExitStack() as stack:
            for label in labels:
                src = c.root/"sources"/label/REL
                src.parent.mkdir(parents=True)
                src.write_bytes(hashlib.shake_256(label.encode()).digest(SIZE))
                self.sources[src] = fingerprint(src)
                plan = dict(direction="upload", name=REL.name, relativePath=REL.as_posix(),
                            size=SIZE - int(status == "failed"))
                task = c.api("POST", c.tasks, plan)
                tid = task["transferId"]
                check(task["status"] == "queued" and tid not in self.tasks, "queue")
                self.tasks[tid] = (label, status)
                self.path(label, "POST", task)
                queued = self.rows()[tid]
                check(queued["status"] == "queued", "queued snapshot")
                self.path(label, "GET queued", queued)
                conn = stack.enter_context(c.http())
                conn.putrequest("PUT", c.tasks+"/"+tid+"/content")
                for key, value in c.headers.items():
                    conn.putheader(key, value)
                conn.putheader("Content-Length", str(SIZE))
                conn.endheaders()
                with src.open("rb") as f:
                    conn.send(f.read(MIB))
                active[tid] = (label, src, conn)

            def overlap():
                rows = self.rows()
                return all(rows[t]["status"] == "running" and rows[t]["bytesDone"] == MIB
                           for t in active)

            until(overlap, "no simultaneous progress")
            rows = self.rows()
            for tid, (label, _, _) in active.items():
                self.path(label, "GET running", rows[tid])
            check(tree(c) == self.published and
                  sum(p.is_file() for p in set(c.share.parent.rglob("*")) - before) == len(active),
                  "partial visibility/staging")
            print("RUNNING", *labels, MIB, "bytes each, private staging OK")
            if status == "canceled":
                tid, = active
                label = active[tid][0]
                result = c.api("DELETE", c.tasks+"/"+tid)
                check(result["status"] == status, "cancel")
                self.path(label, "DELETE", result)
            with ThreadPoolExecutor(max_workers=len(active)) as pool:
                futures = {t: pool.submit(finish, conn, src, status == "canceled")
                           for t, (_, src, conn) in active.items()}
                results = {t: f.result() for t, f in futures.items()}

        rows = self.rows()
        if status != "completed":
            until(lambda: set(c.share.parent.rglob("*")) == before, "temporary residue")
        after = tree(c)
        for tid, (label, src, _) in active.items():
            code, body = results[tid]
            row = rows[tid]
            check(row["status"] == status and row["direction"] == "upload", "terminal status")
            sha = self.sources[src][-1]
            if status != "completed":
                check(code == {"canceled": 409, "failed": 400}[status], "PUT rejection")
                self.path(label, "PUT error", body)
                if isinstance(body.get("data"), dict):
                    self.path(label, "PUT error data", body["data"])
                self.path(label, "GET", row)
                print("REJECT", label, code, status, sha)
                continue
            check(code == 200, "PUT success")
            put = body["data"]
            for entry in (put, row):
                check(entry["transferId"] == tid and entry["sid"] == c.sid
                      and entry["status"] == "completed" and entry["stage"] == "placed"
                      and entry["direction"] == "upload"
                      and entry["bytesDone"] == entry["bytesTotal"] == SIZE, "placed metadata")
            actual, = [name for name, fp in after.items() if fp[-1] == sha]
            check(actual not in self.published and after[actual][1] == SIZE and
                  (actual == REL.as_posix() if not self.published else
                   Path(actual).parent == REL.parent and
                   re.fullmatch(r"[0-9a-f]{8}-"+re.escape(REL.name), Path(actual).name)),
                  "collision naming")
            self.published[actual] = after[actual]
            print("CONTENT PASS", label, SIZE, sha, actual)
            self.path(label, "PUT", put, actual)
            self.path(label, "GET", row, actual)
        check(after == self.published, "unexpected file or overwritten publication")
        print("TREE PASS", *labels, len(after), "files, previous identities and hashes intact")

    def download_control(self):
        c = self.c
        target = c.root/"received.bin"
        c.download("existing.bin", target)
        check(target.read_bytes() == bytes([3, 1, 4, 1, 5]), "download content")
        row, = [r for r in c.api("GET", c.tasks) if r["direction"] == "download"]
        check(row["stage"] == "sentToBrowser" and row["transferId"] not in self.tasks,
              "download identity")
        self.tasks[row["transferId"]] = ("download", "completed")
        self.path("download", "GET", row)
        print("CONTROL completed download checked")

    def close(self, child):
        c = self.c
        check(tree(c) == self.published and all(r["status"] == self.tasks[t][1]
              for t, r in self.rows().items()), "final session state")
        check(c.api("DELETE", c.path)["closed"] and "closed" in closed(c.socket), "disconnect")
        c.socket.close()
        code = child.exited()
        until(lambda: not c.share.parent.exists() and not child.marker.parent.exists(), "session residue")
        check(all(fingerprint(p) == fp for p, fp in self.sources.items()), "source changed")
        print("EXIT", code, "sources unchanged", len(self.sources), "unique tasks", len(self.tasks))


def exercise(work, root, failures):
    with ExitStack() as stack:
        c = start(stack, work, root)
        a = Session(stack, c, failures)
        first = Child(stack, c)
        a.upload("A1")
        a.upload("A2")
        a.upload("A3", "A4")
        a.upload("A5", status="canceled")
        a.upload("A6", status="failed")
        a.download_control()
        d = Client(root, c.port, c.context, c.headers["Authorization"].removeprefix("Bearer "))
        d.server = c.server
        b = Session(stack, d, failures)
        check(d.sid != c.sid and d.up != c.up and first.running(), "session overlap")
        b.upload("B1")
        check(not a.tasks.keys() & b.tasks.keys(), "shared transfer IDs")
        a.close(first)
        until(lambda: inventory(root) == dict(exchange=1, scratch=1, lease=2), "first teardown")
        second = Child(stack, d)
        check(second.running() and tree(d) == b.published, "second session lost")
        b.close(second)
        until(lambda: not any(inventory(root).values()), "final teardown")
        stop(c)
        print("CLEANUP PASS", inventory(root), "host and proxy stopped")


def main(name):
    check(re.fullmatch("ops-proxy-[0-9a-f]{8}", name), "fixture name")
    work = Path(tempfile.mkdtemp(prefix="ops-collision-", dir=BASE))
    print("Evidence:", work/"collision.log", flush=True)
    failures = []
    with (work/"collision.log").open("x", encoding="utf8", buffering=1) as log, redirect_stdout(log):
        try:
            print("Snapshot", name, "loopback TLS, Axum and synthetic IPC")
            copy_host(BASE/name, work)
            with tempfile.TemporaryDirectory(dir=work, prefix="runtime-") as tmp:
                exercise(work, Path(tmp).resolve(), failures)
            check(not Path(tmp).exists(), "runtime cleanup")
            print("Runtime removed. placedPath failures:", len(failures))
            return int(bool(failures))
        except Exception as exc:
            print("INCOMPLETE", type(exc).__name__)
            for frame in traceback.extract_tb(exc.__traceback__):
                print(Path(frame.filename).name, frame.name, frame.lineno)
            return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
