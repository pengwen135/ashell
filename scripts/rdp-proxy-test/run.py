"""Windows loopback only. No real server entry point, user configuration or external target."""
from contextlib import ExitStack, closing
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import json
import os
from pathlib import Path
import queue
import re
import runpy
import secrets
import shutil
import ssl
import struct
import subprocess as sp
import sys
import tempfile
import threading
from time import monotonic, sleep
import zipfile

import asyncio
from websockets.asyncio.client import connect
from websockets.exceptions import ConnectionClosed, InvalidStatus

HERE = Path(__file__).resolve().parent
# interruption.py redirects HERE to its private relay after importing this module.
STAGE_WASM = runpy.run_path(str(HERE.parent/"rdp-acceptance/wasm.py"))["stage"]
RUNTIME = HERE.parent/"test-rdp-ui-loopback/build.py"
HOST_INPUTS = ("target/debug/ui-router.exe", "target/debug/conpty.dll", "target/debug/winpty.dll",
               "src-tauri/src/config/mod.rs")
RUNTIME_CASES = {"missing-module": "ossl-modules/legacy.dll", "missing-manifest": "rdp-manifest.json",
                 "missing-dll": "libfreerdp-client3.dll", "wrong-version": "rdp-manifest.json",
                 "wrong-helper": "rdp-manifest.json", "tamper-dll": "libz-1.dll",
                 "wrong-machine": "libwinpr3.dll"}
TOOLS = Path("D:/tools/ashell-rdp-build")
# One existing, exclusive output root for build.ps1 and all proxy entries.
BASE = Path(os.environ.get("RDP_PROXY_TMP", TOOLS))
if (not re.fullmatch("[A-Za-z]:", BASE.drive) or not BASE.is_absolute()
        or BASE.resolve(strict=True) != BASE or not BASE.is_dir()
        or BASE.is_relative_to(HERE.parents[1])):
    raise RuntimeError("Expected a private local proxy workspace outside the repository")
HOST = "127.0.0.1"
MIB = 1024**2
CHUNK = 65536
SIZE = 8*MIB+123
CAP = "/api/rdp/capabilities"
SESSIONS = "/api/rdp/sessions"


def check(ok, msg):
    if not ok:
        raise RuntimeError(msg)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def until(test, label):
    limit = monotonic()+5
    while monotonic() < limit:
        if test():
            return
        sleep(.025)
    raise RuntimeError(label)


def launch(stack, root, args, env, line, tag):
    proc = sp.Popen(args, cwd=root, env=env, creationflags=sp.CREATE_NO_WINDOW,
                    stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.DEVNULL)

    def close():
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=10)
        proc.stdin.close()
        proc.stdout.close()

    stack.callback(close)
    proc.stdin.write(line.encode()+b"\n")
    proc.stdin.flush()
    ports = queue.Queue()

    def watch():
        for row in proc.stdout:
            if row.startswith(tag+b" ") and row.strip().split()[-1].isdigit():
                ports.put(int(row.strip().split()[-1]))
        ports.put(0)

    threading.Thread(target=watch, daemon=True).start()
    port = ports.get(timeout=30)
    check(0 < port <= 65535, "isolated service startup")
    return port, proc


def host_inputs(work, fault=False):
    manifest = work/"fixture.json"
    check(manifest.is_file() and not manifest.is_symlink(), "fresh fixture.json required")
    data = manifest.read_bytes()
    meta = json.loads(data)
    pins = meta["files"]
    check(meta["format"] == 1 and ("storage-fault.diff" in pins) == fault, "wrong fixture identity")
    for name in HOST_INPUTS:
        path = work/name
        check(path.resolve() == path and digest(path) == pins[name], "isolated fixture input "+name)
    check('var_os("UI_DATA")' in (work/HOST_INPUTS[-1]).read_text(encoding="utf8"),
          "isolated build required")
    print("fixture.json", hashlib.sha256(data).hexdigest())
    return pins


