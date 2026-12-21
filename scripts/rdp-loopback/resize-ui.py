"""Windows x64 only. Run from the repository with python -B resize-ui.py."""
import hashlib
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
BASE = Path("D:/tools/ashell-rdp-build")
SDK = BASE/"loopback"


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


def copy_tree(src, dst):
    rc = subprocess.run([Path(os.environ["SystemRoot"])/"System32/robocopy.exe", src, dst,
                         "/E", "/XJ", "/R:0", "/W:0", "/XD", ".vite", ".vite-temp", "__pycache__"],
                        stdout=subprocess.DEVNULL).returncode
    check(rc < 8, "copy failed "+src.name)


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def snapshot(work):
    repo = work/"repo"
    repo.mkdir()
    for name in ("src", "src-tauri/src", "src-tauri/assets", "src-tauri/resources",
                 "crates/ashell-rdp", "crates/rdp-renderer/src", "scripts/test-rdp-ui-loopback"):
        skip = ["__pycache__", "target"]
        if name == "src-tauri/resources":
            skip.append("bin")
        shutil.copytree(ROOT/name, repo/name, ignore=shutil.ignore_patterns(*skip))
    for name in ("index.html", "ai-harness.html", "vite.config.ts", "env.d.ts", "package.json",
                 "package-lock.json", "tsconfig.json", "tsconfig.app.json", "tsconfig.node.json",
                 "public/icon.png", "public/icon-nobg.png", "src-tauri/Cargo.toml", "src-tauri/Cargo.lock",
                 "src-tauri/build.rs", "crates/rdp-renderer/Cargo.toml", "scripts/test-rdp-ui*.mjs",
                 "scripts/rdp-loopback/peer.c", "scripts/rdp-loopback/channels.h",
                 "scripts/rdp-loopback/resize*.*", "scripts/rdp-acceptance/wasm.py"):
        for src in ROOT.glob(name):
            dest = repo/src.relative_to(ROOT)
            dest.parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(src, dest)
    lines = []
    for p in sorted(repo.rglob("*")):
        if p.is_file():
            rel = p.relative_to(repo)
            digest = sha(p)
            check(digest == sha(ROOT/rel), "snapshot changed")
            lines.append(f"{digest}  {rel.as_posix()}\n")
    (work/"snapshot.sha256").write_bytes("".join(lines).encode())
    print("snapshot", len(lines), sha(work/"snapshot.sha256"), flush=True)
    runpy.run_path(str(repo/"scripts/rdp-acceptance/wasm.py"))["stage"](work/"wasm")


def environment(work):
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "ComSpec", "PATHEXT")}
    paths = [work/"repo/src-tauri/resources/winpty/x86_64", BASE/"ucrt64/bin", BASE/"rust/bin", Path(shutil.which("go")).parent,
             Path(sys.executable).parent, Path(shutil.which("node")).parent,
             Path(env["SystemRoot"])/"System32", Path(env["SystemRoot"])]
    env.update(PATH=os.pathsep.join(map(str, paths)), CARGO_HOME=str(work/"cargo"),
               CARGO_NET_OFFLINE="true", RDP_UI_TMP=str(work/"tmp"), RDP_UI_SDK=str(SDK),
               OPENSSL=str(SDK/"ucrt64/bin/openssl.exe"), OPENSSL_CONF=str(work/"empty.cnf"),
               GOTELEMETRY="off", PYTHONUTF8="1", PYTHONDONTWRITEBYTECODE="1")
    env.update({k: str(work/"tmp") for k in ("TEMP", "TMP", "APPDATA", "LOCALAPPDATA", "HOME", "USERPROFILE")})
    return env


