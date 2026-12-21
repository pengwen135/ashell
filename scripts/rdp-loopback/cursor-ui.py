"""Windows real loopback. --handover tests two windows instead of the five-step baseline."""
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
resize = runpy.run_path(str(HERE/"resize-ui.py"))
cursor = runpy.run_path(str(HERE/"cursor.py"))
BASE, check, replace = resize["BASE"], resize["check"], resize["replace"]
copy_tree, sha = resize["copy_tree"], resize["sha"]


def environment(work):
    env = resize["environment"](work)
    env.update(GOPROXY="off", GOSUMDB="off", GOTOOLCHAIN="local", RAYON_NUM_THREADS="2",
               npm_config_offline="true", npm_config_update_notifier="false",
               npm_config_cache=str(work/"npm"), RDP_BROWSER="C:/Program Files/Google/Chrome/Application/chrome.exe")
    return env


def adapt(work, handover=False):
    # Generate only private adapters. Use the existing login, cert verification,
    # pixel check, helper supervisor, Axum router and browser cleanup unchanged.
    scripts = work/"repo/scripts"
    ui = scripts/"test-rdp-ui-loopback"
    builder = (scripts/"test-rdp-ui-rust.mjs").read_text(encoding="utf8")
    (scripts/"test-rdp-ui-cursor-rust.mjs").write_text(
        replace(builder, '"ui-router","-j","6"', '"ui-router","-j","2"'), encoding="utf8")
    entry = (scripts/"test-rdp-ui.mjs").read_text(encoding="utf8")
    entry = 'import {observe} from "./rdp-loopback/cursor-ui.mjs"\n'+entry
    entry = replace(entry, "const msg=JSON.parse(data)", "const msg=JSON.parse(data)\n    observe(msg)")
    entry = replace(entry, '"./test-rdp-ui-loopback/peer.mjs"', '"./test-rdp-ui-loopback/cursor-peer.mjs"')
    entry = replace(entry, '"./test-rdp-ui-loopback/flow.mjs"', '"./test-rdp-ui-loopback/cursor-flow.mjs"')
    entry = replace(entry, "const binary=compile(root)", "const binary=process.env.CURSOR_ROUTER")
    entry = replace(entry, 'e.stack?.match(/test-rdp-ui', 'e.stack?.match(/(?:cursor-ui|test-rdp-ui)')
    peer = (ui/"peer.mjs").read_text(encoding="utf8")
    peer = 'import {mkdirSync,cpSync} from "node:fs"\n'+peer
    peer = peer[:peer.index("  const build=")] + '''  mkdirSync(base)
  cpSync(process.env.CURSOR_BIN,join(base,"bin"),{recursive:true})
  for(const name of ["peer","peer/AppData","peer/AppData/Local","peer/AppData/Roaming"])mkdirSync(join(base,name))
''' + peer[peer.index("  const tool="):]
    peer = replace(peer, 'if(scenario==="display" || files)', 'if(files)')
    peer = replace(peer, "if(allowed.has(line)) events.add(line)", '''
        if(["NLA","CONNECTED","PAINT","EXIT"].includes(line) || /^cursor-(new|position|hidden|default|cached)$/.test(line)){
          if(events.has(line)) events.add("FAILED")
          events.add(line)
          console.log("peer",line)
        }else if(!line.startsWith("PORT "))events.add("FAILED")''')
    peer = peer[:peer.index("      ...(files &&")] + '''
      trigger:name=>writeFileSync(join(cwd,"cursor-"+name),"",{flag:"wx"}),
''' + peer[peer.index("      async login(fill)"):]
    flow = (ui/"flow.mjs").read_text(encoding="utf8")
    flow = 'import {desktop} from "../rdp-loopback/cursor-ui.mjs"\n'+flow[:flow.index('  stage("input")')]
    flow = replace(flow, '  for(let i=0;i<3;i++) await click(".rdp-view form input[type=checkbox]","",i)',
                   '''  assert.ok(await evaluate("![...document.querySelectorAll('.rdp-view form input[type=checkbox]')].some(c=>c.checked)"))''')
    if handover:
        # Attach CDP to the popup before its upgrade completes. Pause only
        # client reads after attach, keeping all server traffic observable.
        proxy = (scripts/"test-rdp-ui-proxy.mjs").read_text(encoding="utf8")
        proxy = replace(proxy, "    dst.end()", """    if(req.url==="/api/rdp/stream" && state.streams===1)
      state.openGuest=()=>dst.end()
    else dst.end()""")
        proxy = replace(proxy, "state.streams++", """state.streams++
        if(state.streams===1) state.homeSocket=socket
        if(state.streams===2) peer.once("data",()=>{
          socket.pause()
          state.guestSocket=socket
        })""")
        path = scripts/"test-rdp-ui-cursor-proxy.mjs"
        path.write_text(proxy, encoding="utf8")
        subprocess.run(["node", "--check", path], env=environment(work), cwd=work, check=True)
        entry = replace(entry, '"./test-rdp-ui-proxy.mjs"', '"./test-rdp-ui-cursor-proxy.mjs"')
        flow = replace(flow, "cursor-ui.mjs", "cursor-handover.mjs")
        flow = replace(flow, "state,sleep,downloads", "state,sleep,downloads,home,select")
    extra = ",home,select,click,find" if handover else ""
    flow += "  await desktop({peer,wait,shot,evaluate,call,state,sleep,bar,en,stage,observed,x,y"+extra+"})\n}\n"
    for path, data in [(scripts/"test-rdp-ui-cursor-wire.mjs", entry),
                       (ui/"cursor-peer.mjs", peer), (ui/"cursor-flow.mjs", flow)]:
        path.write_text(data, encoding="utf8")
    for path in [scripts/"test-rdp-ui-cursor-wire.mjs", ui/"cursor-peer.mjs", ui/"cursor-flow.mjs",
                 scripts/"rdp-loopback/cursor-ui.mjs", scripts/"rdp-loopback/cursor-handover.mjs"]:
        subprocess.run(["node", "--check", path], env=environment(work), cwd=work, check=True)