def start(stack, work, root, *, fault=False):
    pins = host_inputs(work, fault)
    for name in HOST_INPUTS[:3]:
        dest = root/Path(name).name
        check(not os.path.lexists(dest), "runtime must be fresh")
        shutil.copyfile(work/name, dest)
        check(digest(dest) == pins[name], "private copy "+name)
    role = "fault" if fault else "control"
    # The builder's --synthetic branch stages files only. No rebuild, no Go alias.
    staged = sp.check_output([sys.executable, "-I", "-B", RUNTIME, "--synthetic",
                              root, role, pins[HOST_INPUTS[0]]], stdin=sp.DEVNULL,
                             creationflags=sp.CREATE_NO_WINDOW, text=True, timeout=30)
    print(staged.strip(), flush=True)
    (root/"dist").mkdir()
    STAGE_WASM(root/"dist/rdp-wasm")
    env = {k:os.environ[k] for k in ("SystemRoot","WINDIR")}
    env.update({k:str(root) for k in ("USERPROFILE","HOME","APPDATA","LOCALAPPDATA","TMP","TMPDIR","TEMP")})
    env["PATH"] = str(Path(env["SystemRoot"])/"System32")
    cert = runpy.run_path(str(HERE.parent/"rdp-loopback/packaged.py"))["certificate"]
    cert.__globals__["TOOLS"] = Path(os.environ.get("RDP_UI_SDK", TOOLS/"loopback"))/"ucrt64"
    key,_,_,_ = cert(root,env)
    token = secrets.token_hex(32)
    exe = str(root/"ui-router.exe")
    app = dict(env, ASHHELL_FORCE_KEY_FILE="1",UI_DATA=str(root), ASHELL_RDP_HELPER=exe,
               ASHELL_RDP_ALLOWED_TARGETS="rdp.invalid:3389", ASHELL_RDP_TRUSTED_PROXY=HOST,
               ASHELL_RDP_FILE_BYTES=str(12*MIB), ASHELL_RDP_SESSION_BYTES=str(64*MIB),
               ASHELL_RDP_TOTAL_BYTES=str(512*MIB))
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations(cafile=str(root/"cert.pem"))
    bootstrap = token+"\n"+secrets.token_urlsafe(24)

    def boot(*, feature_case=None):
        child = app.copy()
        if feature_case is not None:
            check(feature_case in ("rdp-off", "files-off", "missing-helper", *RUNTIME_CASES, "restored"),
                  "unknown feature case")
            child["ASHELL_RDP_ENABLED"] = "0" if feature_case == "rdp-off" else "1"
            child["ASHELL_RDP_FILES_ENABLED"] = "0" if feature_case == "files-off" else "1"
            if feature_case == "missing-helper":
                missing = root/"missing-helper.exe"
                check(not os.path.lexists(missing), "expected absent private Helper")
                child["ASHELL_RDP_HELPER"] = str(missing)
        port, server = launch(stack,root,[exe],child,bootstrap,b"UI_PORT")
        tls, proxy = launch(stack,root,[shutil.which("node"),HERE/"proxy.mjs"],env,
                            json.dumps(dict(port=port,key=key.decode("ascii"))),b"TLS_PORT")
        client = Client(root,tls,context,token)
        client.server, client.proxy, client.restart = server, proxy, boot
        return client

    return boot()


class Wire:
    """Keep TLS reads and writes on a single event loop, including the upgrade."""
    def __init__(self, client, origin):
        self.runner = asyncio.Runner()
        try:
            self.ws = self.runner.run(asyncio.wait_for(connect(
                f"wss://{HOST}:{client.port}/api/rdp/stream", ssl=client.context,
                origin=origin, proxy=None, compression=None, open_timeout=6,
                close_timeout=2), 7))
        except BaseException:
            self.runner.close()
            raise

    def recv(self, timeout):
        return self.runner.run(asyncio.wait_for(self.ws.recv(), timeout))

    def send(self, data):
        self.runner.run(self.ws.send(data))

    def interrupt(self):
        self.ws.transport.abort()
        self.runner.run(asyncio.wait_for(self.ws.wait_closed(), 3))

    def close(self):
        if self.runner:
            try:
                self.runner.run(self.ws.close())
            finally:
                self.runner.close()
                self.runner = None