def terminal(work):
    # winpty-rs searches its own crate directory before considering NuGet.
    # Only use the prepared x64 import library and repository runtime files.
    src, = (BASE/"cargo/registry/src").glob("*/winpty-rs-1.0.8/target/debug/conpty.lib")
    crate, = (work/"cargo/registry/src").glob("*/winpty-rs-1.0.8")
    dest = crate/"target/debug"
    dest.mkdir(exist_ok=True, parents=True)
    shutil.copyfile(src, dest/"conpty.lib")
    check(sha(dest/"conpty.lib") == "6486d242e32ce361480dd7efc84eda39423007fac53a9923f218a620f013cc1e",
          "ConPTY import library")
    for name in ("conpty.dll", "OpenConsole.exe"):
        shutil.copyfile(work/"repo/src-tauri/resources/conpty/x86_64"/name, dest/name)


def prepare():
    work = Path(tempfile.mkdtemp(prefix="inp01-ui-", dir=BASE))
    print(work, flush=True)
    (work/"tmp").mkdir()
    (work/"empty.cnf").touch()
    snapshot(work)
    copy_tree(BASE/"cargo/registry/cache", work/"cargo/registry/cache")
    copy_tree(BASE/"cargo/registry/index", work/"cargo/registry/index")
    subprocess.run([BASE/"rust/bin/cargo.exe", "fetch", "--offline", "--locked", "--target", "x86_64-pc-windows-gnu"],
                   env=environment(work), cwd=work/"repo/src-tauri", check=True)
    terminal(work)
    with (work/"rust.log").open("xb") as log:
        subprocess.run(["node", "--input-type=module", "-e",
                        "import {compile} from './scripts/test-rdp-ui-rust.mjs';console.log(compile(process.cwd()))"],
                       cwd=work/"repo", env=environment(work), stdout=log, stderr=subprocess.STDOUT, check=True)
    return work


def replace(text, old, new):
    check(text.count(old) == 1, "changed test interface: "+old[:42])
    return text.replace(old, new)


def build_peer(work):
    scripts = work/"repo/scripts"
    ui = scripts/"test-rdp-ui-loopback"
    # Mouse first: pointerdown focuses the real RDP keyboard textarea.
    h = (scripts/"rdp-loopback/resize-peer.h").read_text(encoding="utf8")
    for old, new in [
        ("static UINT32 width = 256;", "static UINT32 width = 256, height = 240;"),
        ("pdu->Monitors[0].Height != 240", "pdu->Monitors[0].Height != (pdu->Monitors[0].Width == 320 ? 252 : 240)"),
        ("width = next;", "width = next;\n    height = width == 320 ? 252 : 240;"),
        ("FreeRDP_DesktopHeight, 240", "FreeRDP_DesktopHeight, height"),
        ("FreeRDP_DesktopHeight) != 240", "FreeRDP_DesktopHeight) != height"),
        ("y < 240", "y < height"), ("y != 239", "y != height-1"),
        (".destTop=236, .destBottom=239", ".destTop=height-4, .destBottom=height-1"),
        ("input_step >= 2", "(input_step != 2 && input_step != 3)"),
        ("(input_step == 1)) return FALSE;", "(input_step == 3)) return FALSE;"),
        ("(input_step != 2 && input_step != 3) ||\n        !!(flags & PTR", "input_step >= 2 ||\n        !!(flags & PTR"),
        ("(input_step == 2)) return FALSE;", "(input_step == 0)) return FALSE;"),
        ("if (input_step != 4) return TRUE;", "if (input_step != 2) return TRUE;"),
        ('printf("LAYOUT %u %u\\n", phase, width);', 'printf("LAYOUT %u %u %u\\n", phase, width, height);'),
        ('printf("PAINTED %u %u\\n", phase, width);', 'printf("PAINTED %u %u %u\\n", phase, width, height);')
    ]:
        h = replace(h, old, new)
    builder = (ui/"build.py").read_text(encoding="utf8")
    # Reuse the stock builder up to the test-only channel/peer adaptation.
    start = builder.index('if files:\n    # Keep')
    end = builder.index('(base/"peer.c").write_text', start)
    patch = '''channels = channels[:channels.index("static UINT layout_received(")] + HEADER + "\\n" + channels[channels.index("static BOOL start_display("):]
channels = replace(channels, "= layout_received;", "= request_layout;")
peer = peer[:peer.index("static BOOL key(")] + peer[peer.index("static BOOL connected("):]
peer = replace(peer, "if (status == WAIT_TIMEOUT) continue;",
               "if (status == WAIT_TIMEOUT) { CHECK(apply_layout(p)); continue; }")
peer = replace(peer, "if (active) CHECK(start_display(p));",
               "if (active) CHECK(start_display(p)); CHECK(apply_layout(p));")
peer = replace(peer, "{ 10, 0 }", "{ 60, 0 }")
peer = replace(peer, "GetTickCount64() + 20000", "GetTickCount64() + 90000")
'''
    entry = ui/"resize-build.py"
    entry.write_text(builder[:start]+"HEADER = "+repr(h)+"\n"+patch+builder[end:], encoding="utf8")
    with (work/"go.log").open("xb") as log:
        subprocess.run([sys.executable, "-I", "-B", entry, work/"built"], cwd=work,
                       env=environment(work), stdout=log, stderr=subprocess.STDOUT, check=True)
    for name in ("ashell-rdp.exe", "peer.exe"):
        print(name, sha(work/"built/bin"/name), flush=True)


