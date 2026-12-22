"""One bounded Windows x64 run. No target, credentials or repeat parameters."""
import ctypes as ct
import json
import math
import os
from pathlib import Path
import queue
import secrets
import struct
import subprocess as sp
import sys
import tempfile
import threading
import traceback
from time import perf_counter as clock
from build import build, prepare, check, REPO, SDK, fixture_pins, sha, sources
from frames import Frames, REF, echo


def sample(p):
    handle = ct.c_void_p(int(p._handle) if p else -1)
    times = (ct.c_uint64*4)()
    check(ct.windll.kernel32.GetProcessTimes(handle, *(ct.byref(times,i*8) for i in range(4))),
          "process times")
    # PROCESS_MEMORY_COUNTERS on Win64: cb, faults, peak WS, current WS, ...
    mem = (ct.c_uint64*9)()
    check(ct.windll.psapi.GetProcessMemoryInfo(handle, mem, ct.sizeof(mem)), "working set")
    return (times[2]+times[3])/1e7, mem[1], mem[2]


def stats(values):
    a = sorted(values)
    return dict(n=len(a), p50_ms=a[(len(a)-1)//2], p95_ms=a[math.ceil(.95*len(a))-1],
                max_ms=a[-1])


def listen(pipe, packets):
    try:
        while header := pipe.read(5):
            before = clock()
            length, kind = struct.unpack("<IB",header)
            check(kind in (1,2) and 1 < length < 9_000_000, "IPC header")
            data = pipe.read(length-1)
            after = clock()
            check(len(data) == length-1, "IPC short read")
            if kind == 1:
                msg = json.loads(data)
                packets.put((msg["type"],msg["payload"],after,after-before,4+length))
            else:
                packets.put(("frame",data,after,after-before,4+length))
    except Exception:
        packets.put(("invalid",None,clock(),0,0))
    finally:
        packets.put(("eof",None,clock(),0,0))


class Session:
    def __init__(self, base, cert, root, children):
        self.frames = Frames()
        self.lines, self.packets = queue.Queue(), queue.Queue()
        self.sent = self.received = self.frame_bytes = self.read = self.lag = 0
        self.results = {}
        self.scratch = root / "scratch"
        self.scratch.mkdir()
        home = root / "peer"
        for sub in ("Local","Roaming"):
            (home / "AppData" / sub).mkdir(parents=True)
        env = {k:os.environ[k] for k in ("SystemRoot","WINDIR")}
        env.update(TEMP=str(root),TMP=str(root),OPENSSL_MODULES=str(base/"bin/ossl-modules"))
        key,self.pin,self.start,self.end = cert(home,env)

        def launch(name, cwd, **extra):
            p = sp.Popen([base/"bin"/name], cwd=cwd, env=dict(env,**extra), stdin=sp.PIPE,
                         stdout=sp.PIPE, stderr=sp.DEVNULL, creationflags=sp.CREATE_NO_WINDOW)
            children.append(p)
            return p

        self.peer = launch("bench.exe",home,HOME=str(home),USERPROFILE=str(home),
                           WLOG_FILTER="com.freerdp.*:WARN,com.winpr.*:WARN",
                           APPDATA=str(home/"AppData/Roaming"),LOCALAPPDATA=str(home/"AppData/Local"))

        def read_lines():
            for line in self.peer.stdout:
                self.lines.put(line.split())
            self.lines.put([])

        threading.Thread(target=read_lines,daemon=True).start()
        user, password = secrets.token_hex(8), secrets.token_hex(32)
        self.peer.stdin.write((user+password).encode()+key)
        self.peer.stdin.close()
        del key
        self.port, = self.line(b"PORT",1)
        check(0 < self.port < 65536, "port")
        self.helper = launch("ashell-rdp.exe",base/"bin",ASHELL_RDP_SCRATCH=str(self.scratch))
        threading.Thread(target=listen,args=(self.helper.stdout,self.packets),daemon=True).start()
        self.begin()
        self.send("connect",host="127.0.0.1",port=self.port,username=user,domain="LOOP",
                  password=password,width=1920,height=1080,textClipboard=False,fileClipboard=False)

    def line(self, label, n=0):
        line = self.lines.get(timeout=10)
        if not line or line[0] != label:
            print("peer event", line[0] if line and line[0] in
                  (b"EXIT",b"FAIL",b"DRIVE_JOINED",b"CLIP_JOINED",b"PAINT",b"STATS") else "other/EOF")
        check(len(line)==n+1 and line[0]==label and all(x.isdigit() for x in line[1:]),
              "expected peer "+label.decode())
        return [int(x) for x in line[1:]]

    def send(self, kind, **payload):
        data = json.dumps(dict(type=kind,payload=payload)).encode()
        self.helper.stdin.write(struct.pack("<IB",len(data)+1,1)+data)
        self.helper.stdin.flush()
        self.sent += len(data)+5

    def get(self, kind, timeout=12):
        end = clock()+timeout
        while True:
            remaining = end-clock()
            if remaining <= 0:
                raise queue.Empty
            event,data,at,read,size = self.packets.get(timeout=remaining)
            self.received += size
            self.read += read
            self.lag += clock()-at
            if event != "capabilities":
                break
            # This fixture requests neither sharing nor DISP. Include control
            # traffic in IPC accounting without consuming a frame or an ACK.
            check(kind in ("frame","closed") and isinstance(data,dict) and
                  data.get("fileTransferState") == data.get("textClipboardState") == "unknown" and
                  data["fileTransfer"] is data["textClipboard"] is None and
                  data.get("dynamicResolution") is False and
                  data.get("dynamicResolutionState") in ("unknown","negotiating"),
                  "unexpected session capabilities")
        check(event == kind, "expected "+kind+" on helper pipe")
        if kind == "frame":
            self.frame_bytes += size
        return data,at

    def frame(self, phase, expected=0, timeout=12):
        data,at = self.get("frame",timeout)
        seq = self.frames.apply(data,phase,expected)
        self.send("ack",seq=seq)
        return at

    def counters(self):
        f = self.frames
        return dict(ipc_out=self.sent,ipc_in=self.received,frame_bytes=self.frame_bytes,
                    batches=f.seq,changed=f.changes,full=f.full,png=f.png,raw=f.raw,
                    body_read_s=self.read,queue_s=self.lag,decode_s=f.decode,compare_s=f.verify)

    def usage(self):
        return {name:sample(p) for name,p in (("helper",self.helper),("peer",self.peer),("python",None))}

    def begin(self):
        self.previous = self.counters()
        self.initial = self.usage()
        self.t = clock()

    def finish(self, name):
        elapsed = clock()-self.t
        row = {k:v-self.previous[k] for k,v in self.counters().items()}
        row["wall_s"] = elapsed
        for k,(cpu,peak,rss) in self.usage().items():
            row[k] = dict(cpu_s=cpu-self.initial[k][0],peak_ws=peak,end_ws=rss)
        self.results[name] = row
        return row

    def login(self):
        data,at = self.get("certificate")
        check(data["host"]=="127.0.0.1" and data["port"]==self.port and data["changed"] is False
              and data["issuer"]==data["subject"]=="CN=AShell-Loopback" and data["pinEligible"] is True
              and data["fingerprint"]==self.pin and data["validFrom"]==self.start.strftime("%Y-%m-%dT%H:%M:%SZ")
              and data["validTo"]==self.end.strftime("%Y-%m-%dT%H:%M:%SZ"), "certificate mismatch")
        self.send("certificateDecision",accept=True,remember=False)
        ready,rt = self.get("ready")
        check(ready == dict(width=1920,height=1080,sharedFrames=1), "ready geometry")
        first = self.frame("login")
        while self.frames.tiles != REF:
            check(clock()-self.t < 15, "first desktop timeout")
            self.frame("login")
        done = clock()
        row = self.finish("login")
        for tag in (b"NLA",b"CONNECTED",b"PAINT"):
            self.line(tag)
        self.network = self.line(b"STATS",2)
        row.update(cert_ms=(at-self.t)*1000,ready_ms=(rt-self.t)*1000,
                   first_packet_ms=(first-self.t)*1000,complete_ms=(done-self.t)*1000,
                   peer_rdp=self.network)

    def press(self, code):
        for down in (True,False):
            self.send("key",scanCode=code,extended=False,down=down)

    def inputs(self):
        self.begin()
        times = []
        for i in range(1,101):
            t = clock()
            self.press(30)
            while True:
                at = self.frame("input",i)
                if self.frames.tiles[256,0] == echo(i):
                    break
                check(clock()-t < 3,"input timeout")
            verified = clock()
            number,arrived,sent = self.line(b"ECHO",3)
            check(number == i and t <= arrived/1e6 <= sent/1e6 and arrived/1e6 <= at, "peer clock")
            times.append(dict(to_peer_ms=arrived/1000-t*1000,peer_call_ms=(sent-arrived)/1000,
                              return_ms=(at-arrived/1e6)*1000,pipe_ms=(at-t)*1000,
                              checked_ms=(verified-t)*1000))
        self.finish("input")["timings"] = times

    def scroll(self):
        self.begin()
        self.press(31)
        net = self.line(b"STATS",2)
        self.results["input"]["peer_rdp"] = [a-b for a,b in zip(net,self.network)]
        start, = self.line(b"START",1)
        while self.frames.markers[-1] < 1800:
            check(clock()-self.t < 68, "scroll timeout")
            self.frame("scroll")
        self.frames.final()
        row = self.finish("scroll")
        steps = []
        while not steps or steps[-1] != 1800:
            n, = self.line(b"STEP",1)
            check((not steps or steps[-1]<n) and n<=1800, "peer schedule")
            steps.append(n)
        self.network = self.line(b"STATS",2)
        check(self.frames.complete <= set(steps) and row["wall_s"] >= 60, "unsent step")
        row.update(generated=len(steps),complete_positions=len(self.frames.complete),
                   peer_rdp=[a-b for a,b in zip(self.network,net)],trigger_ms=start/1000-self.t*1000)
        self.begin()
        while clock()-self.t < 30:
            try:
                self.frame("idle",timeout=max(0,30-(clock()-self.t)))
            except queue.Empty:
                break
        self.frames.final()
        self.finish("idle")

    def close(self):
        self.send("disconnect")
        self.get("closed")
        self.get("eof")
        tail = self.line(b"STATS",2)
        self.line(b"EXIT")
        check(self.lines.get(timeout=4)==[] and self.peer.wait(timeout=5)==0 and
              self.helper.wait(timeout=5)==0 and not any(self.scratch.iterdir()), "shutdown")
        if "idle" in self.results:
            self.results["idle"]["peer_rdp_through_close"] = [a-b for a,b in zip(tail,self.network)]


def session(base, cert, last=False):
    children = []
    with tempfile.TemporaryDirectory(dir=base/"tmp") as tmp:
        try:
            s = Session(base,cert,Path(tmp),children)
            s.login()
            if last:
                s.inputs()
                print("100 echoes verified, starting scroll",flush=True)
                s.scroll()
            s.close()
        finally:
            for p in reversed(children):
                if p.poll() is None:
                    p.kill()
                p.wait()
                p.stdin.close()
                p.stdout.close()
    check(not Path(tmp).exists(), "temporary profile")
    return s.results


def measure(base, cert):
    def snapshot():
        return {p.relative_to(base).as_posix(): sha(p) for p in (base/"bin").rglob("*") if p.is_file()}

    # prepare() writes the executable. Pin the binary after that step.
    pins = snapshot()
    prepared = json.loads((base/"sources.json").read_bytes())
    check(pins["bin/bench.exe"] == prepared["peer"] and pins["bin/ashell-rdp.exe"] == prepared["exe"],
          "prepared binary drift")
    summary = {"scope": "synthetic Windows x64 FreeRDP to Helper IPC and pixel checker",
               "resolution": [1920, 1080], "artifacts": pins, "source": prepared,
               "unmeasured": ["browser or native FPS", "local pointer latency", "local input queue P95",
                              "remote RTT", "mstsc comparison"], "attempts": 0, "completed": 0, "failed": [],
               "inputsVerified": False}
    rows = []
    try:
        with (base/"samples.jsonl").open("x", encoding="utf-8") as out:
            for i in range(1, 21):
                summary["attempts"] = i
                try:
                    row = session(base,cert,i==20)
                except (RuntimeError, TimeoutError, queue.Empty, sp.SubprocessError) as error:
                    origin = next((item for item in reversed(traceback.extract_tb(error.__traceback__))
                                   if Path(item.filename).parent == Path(__file__).parent), None)
                    result = {"sample": i, "ok": False, "errorType": type(error).__name__,
                              "at": f"{Path(origin.filename).name}:{origin.lineno}" if origin else None}
                    summary["failed"].append(result)
                    print(json.dumps(result),file=out,flush=True)
                    print(i,"failed",result["errorType"],result["at"],flush=True)
                    continue
                rows.append(row)
                print(json.dumps({"sample": i,"ok": True,**row}),file=out,flush=True)
                print(i,round(row["login"]["complete_ms"],2),"ms",flush=True)
        check(pins == snapshot() and prepared["sdk"] == sha(SDK/"manifest.json") and
              prepared["helper"] == sources(base/"helper") == sources(REPO/"crates/ashell-rdp") and
              fixture_pins() == prepared["fixture"],"benchmark input changed")
        summary["inputsVerified"] = True
    finally:
        summary["completed"] = len(rows)
        if rows:
            summary["completeLogin"] = stats([r["login"]["complete_ms"] for r in rows])
        long = next((row for row in rows if "scroll" in row),None)
        if long:
            summary["echo"] = {key: stats([x[key] for x in long["input"]["timings"]])
                               for key in ("to_peer_ms","peer_call_ms","return_ms","pipe_ms","checked_ms")}
            scroll = long["scroll"]
            summary["scroll"] = dict(scroll, received_ipc_batches_per_s=scroll["batches"]/scroll["wall_s"],
                                     complete_positions_per_s=scroll["complete_positions"]/scroll["wall_s"])
            summary["idle"] = long["idle"]
        with (base/"summary.json").open("x", encoding="utf-8") as out:
            json.dump(summary,out,indent=2)
    check(len(rows)==20 and not summary["failed"],"failed benchmark samples, see summary.json")
    print("PASS: headless IPC only")


if __name__ == "__main__":
    check(len(sys.argv)==1,"no arguments")
    fixture_pins()
    base = build()
    measure(base,prepare(base))
