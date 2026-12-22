"""Offline, Windows x64, single-session fixture. No arbitrary host or account."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess as sp
import sys
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
SDK = Path("D:/tools/ashell-rdp-build/loopback")
TOOLS = SDK / "ucrt64/bin"


def check(ok, label):
    if not ok:
        raise RuntimeError(label)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def sources(root):
    return {p.name: sha(p) for p in root.iterdir() if p.suffix in (".go",".mod",".sum",".h",".c")}


def build():
    check(sys.platform == "win32" and sys.version_info >= (3, 13) and
          os.environ["PROCESSOR_ARCHITECTURE"].upper() == "AMD64", "Windows x64 Python 3.13+")
    parent = Path(os.environ["RDP_BENCH_TMP"]).resolve(strict=True)
    check(not parent.is_relative_to(REPO) and not parent.is_relative_to(SDK.parent), "external benchmark directory")
    work = Path(tempfile.mkdtemp(dir=parent, prefix="ops-bench-"))
    base = work / "trial"
    print("Workspace", work.name, flush=True)
    env = dict(os.environ, PATH=str(TOOLS)+";"+os.environ["PATH"], RDP_UI_SDK=str(SDK),
               TMP=str(work), TEMP=str(work), PYTHONDONTWRITEBYTECODE="1")
    # Existing builder checks SSPI/Kerberos isolation, custom SSPI registry
    # override, SDK version and DLL digests. Its helper uses private Go caches.
    with (work / "build.log").open("wb") as log:
        sp.run([sys.executable, "-B", HERE.parent / "test-rdp-ui-loopback/build.py", base],
               env=env, cwd=work, stdout=log, stderr=sp.STDOUT, check=True, timeout=600)
    return base


def fixture_pins():
    baseline = Path(os.environ["RDP_ACCEPTANCE_BASE"])
    index = (baseline / "baseline.json").read_bytes()
    check(hashlib.sha256(index).hexdigest() == os.environ["RDP_ACCEPTANCE_SHA256"], "untrusted baseline")
    manifest = (baseline / "source.json").read_bytes()
    check(hashlib.sha256(manifest).hexdigest() == json.loads(index)["manifests"]["source"], "source manifest drift")
    pins = json.loads(manifest)
    names = ["scripts/rdp-loopback/peer.c", "scripts/rdp-loopback/channels.h", "scripts/rdp-bench/pattern.h"]
    expected = {name: pins[name] for name in names}
    check(all(sha(REPO/name) == pin for name, pin in expected.items()), "current fixture drift")
    return expected


def prepare(base):
    manifest = json.loads((SDK / "manifest.json").read_text())
    for path in (base / "bin").rglob("*.dll"):
        name = "ucrt64/lib/ossl-modules/legacy.dll" if path.name == "legacy.dll" else "bin/"+path.name
        check(sha(path) == manifest[name], "runtime hash")
    helper = sources(base / "helper")
    check(helper == sources(REPO / "crates/ashell-rdp"), "helper snapshot drift")
    loop = HERE.parent / "rdp-loopback"
    inputs = fixture_pins()
    # Keep the upstream listener, TLS/NLA policy, logon checks and private SAM.
    peer_bytes = (loop / "peer.c").read_bytes()
    check(hashlib.sha256(peer_bytes).hexdigest() == inputs["scripts/rdp-loopback/peer.c"],
          "peer source changed while reading")
    src = peer_bytes.decode("utf-8").replace("\r\n", "\n")
    src = src[:src.index("static BOOL key(")] + '#include "pattern.h"\n' + src[src.index("static BOOL connected("):]
    edits = [
        ("static BOOL active;", "static BOOL active;\nstatic char user[17];\nstatic WCHAR wide[17];"),
        ('id->UserLength != 7 || !id->User || memcmp(id->User, L"fixture", 14)',
         'id->UserLength != 16 || !id->User || memcmp(id->User, wide, 32)'),
        ('char secret[65]', '''if (fread(user,1,16,stdin)!=16 || strspn(user,"0123456789abcdef")!=16)
        return FALSE;
    for (int i=0;i<16;i++) wide[i]=user[i];
    char secret[65]'''),
        ('fputs("fixture:LOOP::", f);', 'fprintf(f,"%s:LOOP::",user);'),
        ('freerdp_key_new_from_file_enc("key.pem", NULL);', '''NULL;
    char pem[8192]={0};
    size_t len=fread(pem,1,sizeof(pem)-1,stdin);
    CHECK(len && feof(stdin) && len<sizeof(pem)-1);
    k=freerdp_key_new_from_pem(pem);
    SecureZeroMemory(pem,sizeof(pem));'''),
        ("p->context->input->MouseEvent = mouse;", ""),
        ("GetTickCount64() + 20000", "GetTickCount64() + 135000"),
        ("DWORD status = WaitForMultipleObjects(n, handles, FALSE, 200);",
         "DWORD delay; CHECK(tick(&delay));\n        DWORD status = WaitForMultipleObjects(n, handles, FALSE, delay);"),
        ("    channels_stop();", "    CHECK(stats());\n    channels_stop();"),
    ]
    for old, new in edits:
        check(src.count(old) == 1, "peer source changed")
        src = src.replace(old, new)
    (base / "bench.c").write_text(src)
    shutil.copyfile(HERE / "pattern.h", base / "pattern.h")
    shutil.copyfile(loop / "channels.h", base / "channels.h")
    check(sha(base/"channels.h") == inputs["scripts/rdp-loopback/channels.h"] and
          sha(base/"pattern.h") == inputs["scripts/rdp-bench/pattern.h"] and fixture_pins() == inputs,
          "benchmark fixture changed while copying")
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR")}
    pc = str(base / "sdk/lib/pkgconfig")
    env.update(PATH=str(TOOLS)+";"+env["SystemRoot"]+r"\System32", TEMP=str(base / "tmp"),
               TMP=str(base / "tmp"), PKG_CONFIG_PATH=pc, PKG_CONFIG_LIBDIR=pc)
    flags = sp.check_output([TOOLS / "pkg-config.exe", "--cflags", "--libs", "freerdp-server3",
                             "freerdp3", "winpr3"], env=env, cwd=base, text=True).split()
    with (base / "gcc.log").open("wb") as log:
        sp.run([TOOLS / "gcc.exe", "-O2", "-D__STDC_NO_THREADS__=1", "-DUNICODE",
                "-Werror=incompatible-pointer-types", "bench.c", "-o", "bin/bench.exe",
                *flags, "-lws2_32"], cwd=base, env=env, check=True, stderr=log)
    (base / "sources.json").write_text(json.dumps(dict(helper=helper,
        exe=sha(base / "bin/ashell-rdp.exe"), peer=sha(base / "bin/bench.exe"),
        sdk=sha(SDK / "manifest.json"), fixture=inputs), indent=2))
    cert = runpy.run_path(str(loop / "packaged.py"))["certificate"]
    cert.__globals__["TOOLS"] = SDK / "ucrt64"
    return cert