def prepare(work, handover=False):
    (work/"tmp").mkdir()
    (work/"empty.cnf").touch()
    resize["snapshot"](work)
    repo = work/"repo"
    for name in ("cursor.py", "cursor-peer.h", "cursor-ui.mjs", "cursor-ui.py", "cursor-handover.mjs", "run.py"):
        dest = repo/"scripts/rdp-loopback"/name
        shutil.copyfile(HERE/name, dest)
        check(sha(HERE/name) == sha(dest), "snapshot changed: "+name)
    adapt(work, handover)
    for line in (work/"snapshot.sha256").read_text(encoding="utf8").splitlines():
        expected, name = line.split("  ", 1)
        check(sha(repo/name) == expected == sha(ROOT/name), "inconsistent snapshot: "+name)
    rust = repo/"src-tauri/src"
    downstream = any('"cursor"' in p.read_text(encoding="utf8") for p in rust.rglob("*.rs")
                     if "tests" not in p.parts and p.name != "protocol.rs" and "rdp" in str(p.relative_to(rust)))
    print("Private adapter syntax PASS. Rust cursor downstream candidate:", downstream, flush=True)
    return downstream


def browser(work):
    repo = work/"repo"
    env = environment(work)
    cursor["build"](work)
    copy_tree(ROOT/"node_modules", repo/"node_modules")
    for name in ("cache", "index"):
        copy_tree(BASE/"cargo/registry"/name, work/"cargo/registry"/name)
    subprocess.run([BASE/"rust/bin/cargo.exe", "fetch", "--offline", "--locked", "--target", "x86_64-pc-windows-gnu"],
                   env=env, cwd=repo/"src-tauri", check=True)
    resize["terminal"](work)
    with (work/"rust.log").open("xb") as log:
        subprocess.run(["node", "--input-type=module", "-e",
                        "import {compile} from './scripts/test-rdp-ui-cursor-rust.mjs';compile(process.cwd())"],
                       env=env, cwd=repo, stdout=log, stderr=subprocess.STDOUT, check=True)
    router, = (work/"tmp").glob("rdp-vue-*/target/debug/ui-router.exe")
    for name in ("conpty", "winpty"):
        dll = name+".dll"
        shutil.copyfile(repo/"src-tauri/resources"/name/"x86_64"/dll, router.parent/dll)
    print("router", sha(router), flush=True)
    run_browser(work, router, "chrome")
    if EDGE.is_file():
        run_browser(work, router, "edge")


EDGE = Path("C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe")


def run_browser(work, router, name):
    env = environment(work)
    env.update(CURSOR_BIN=str(work/"built/bin"), CURSOR_ROUTER=str(router))
    args = ["node", "scripts/test-rdp-ui-cursor-wire.mjs", str(work/"wasm"), "--loopback", "--strict-loopback"]
    if name == "edge":
        env["RDP_BROWSER"] = str(EDGE)
        args.append("--en")
    with (work/(name+".log")).open("xb") as log:
        result = subprocess.run(args, cwd=work/"repo", env=env, stdout=log, stderr=subprocess.STDOUT)
    for folder in (work/"tmp").glob("ashell-rdp-ui-*/private"):
        check(folder.resolve() == folder and folder.parent.parent == work/"tmp", "unexpected profile")
        shutil.rmtree(folder)
        raise RuntimeError("abnormal profile cleanup")
    check(result.returncode == 0, "see "+name+".log")
    print("PASS", name, "cursor loopback", flush=True)


if __name__ == "__main__":
    check(sys.platform == "win32" and sys.version_info >= (3, 13)
          and set(sys.argv[1:]) <= {"--check", "--handover"}, "Windows Python 3.13+, optional --check --handover")
    root = Path(tempfile.mkdtemp(prefix="cursor-ui-", dir=BASE))
    print(root, flush=True)
    ready = prepare(root, "--handover" in sys.argv)
    if "--check" not in sys.argv:
        check(ready, "Rust cursor WebSocket downstream missing, browser not started")
        browser(root)
