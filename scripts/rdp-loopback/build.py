"""Offline build from a new read-only input snapshot. Windows x64 only."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
ROOT = Path("D:/tools/ashell-rdp-build")
WORK = ROOT / "loopback"
SDK = WORK / "sdk"
TOOLS = WORK / "ucrt64"
BIN = WORK / "bin"
ARCHIVE = "freerdp-3.35.0.tar.gz"
DIGEST = "573106e98d0a5cc74d7321ac0966bc0a73a5e02f2c0acca72a2de30fbe39acb8"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def require(value, error):
    if not value:
        raise SystemExit(error)


def run(*args, log, cwd=WORK):
    print(log, flush=True)
    with (WORK / log).open("wb") as stream:
        sp.run(args, cwd=cwd, stdout=stream, stderr=sp.STDOUT, check=True)


def unpack(source, expected, *members):
    path = WORK / source.name
    if not path.exists():
        shutil.copy2(source,path)
    require(sha(path)==expected, "Wrong SHA256: " + path.name)
    run(Path(os.environ["SystemRoot"]) / "System32/tar.exe", "-xf", path, *members,
        log="unpack.log")


def sdk(snapshot):
    require(not (WORK/"build").exists(), "Use --sdk-ready with an existing verified SDK")
    for line in (snapshot/"rdp-ucrt64.sha256").read_text().splitlines():
        digest, name = line.split()
        unpack(ROOT/"ops/fresh"/name, digest, "ucrt64")
    unpack(ROOT/ARCHIVE, DIGEST)
    shutil.copy2(snapshot/"windows.cmake",WORK)
    off = """CLIENT PLATFORM_SERVER PROXY SHADOW SAMPLE FFMPEG SWSCALE MANPAGES AAD WINPR_JSON
        CUPS FUSE SMARTCARD PCSC WEBVIEW KRB5 OPUS X11 WAYLAND ALSA PULSE PKCS11
        SYSTEMD OPENH264 LIBSMB2 GSSAPI ICU SMARTCARD_PCSC WINPR_TOOLS NATIVE_SSPI"""
    run("cmake","-S","freerdp-3.35.0","-B","build","-G","Ninja",
        "-DCMAKE_BUILD_TYPE=Release","-DCMAKE_EXPORT_NO_PACKAGE_REGISTRY=ON",
        "-DCMAKE_PROJECT_INCLUDE="+(WORK/"windows.cmake").as_posix(),
        "-DCMAKE_INSTALL_PREFIX="+SDK.as_posix(),"-DCMAKE_PREFIX_PATH="+TOOLS.as_posix(),
        "-DCMAKE_C_FLAGS=-D__STDC_NO_THREADS__=1","-DUSE_UNWIND=OFF","-DCHANNEL_URBDRC=OFF",
        "-DWITH_JSON_DISABLED=ON","-DWITH_CLIENT_COMMON=ON","-DWITH_CLIENT_CHANNELS=ON",
        "-DWITH_SERVER=ON","-DWITH_SERVER_CHANNELS=ON","-DWITH_OPENSSL=ON","-DBUILD_SHARED_LIBS=ON",
        *["-DWITH_"+item+"=OFF" for item in off.split()],log="configure.log")
    run("cmake","--build","build","-j","8",log="compile.log")
    run("cmake","--install","build",log="install.log")


def main():
    require(sys.platform=="win32" and sys.argv[1:] in ([],["--sdk-ready"]), "Windows build [--sdk-ready]")
    WORK.mkdir(exist_ok=True)
    os.chdir(WORK)
    go = shutil.which("go")
    require(go, "Go 1.25.1 required")
    os.environ.update(TEMP=str(WORK), TMP=str(WORK), APPDATA=str(WORK/"app"),
                      LOCALAPPDATA=str(WORK/"local"), GOPATH=str(WORK/"go"),
                      GOCACHE=str(WORK/"cache"), GOMODCACHE=str(WORK/"mod"),
                      GOENV="off", GOWORK="off", GOTOOLCHAIN="local", GOPROXY="off",
                      GOOS="windows", GOARCH="amd64", CGO_ENABLED="1", CC="gcc",
                      CGO_CFLAGS="-O2 -g -D__STDC_NO_THREADS__=1",
                      PATH=os.pathsep.join([str(SDK/"bin"),str(TOOLS/"bin"),str(Path(go).parent),
                                            os.environ["SystemRoot"]+"\\System32"]))
    require(sp.check_output([go,"env","GOVERSION","GOHOSTARCH"]).split()==[b"go1.25.1",b"amd64"],
            "Expected Go 1.25.1 windows amd64")
    snapshot = Path(tempfile.mkdtemp(prefix="source-",dir=WORK))
    print("Snapshot",snapshot)
    for name in ("peer.c","reference.c","channels.h","windows.cmake","run.py","build.py"):
        shutil.copy2(HERE/name,snapshot)
    shutil.copy2(REPO/"scripts/rdp-ucrt64.sha256",snapshot)
    crate = snapshot/"crates/ashell-rdp"
    crate.mkdir(parents=True)
    for path in (REPO/"crates/ashell-rdp").iterdir():
        if path.suffix in (".go",".c",".h",".mod",".sum"):
            shutil.copy2(path,crate)
    if not sys.argv[1:]:
        sdk(snapshot)
    cache = (WORK/"build/CMakeCache.txt").read_text().splitlines()
    for setting in ("WITH_NATIVE_SSPI:BOOL=OFF","WITH_KRB5:BOOL=OFF","WITH_WINPR_JSON:INTERNAL=OFF",
                    "WITH_SERVER:BOOL=ON","WITH_PLATFORM_SERVER:BOOL=OFF","WITH_SHADOW:BOOL=OFF",
                    "WITH_PROXY:BOOL=OFF","CHANNEL_CLIPRDR_SERVER:BOOL=ON","CHANNEL_RDPDR_SERVER:BOOL=ON"):
        require(setting in cache, "Wrong SDK: "+setting)
    require(sha(WORK/ARCHIVE)==DIGEST and sha(snapshot/"windows.cmake")==sha(WORK/"windows.cmake"),
            "Different FreeRDP archive or CMake settings")
    os.environ["PKG_CONFIG_PATH"]=os.environ["PKG_CONFIG_LIBDIR"]=str(SDK/"lib/pkgconfig")
    BIN.mkdir(exist_ok=True)
    for name in ("libfreerdp3","libfreerdp-client3","libfreerdp-server3","libwinpr3"):
        shutil.copy2(SDK/"bin"/(name+".dll"),BIN)
    for name in ("libssl-4-x64","libcrypto-4-x64","libz-1"):
        shutil.copy2(TOOLS/"bin"/(name+".dll"),BIN)
    for name,lib in (("peer","freerdp-server3"),("reference","freerdp-client3")):
        libs = [lib,"freerdp3","winpr3"]
        require(sp.check_output(["pkg-config","--modversion",*libs]).split()==[b"3.35.0"]*3,"SDK version")
        flags = sp.check_output(["pkg-config","--cflags","--libs",*libs],text=True).split()
        run("gcc","-O2","-D__STDC_NO_THREADS__=1","-DUNICODE","-Werror=incompatible-pointer-types",
            snapshot/(name+".c"),"-o",BIN/(name+".exe"),*flags,"-lws2_32",log=name+"-build.log")
    run(go,"test","-mod=readonly","-count=1","-v","./...",cwd=crate,log="go-tests.log")
    run(go,"build","-mod=readonly","-trimpath","-buildvcs=false","-o",BIN/"ashell-rdp.exe",".",
        cwd=crate,log="go-build.log")
    files = [*snapshot.rglob("*"),*BIN.glob("*.dll"),BIN/"peer.exe",BIN/"reference.exe",
             BIN/"ashell-rdp.exe",TOOLS/"lib/ossl-modules/legacy.dll"]
    manifest = {p.relative_to(WORK).as_posix():sha(p) for p in files if p.is_file()}
    (WORK/"manifest.json").write_text(json.dumps(manifest,indent=2))
    print("Ready", snapshot/"run.py")


if __name__=="__main__":
    main()
