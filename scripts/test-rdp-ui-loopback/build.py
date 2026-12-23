"""Windows x64 only. --synthetic stages a private IPC fixture without building.
The regular entry builds the real peer and Go Helper. Keep this file standalone
for rdp-loopback/cursor.py and resize-ui.py, which snapshot the builder.
"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import winreg

if sys.version_info < (3, 13) or sys.platform != "win32":
    raise SystemExit("Windows Python 3.13+ required")

repo = Path(__file__).resolve().parents[2]
synthetic = sys.argv[1:2] == ["--synthetic"]
files = sys.argv[2:] == ["--files"]
repaint = sys.argv[2:] == ["--repaint"]
paste = sys.argv[2:] == ["--paste"]
text_publish = sys.argv[2:] == ["--text-publish"]
if synthetic:
    if len(sys.argv) != 5 or sys.argv[3] not in ("web", "control", "fault"):
        raise SystemExit("Expected private directory, fixture role and router SHA-256")
    _, _, folder, role, expected = sys.argv
else:
    if len(sys.argv) != 2 and not (files or repaint or paste or text_publish):
        raise SystemExit("Unexpected peer option")
    folder = sys.argv[1]
source = Path(os.environ.get("RDP_UI_SDK", "D:/tools/ashell-rdp-build/loopback")).resolve(strict=True)
base = Path(folder).resolve()
if any(base == p or p in base.parents for p in (repo, source)):
    raise SystemExit("Expected an isolated temporary directory")

settings = (source / "build/CMakeCache.txt").read_text().splitlines()
for flag in ("WITH_NATIVE_SSPI:BOOL=OFF", "WITH_KRB5:BOOL=OFF", "WITH_SERVER:BOOL=ON",
             "WITH_PLATFORM_SERVER:BOOL=OFF", "WITH_SHADOW:BOOL=OFF", "WITH_PROXY:BOOL=OFF",
             "CHANNEL_CLIPRDR_SERVER:BOOL=ON", "CHANNEL_RDPDR_SERVER:BOOL=ON"):
    if flag not in settings:
        raise SystemExit("Expected isolated peer SDK setting " + flag)
for lib in ("freerdp3", "freerdp-client3", "winpr3"):
    pc = (source / f"sdk/lib/pkgconfig/{lib}.pc").read_text().splitlines()
    if [line for line in pc if line.startswith("Version:")] != ["Version: 3.35.0"]:
        raise SystemExit("Unexpected SDK version " + lib)

# Locked Windows x64 OpenSSL 4.1.1-3 pins from rdp-stage.py. The test SDK
# deliberately has native SSPI disabled and is never a release package.
PROVIDER = "ossl-modules/legacy.dll"
LOCKED = {
    PROVIDER: "d639f7416a5a4334f3d9abc55ebca8513e8f17a88af3b311499adb048a2db47b",
    "libcrypto-4-x64.dll": "650a87d86fd91240dcb6582837a7c3751ee1500fd101e38fa722547364071f6c",
    "libssl-4-x64.dll": "1af1aa851e3cce8a2358b7aee5254992025deb76ae3f2f935241e3903878d65d",
}
DLLS = ("libfreerdp3.dll", "libfreerdp-client3.dll", "libwinpr3.dll", "libz-1.dll", *LOCKED)
manifest = json.loads((source / "manifest.json").read_bytes())


def image(path, library):
    with path.open("rb") as stream:
        dos = stream.read(64)
        offset = int.from_bytes(dos[60:64], "little")
        stream.seek(offset)
        pe = stream.read(64)
        if (dos[:2] != b"MZ" or offset < 64 or len(pe) != 64 or pe[:6] != b"PE\0\0\x64\x86"
                or bool(pe[23] & 0x20) != library or pe[24:26] != b"\x0b\x02"):
            raise SystemExit("Unexpected x64 PE " + path.name)
        stream.seek(0)
        return hashlib.file_digest(stream, "sha256").hexdigest()


def components(dest, provider_dir, peer=False):
    (dest/"ossl-modules").mkdir()
    pins = {}
    names = (*DLLS, "libfreerdp-server3.dll") if peer else DLLS
    for name in names:
        key = ("ucrt64/lib/" if name == PROVIDER else "bin/") + name
        origin = provider_dir/name if name == PROVIDER else source/key
        sha = manifest[key]
        if sha != LOCKED.get(name, sha) or image(origin, True) != sha:
            raise SystemExit("SDK runtime digest mismatch " + name)
        target = dest/name
        with origin.open("rb") as src, target.open("xb") as out:
            shutil.copyfileobj(src, out)
        if image(target, True) != sha:
            raise SystemExit("Private runtime digest mismatch " + name)
        if name == "libwinpr3.dll" and b"WITH_NATIVE_SSPI=ON" in target.read_bytes():
            raise SystemExit("Expected non-SSPI loopback SDK")
        if name in DLLS:
            pins[name] = sha
    return pins


def publish(exe, sha, pins, identity):
    # ipc.rs uses a fixed manifest key even when ASHELL_RDP_HELPER points
    # at ui-router.exe. Never create an executable alias in the session root.
    if image(exe, False) != sha or set(pins) != set(DLLS):
        raise SystemExit("Private Helper identity or inventory mismatch")
    for name, expected_sha in pins.items():
        if image(exe.parent/name, True) != expected_sha:
            raise SystemExit("Component changed before publication " + name)
    meta = dict(host="x86_64-pc-windows-msvc", freerdp="3.35.0", openssl="4.1.1-3",
                go="1.25.1", fixture=identity, files={"ashell-rdp.exe": sha, **pins})
    data = (json.dumps(meta, sort_keys=True, indent=2)+"\n").encode()
    path = exe.parent/"rdp-manifest.json"
    with path.open("xb") as out:
        out.write(data)
    if path.read_bytes() != data:
        raise SystemExit("Runtime manifest changed")
    print(identity, "Helper", sha, "manifest", hashlib.sha256(data).hexdigest(), flush=True)


if synthetic:
    # Only a freshly copied Rust router may act as the synthetic Helper.
    # The go version here models the wire contract, not the Rust compiler.
    exe = base/"ui-router.exe"
    if (not base.is_dir() or Path(folder) != base or (base/"rdp-manifest.json").exists()
            or (base/"ashell-rdp.exe").exists() or exe.is_symlink()
            or exe.stat().st_nlink != 1 or image(exe, False) != expected):
        raise SystemExit("Expected isolated synthetic router copy")
    provider = source/"ucrt64/lib"
    if role == "web" and "RDP_UI_RUNTIME" in os.environ:
        provider = Path(os.environ["RDP_UI_RUNTIME"]).resolve(strict=True)
        if (provider/"rdp-manifest.json").exists() or (provider/"ashell-rdp.exe").exists():
            raise SystemExit("RDP_UI_RUNTIME must be the isolated SDK provider directory")
    publish(exe, expected, components(base, provider), "synthetic Rust IPC "+role)
    sys.exit(0)

base.mkdir(mode=0o700)
for name in ("bin", "peer", "peer/AppData", "peer/AppData/Roaming",
             "peer/AppData/Local", "helper", "tmp"):
    (base / name).mkdir()

try:
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\FreeRDP\Server",
                        0, winreg.KEY_READ | winreg.KEY_WOW64_64KEY) as key:
        winreg.QueryValueEx(key, "SspiModule")
        raise SystemExit("Custom server SSPI module configured")
except FileNotFoundError:
    pass

sdk = base / "sdk"
shutil.copytree(source / "sdk", sdk)
pins = components(base/"bin", source/"ucrt64/lib", peer=True)

go = Path(shutil.which("go"))
tool = source / "ucrt64/bin"
env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR")}
env.update(PATH=os.pathsep.join(map(str, (tool, go.parent, Path(env["SystemRoot"])/"System32"))),
           TEMP=str(base/"tmp"), TMP=str(base/"tmp"), USERPROFILE=str(base), HOME=str(base),
           APPDATA=str(base), LOCALAPPDATA=str(base), GOPATH=str(base/"go"), GOCACHE=str(base/"cache"),
           GOMODCACHE=str(base/"mod"), GOENV="off", GOWORK="off", GOTOOLCHAIN="local",
           GOPROXY="off", GOSUMDB="off", GOTELEMETRY="off", GOOS="windows", GOARCH="amd64", CGO_ENABLED="1",
           CC="gcc", CGO_CFLAGS="-O2 -g -D__STDC_NO_THREADS__=1",
           PKG_CONFIG_PATH=str(sdk/"lib/pkgconfig"), PKG_CONFIG_LIBDIR=str(sdk/"lib/pkgconfig"))

def run(*args, cwd=base):
    return subprocess.check_output(args, cwd=cwd, env=env, text=True, stdin=subprocess.DEVNULL)

for path in (repo/"crates/ashell-rdp").iterdir():
    if path.suffix in (".go", ".c", ".h", ".mod", ".sum"):
        shutil.copyfile(path, base/"helper"/path.name)
libs = ["freerdp-server3", "freerdp3", "winpr3"]
if run("pkg-config", "--modversion", *libs).split() != ["3.35.0"] * 3:
    raise SystemExit("Unexpected SDK version")

# Only the disposable peer changes. Signal file contains no data. Its main
# loop starts the real RDPDR read after the Vue upload has been published.
def replace(text, old, new):
    if text.count(old) != 1:
        raise SystemExit("Unexpected peer source")
    return text.replace(old, new)

peer = (repo/"scripts/rdp-loopback/peer.c").read_text(encoding="utf-8")
channels = (repo/"scripts/rdp-loopback/channels.h").read_text(encoding="utf-8")
if paste or text_publish:
    start = channels.index("static UINT list_received(")
    end = channels.index("static UINT text_requested(", start)
    vectors = Path(__file__).with_name("paste-peer.h").read_text(encoding="utf8")
    if text_publish:
        vectors = "#define ASHELL_FIXTURE_TEXT_PUBLISH 1\n" + vectors
    channels = channels[:start] + vectors + "\n" + channels[end:]
    peer = replace(peer, '    if (code == 30) puts((flags & KBD_FLAGS_RELEASE) ? "KEY_UP" : "KEY_DOWN");', """
    if (code == 30) puts((flags & KBD_FLAGS_RELEASE) ? "KEY_UP" : "KEY_DOWN");
    if (code == 0x1d) {
        puts((flags & KBD_FLAGS_RELEASE) ? "CTRL_UP" : "CTRL_DOWN");
#ifndef ASHELL_FIXTURE_TEXT_PUBLISH
        if (flags & KBD_FLAGS_RELEASE) InterlockedIncrement(&paste_chord_done);
#endif
    }
    if (code == 0x2f) puts((flags & KBD_FLAGS_RELEASE) ? "V_UP" : "V_DOWN");