def adapt(work):
    scripts = work/"repo/scripts"
    ui = scripts/"test-rdp-ui-loopback"
    entry = (scripts/"test-rdp-ui.mjs").read_text(encoding="utf8")
    entry = 'import {observe} from "./rdp-loopback/resize-ui.mjs"\n'+entry
    entry = replace(entry, "const binary=compile(root)", "const binary=process.env.RESIZE_ROUTER")
    check('args.includes("--strict-loopback")' in entry, "strict loopback isolation required")
    entry = replace(entry, "const msg=JSON.parse(data)", "const msg=JSON.parse(data)\n    observe(msg)")
    entry = replace(entry, 'console.error("Loopback failed"', '''if(/^Timeout: [a-zA-Z0-9 .-]+$/.test(e.message))console.error(e.message)
    if(/^pixels |^corner |^DISP /.test(peer.stage)) await shot("resize-failure").catch(()=>{})
    console.error("Loopback failed"''')
    entry = replace(entry, "e.stack?.match(/test-rdp-ui", "e.stack?.match(/(?:resize-ui|test-rdp-ui)")
    entry = replace(entry, '"./test-rdp-ui-loopback/flow.mjs"', '"./test-rdp-ui-loopback/resize-flow.mjs"')
    entry = replace(entry, '"./test-rdp-ui-loopback/peer.mjs"', '"./test-rdp-ui-loopback/resize-peer.mjs"')
    (scripts/"test-rdp-ui-resize.mjs").write_text(entry, encoding="utf8")
    peer = (ui/"peer.mjs").read_text(encoding="utf8")
    # The verified offline helper and peer are compiled once for both browsers.
    peer = 'import {cpSync,mkdirSync} from "node:fs"\n'+peer
    peer = peer[:peer.index("  const build=")] + '''  mkdirSync(base)
  cpSync(process.env.RESIZE_BIN,join(base,"bin"),{recursive:true})
  for(const name of ["peer","peer/AppData","peer/AppData/Local","peer/AppData/Roaming"])mkdirSync(join(base,name))
''' + peer[peer.index("  const tool="):]
    peer = peer[:peer.index("      ...(files &&")] + peer[peer.index("      uploaded:"):]
    peer = replace(peer, "if(allowed.has(line)) events.add(line)", r'''if(allowed.has(line) || /^(LAYOUT|PAINTED) [0-2] \d+ \d+$|^INPUT [0-2] [0-3]$/.test(line)){
          if(events.has(line))events.add("FAILED")
          events.add(line)
          console.log(Math.round(performance.now()),"peer",line)
        }else if(!line.startsWith("PORT "))events.add("FAILED")''')
    (ui/"resize-peer.mjs").write_text(peer, encoding="utf8")
    flow = (ui/"flow.mjs").read_text(encoding="utf8")
    # Use the original login and strict certificate assertions. Enter sizes
    # through Chromium input rather than dispatching DOM events.
    flow = '''import assert from "node:assert/strict"
import {desktop} from "../rdp-loopback/resize-ui.mjs"
''' + flow[flow.index("export async function flow"):flow.index('  await observed("NLA"')]
    flow = flow[:flow.index("  await evaluate(")] + '''  for(const [i,n] of [256,240].entries()){
    const sel=".rdp-view form input[type=number]"
    await click(sel,"",i)
    await evaluate(find(sel,"",i)+".select()")
    await call("Input.insertText",{text:String(n)})
  }
''' + flow[flow.index("  await peer.login"):]
    flow += "  await desktop({peer,en,wait,find,click,shot,evaluate,call,state,sleep,bar,visible,observed,stage})\n}\n"
    (ui/"resize-flow.mjs").write_text(flow, encoding="utf8")