class Client:
    def __init__(self, root, port, context, token):
        self.root, self.port, self.context = root, port, context
        self.origin = f"https://{HOST}:{port}"
        self.headers = {"Origin":self.origin,"Authorization":"Bearer "+token,
                        "X-Forwarded-Proto":"http"}  # proxy must replace this
        self.request_id = 0

    def http(self):
        return closing(http.client.HTTPSConnection(HOST,self.port,context=self.context,timeout=15))

    def api(self, method, path, obj=None, status=200, omit=(), extra=None):
        headers = {k:v for k,v in self.headers.items() if k not in omit}
        headers.update(extra or {})
        data = None
        if obj is not None:
            data = json.dumps(obj).encode()
            headers["Content-Type"] = "application/json"
        with self.http() as conn:
            conn.request(method,path,data,headers)
            started = monotonic()
            try:
                response = conn.getresponse()
            finally:
                if path in (CAP, SESSIONS):
                    print(method, path, "headers wait ms", round(1000*(monotonic()-started)), flush=True)
            raw = response.read()
            check(response.status==status,f"{method} expected {status}, got {response.status}")
            if path.startswith("/api/rdp/"):
                check(response.getheader("Cache-Control")=="no-store","RDP no-store")
            if status!=200:
                return raw
            body = json.loads(raw)
            if method == "DELETE" and path == getattr(self, "path", None):
                check(body["code"] == 0 and body["data"]["closed"] is True, "session close unconfirmed")
            return body["data"]

    def ws(self, origin):
        return Wire(self, origin)

    def preflight(self):
        with self.http() as conn:
            conn.request("GET","/rdp-wasm/rdp_web_bg.wasm")
            resp = conn.getresponse()
            check(resp.status==200 and resp.getheader("Content-Type")=="application/wasm","Wasm MIME")
            wasm = resp.read()
            check(len(wasm)>8 and wasm.startswith(b"\0asm") and hashlib.sha256(wasm).hexdigest()
                  ==digest(self.root/"dist/rdp-wasm/rdp_web_bg.wasm"),"Wasm bytes")
            print("Wasm HTTP 200 application/wasm",len(wasm),hashlib.sha256(wasm).hexdigest())
        self.api("GET",CAP,status=401,omit=("Authorization",))
        self.api("GET",CAP+"?fixture=1",status=403)
        self.api("GET",CAP,status=403,extra={"Origin":"http://127.0.0.1"})
        self.api("GET",CAP,status=403,omit=("Origin",),extra={"Sec-Fetch-Site":"cross-site"})
        for origin in (None,"https://127.0.0.1:1"):
            try:
                with closing(self.ws(origin)):
                    raise RuntimeError("unexpected WS origin acceptance")
            except InvalidStatus as err:
                check(err.response.status_code==403,"WS boundary")
        self.api("POST",SESSIONS,dict(pad="a"*65536),413)
        with self.http() as conn:
            conn.putrequest("POST",SESSIONS)
            conn.putheader("Content-Length",str(16*MIB+1))
            conn.endheaders()
            rejected = conn.getresponse()
            check(rejected.status==413 and not rejected.read(),"proxy Content-Length limit")
        caps = self.api("GET",CAP,omit=("Origin",),extra={"Sec-Fetch-Site":"same-origin"})
        check(caps["available"] and caps["fileTransfer"] and caps["directoryDownload"] and
              caps["limits"]["fileBytes"]==12*MIB and caps["limits"]["sessionBytes"]==64*MIB,
              "private runtime and quotas")
        print("HTTP auth, HTTPS origin, query exclusion, WSS origin, JSON 413, limits OK")

    def send(self, kind, **payload):
        self.request_id += 1
        self.socket.send(json.dumps(dict(version=1,sid=self.sid,viewId="home",generation=1,
                                         requestId=self.request_id,type=kind,payload=payload)))

    def frame(self, seq, *, resume=False):
        prompted = False
        ready = seq>1 and not resume
        for _ in range(12):
            msg = self.socket.recv(timeout=6)
            if isinstance(msg,bytes):
                check(ready and struct.unpack_from("<6I",msg)==(1,seq,seq,0,1,1)
                      and len(msg)==48+640*360*4,"refresh response")
                expected = b"".join((bytes.fromhex(a)*320+bytes.fromhex(b)*320)*180
                                    for a,b in [("0c5688ff","29b19bff"),("094364ff","eaa23eff")])
                check(struct.unpack_from("<6I",msg,24)==(0,0,640,360,0,len(expected))
                      and msg[48:]==expected,"synthetic full frame pixels")
                self.send("ack",seq=seq)
                return
            event = json.loads(msg)
            if event["type"]=="certificate":
                cert = event["payload"]
                check(seq==1 and not ready and not prompted and cert["fingerprint"]=="AB"*32
                      and cert["host"]=="rdp.invalid" and cert["port"]==3389
                      and cert["subject"]=="CN=rdp.invalid" and cert["issuer"]=="IPC Test CA"
                      and cert["validFrom"]=="2020-01-02T03:04:05Z"
                      and cert["validTo"]=="2099-01-02T03:04:05Z"
                      and cert["pinEligible"] is True and cert["changed"] is False
                      and cert["remembered"] is False, "synthetic certificate")
                prompted = True
                self.send("certificateDecision",accept=True,remember=False)
            elif event["type"]=="ready":
                check(seq!=1 or prompted, "ready before certificate decision")
                check(event["sid"]==self.sid and event["viewId"]=="home" and event["generation"]==1
                      and event["payload"]["width"]==640 and event["payload"]["height"]==360,"ready identity")
                ready = True
            else:
                check(event["type"] not in ("error","closed"),"IPC helper stopped")
        raise RuntimeError("no binary refresh")

    def open(self):
        host = self.api("POST","/api/hosts",dict(gid=0,name="proxy fixture",addr="rdp.invalid",
                                                port="3389",username="fixture",protocol="rdp"))
        session = self.api("POST",SESSIONS,dict(hostId=host["id"],width=640,height=360,
                           password="fixture",sharing=dict(drive=True,textClipboard=True,
                                                         textToRemote=False,textFromRemote=True)))
        self.sid = session["sid"]
        self.path = SESSIONS+"/"+self.sid
        self.tasks = self.path+"/transfers"
        self.headers["X-RDP-Control"] = session["controlToken"]
        self.api("GET",self.tasks,status=403,omit=("X-RDP-Control",))
        self.socket = self.ws(self.origin)
        self.socket.send(json.dumps(dict(type="attach",ticket=session["ticket"],viewId="home")))
        self.frame(1)
        self.share = Path((self.root/"drive").read_text(encoding="utf8")).resolve()
        check(self.share.parent.parent==self.root and self.share.name=="share","isolated drive")
        self.up = self.share/"上传"
        self.down = self.share/"下载"
        print("WSS attach, synthetic certificate, ready and initial frame OK")

    def task(self, tid):
        return next(row for row in self.api("GET",self.tasks) if row["transferId"]==tid)

    def refresh_during_put(self, tid):
        check(self.task(tid)["status"]=="running","PUT not running before refresh")
        start = monotonic()
        self.send("refresh")
        self.frame(2)
        ms = (monotonic()-start)*1000
        after = self.task(tid)
        check(after["status"]=="running" and after["bytesDone"]>=MIB,"refresh did not overlap PUT")
        print("PUT running",after["bytesDone"],"WSS refresh to frame + ACK ms",round(ms,2))

    def put(self, name, size, *, cancel=False, slow=False):
        item = self.api("POST",self.tasks,dict(direction="upload",name=name.split("/")[-1],
                                               relativePath=name,size=size))
        tid = item["transferId"]
        path = self.tasks+"/"+tid
        target = self.up/name
        def entries():
            return {p.relative_to(self.share.parent) for p in self.share.parent.rglob("*")}
        before = entries()
        sha = hashlib.sha256()
        t = monotonic()
        with self.http() as conn, ThreadPoolExecutor(max_workers=1) as executor:
            refresh = None
            conn.putrequest("PUT",path+"/content")
            for k,v in self.headers.items():
                conn.putheader(k,v)
            conn.putheader("Content-Length",str(size))
            conn.endheaders()
            sent = 0
            while sent < size:
                n = min(size-sent,CHUNK)
                chunk = hashlib.shake_256(str(sent).encode()).digest(n)
                conn.send(chunk)
                sha.update(chunk)
                sent += n
                if slow:
                    sleep(.012)
                if sent==MIB and (slow or cancel):
                    until(lambda:self.task(tid)["bytesDone"]==sent,"no streaming progress")
                    check(not target.exists() and self.task(tid)["status"]=="running" and
                          bool(entries()-before),"partial was published or missing staging file")
                    if cancel:
                        result = self.api("DELETE",path)
                        check(result["status"]=="canceled","cancel response")
                        break
                    refresh = executor.submit(self.refresh_during_put,tid)
            if refresh:
                refresh.result(timeout=10)
            resp = conn.getresponse()
            body = resp.read()
            check(resp.getheader("Cache-Control")=="no-store","PUT cache")
            if cancel:
                check(resp.status==409 and self.task(tid)["status"]=="canceled","canceled PUT")
                until(lambda:entries()==before,"cancellation residue")
                print("Canceled at",sent,"PUT 409, no staging or target residue")
                return
            check(resp.status==200 and json.loads(body)["data"]["stage"]=="placed","upload result")
        check(target.stat().st_size==size and digest(target)==sha.hexdigest(),"uploaded content")
        print("PUT",size,sha.hexdigest(),"elapsed ms",round(1000*(monotonic()-t),2))
        return target

    def download(self, name, target, directory=False):
        entry = next(e for e in self.api("GET",self.path+"/files") if e["name"]==name)
        check(entry["ready"] and bool(entry.get("directory"))==directory,"return file readiness")
        plan = dict(direction="download",fileId=entry["fileId"],confirmSnapshot=directory)
        tid = self.api("POST",self.tasks,plan)["transferId"]
        count = 0
        t = monotonic()
        with self.http() as conn, target.open("xb") as out:
            conn.request("GET",self.tasks+"/"+tid+"/content",headers=self.headers)
            resp = conn.getresponse()
            check(resp.status==200 and resp.getheader("Content-Type")=="application/octet-stream"
                  and resp.getheader("Content-Disposition")=="attachment" and
                  resp.getheader("Cache-Control")=="no-store","download headers")
            while block := resp.read(CHUNK):
                count += len(block)
                out.write(block)
                if count==CHUNK and int(resp.getheader("Content-Length"))>MIB:
                    progress = self.task(tid)
                    print("GET first 64 KiB, upstream task",progress["status"],progress["bytesDone"])
                    check(progress["status"]=="running" and
                          CHUNK<=progress["bytesDone"]<int(resp.getheader("Content-Length")),
                          "streaming download not observed before upstream completion")
            check(count==int(resp.getheader("Content-Length")),"download length")
        task = self.task(tid)
        check(task["stage"]=="sentToBrowser" and task["status"]=="completed"
              and task["bytesDone"]==count,"download task")
        print("GET",count,digest(target),"elapsed ms",round(1000*(monotonic()-t),2))

    def deadlines(self):
        with closing(self.ws(self.origin)) as ws:
            t = monotonic()
            try:
                ws.recv(timeout=9)
                raise RuntimeError("unattached socket produced data")
            except ConnectionClosed:
                elapsed = monotonic()-t
                check(4.8<=elapsed<9,"attach deadline")
                print("Unattached WSS closed after",round(elapsed,3),"s",flush=True)
        plan = self.api("POST",self.tasks,dict(direction="upload",name="timeout.bin",size=2*CHUNK))
        tid = plan["transferId"]
        before = set(self.share.parent.rglob("*"))
        with self.http() as conn:
            conn.timeout = 75
            conn.putrequest("PUT",self.tasks+"/"+tid+"/content")
            for k,v in self.headers.items():
                conn.putheader(k,v)
            conn.putheader("Content-Length",str(2*CHUNK))
            conn.endheaders()
            conn.send(bytes(CHUNK))
            t = monotonic()
            until(lambda:self.task(tid)["bytesDone"]==CHUNK,"timeout staging")
            resp = conn.getresponse()
            elapsed = monotonic()-t
            check(resp.status==400 and b"RDP_TRANSFER_TIMEOUT" in resp.read()
                  and 59<=elapsed<75 and self.task(tid)["status"]=="failed","upload deadline")
            until(lambda:set(self.share.parent.rglob("*"))==before,"timeout residue")
            print("Stalled PUT HTTP 400 RDP_TRANSFER_TIMEOUT after",round(elapsed,3),"s, no residue")

    def exercise(self, timeouts):
        self.preflight()
        try:
            self.open()
            failure = self.api("POST",self.tasks,dict(direction="upload",name="limit.bin",
                                                       size=12*MIB+1),400)
            check(b"RDP_FILE_QUOTA" in failure and not self.api("GET",self.tasks),"quota rejection")
            print("Quota HTTP 400 RDP_FILE_QUOTA, no task created")
            item = self.api("POST",self.tasks,dict(direction="upload",name="over.bin",size=1))
            tid = item["transferId"]
            with self.http() as conn:
                conn.request("PUT",self.tasks+"/"+tid+"/content",b"xx",self.headers)
                response = conn.getresponse()
                check(response.status==400 and b"RDP_FILE_QUOTA" in response.read()
                      and self.task(tid)["status"]=="failed" and not (self.up/"over.bin").exists(),
                      "body exceeds declared size")
            print("Oversized body HTTP 400, failed task, no published file")
            self.put("取消.bin",4*MIB,cancel=True)
            blob = self.put("项目/二级/实测.bin",SIZE,slow=True)
            empty = self.put("项目/二级/空.bin",0)
            # This synthetic peer-side copy is the only non-HTTP file operation.
            # It does not model RDPDR or a real remote filesystem.
            for src in (blob,empty):
                shutil.copyfile(src,self.down/src.name)
                dest = self.root/src.name
                self.download(src.name,dest)
                check(digest(dest)==digest(src),"download digest")
            shutil.copytree(self.up/"项目",self.down/"项目")
            archive = self.root/"check.zip"
            self.download("项目",archive,True)
            with zipfile.ZipFile(archive) as z:
                files = [n for n in z.namelist() if not n.endswith("/")]
                check(len(files)==2,"ZIP membership")
                for src in (blob,empty):
                    with z.open(src.relative_to(self.up).as_posix()) as part:
                        check(hashlib.file_digest(part,"sha256").hexdigest()==digest(src),"ZIP digest")
            print("Confirmed directory snapshot, Chinese hierarchy and hashes OK")
            if timeouts:
                self.deadlines()
        finally:
            if hasattr(self,"path"):
                self.api("DELETE",self.path)
            if hasattr(self,"socket"):
                self.socket.close()
        until(lambda:not list(self.root.glob("ashell-*")) and
              not list((self.root/"rdp-leases").glob("*")), "session cleanup")
        check((self.root/"events").read_text().count("connect ")==1,"session count")


def main():
    check(len(sys.argv)>=2 and sys.argv[2:] in ([],["--timeouts"]) and
          re.fullmatch(r"ops-proxy-[0-9a-f]{8}",sys.argv[1]),"isolated build name")
    work = BASE/sys.argv[1]
    check(work.resolve().parent==BASE.resolve() and not work.is_junction()
          and (work/"tmp").resolve().parent==work, "work directory")
    with tempfile.TemporaryDirectory(dir=work/"tmp") as tmp, ExitStack() as stack:
        client = start(stack,work,Path(tmp))
        client.exercise("--timeouts" in sys.argv)
    check(not Path(tmp).exists(),"runtime directory cleanup")
    print("PASS loopback TLS/Axum with synthetic IPC only, removed private runtime")


if __name__ == "__main__":
    try:
        main()
    except Exception as err:
        # Avoid printing response bodies, HTTP headers, session IDs or command arguments.
        trace = err.__traceback__
        while trace.tb_next and trace.tb_next.tb_frame.f_code.co_filename==__file__:
            trace = trace.tb_next
        print("FAILED line",trace.tb_lineno,type(err).__name__,str(err) if type(err) is RuntimeError else "")
        sys.exit(1)