""")
if files:
    # Keep the original NLA, clipboard and display handlers. Only substitute
    # drive callbacks in this invocation's private copy.
    start = channels.index("static UINT attached(")
    end = channels.index("static void channels_start(", start)
    vectors = (repo/"scripts/rdp-loopback/files-peer.h").read_text(encoding="utf8")
    channels = channels[:start] + vectors + channels[end:]
channels = replace(channels, "static UINT attached(", "static volatile LONG pending_read;\nstatic UINT attached(")
first = "    return next_file(c);" if files else "    return c->DriveOpenFile(c, c, dev_id,"
channels = replace(channels, first, """
    InterlockedExchange(&pending_read, 1);
    return 0;
}
static UINT start_read(RdpdrServerContext* c)
{
""" + first)
peer = replace(peer, "static BOOL activate(", """
static BOOL unicode_key(rdpInput* in, UINT16 flags, UINT16 code)
{
    if (!(flags & KBD_FLAGS_RELEASE) && code == 0x4e2d) puts("UNICODE");
    return TRUE;
}
static BOOL activate(""")
peer = replace(peer, "p->context->input->KeyboardEvent = key;", """
    OPTION(UnicodeInput, TRUE);
    p->context->input->UnicodeKeyboardEvent = unicode_key;
    p->context->input->KeyboardEvent = key;""")
peer = replace(peer, "HANDLE handles[32];", """
        if (GetFileAttributesA("uploaded") != INVALID_FILE_ATTRIBUTES &&
            InterlockedExchange(&pending_read, 0)) CHECK(!start_read(drive));
        HANDLE handles[32];""")
peer = replace(peer, "{ 10, 0 }", "{ 60, 0 }")
peer = replace(peer, "GetTickCount64() + 20000", "GetTickCount64() + 90000")
if repaint:
    patch = (repo/"scripts/rdp-loopback/repaint-peer.h").read_text(encoding="utf-8")
    peer = replace(peer, "static BOOL connected(", patch + "\nstatic BOOL connected(")
    peer = replace(peer, "HANDLE handles[32];", "CHECK(repaint(p));\n        HANDLE handles[32];")
(base/"peer.c").write_text(peer, encoding="utf-8")
(base/"channels.h").write_text(channels, encoding="utf-8")
flags = run("pkg-config", "--cflags", "--libs", *libs).split()
run("gcc", "-O2", "-D__STDC_NO_THREADS__=1", "-DUNICODE", "-Werror=incompatible-pointer-types",
    "peer.c", "-o", "bin/peer.exe", *flags, "-lws2_32")
run(go, "build", "-mod=readonly", "-trimpath", "-buildvcs=false", "-o", base/"bin/ashell-rdp.exe",
    ".", cwd=base/"helper")
helper = base/"bin/ashell-rdp.exe"
identity = run(go, "version", "-m", helper).splitlines()
if (not identity[0].endswith(": go1.25.1") or
        not {"path\tashell.local/ashell-rdp", "build\tCGO_ENABLED=1",
             "build\tGOOS=windows", "build\tGOARCH=amd64"} <= {row.strip() for row in identity}):
    raise SystemExit("Unexpected Go Helper build identity")
publish(helper, image(helper, False), pins, "loopback Go/cgo non-SSPI")
print("Built isolated FreeRDP 3.35.0 peer and product helper")