def manifests(work):
    repo = work/"repo"
    # Keep original inputs separate from the test-only generated adapters.
    for line in (work/"snapshot.sha256").read_text(encoding="utf8").splitlines():
        expected, name = line.split("  ", 1)
        check(sha(repo/name) == expected, "input changed: "+name)
    artifacts = [*work.glob("tmp/rdp-vue-*/target/debug/ui-router.exe"), *work.glob("built/bin/**/*.dll"),
                 *work.glob("built/bin/*.exe"), *work.glob("built/*.c"), *work.glob("built/*.h"),
                 *work.glob("repo/scripts/test-rdp-ui-resize.mjs"),
                 *work.glob("repo/scripts/test-rdp-ui-loopback/resize-*"), *work.glob("wasm/rdp_web*")]
    data = "".join(f"{sha(p)}  {p.relative_to(work).as_posix()}\n" for p in sorted(artifacts))
    (work/"artifacts.sha256").write_bytes(data.encode())


def browser(work, name, logname):
    paths = {"chrome": Path("C:/Program Files/Google/Chrome/Application/chrome.exe"),
             "edge": Path("C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe")}
    if not paths[name].is_file():
        print("NOT TESTED", name, "browser unavailable", flush=True)
        return name == "edge"  # Only Edge is optional. A skip is not browser evidence.
    router, = (work/"tmp").glob("rdp-vue-*/target/debug/ui-router.exe")
    env = environment(work)
    env.update(RDP_BROWSER=str(paths[name]), RESIZE_BIN=str(work/"built/bin"), RESIZE_ROUTER=str(router))
    args = ["node", "scripts/test-rdp-ui-resize.mjs", str(work/"wasm"), "--loopback", "--strict-loopback"]
    if name == "edge":
        args.append("--en")
    before = set((work/"tmp").glob("ashell-rdp-ui-*"))
    with (work/logname).open("xb") as log:
        result = subprocess.run(args, cwd=work/"repo", env=env, stdout=log, stderr=subprocess.STDOUT)
    for out in set((work/"tmp").glob("ashell-rdp-ui-*")) - before:
        private = out/"private"
        if private.exists():
            check(private.resolve() == private and private.parent.parent == work/"tmp", "unexpected profile")
            shutil.rmtree(private)
            raise RuntimeError("fixture failed before normal profile cleanup: "+logname)
    print(logname, "exit", result.returncode, flush=True)
    return result.returncode == 0


if __name__ == "__main__":
    check(sys.platform == "win32" and sys.version_info >= (3, 13) and len(sys.argv) == 1, "Windows Python 3.13+")
    root = prepare()
    build_peer(root)
    copy_tree(ROOT/"node_modules", root/"repo/node_modules")
    adapt(root)
    manifests(root)
    check(all([browser(root, name, name+".log") for name in ("chrome", "edge")]), "see browser logs")
