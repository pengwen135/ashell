"""One Windows x64 package round trip and one pre-auth certificate rejection."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import queue
import runpy
import secrets
import shutil
import ssl
import struct
import subprocess as sp
import sys
import tempfile
import threading
import winreg
import zipfile


BASE = Path("D:/tools/ashell-rdp-build")
LOOP = BASE / "loopback"
ROOT = Path(__file__).resolve().parents[2]
TOOLS = ROOT / "sdkwork/ucrt64"
APP = ROOT / "unpacked"
SERVER = ROOT / "server"
HOST = "127.0.0.1"


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def tree(folder):
    return {p.relative_to(folder).as_posix(): sha(p) for p in sorted(folder.rglob("*"))
            if p.is_file()}


def snapshot(sdk_work, reference_stage):
    check((sdk_work / "sdk/ashell-freerdp-sdk.json").is_file(),
          "use --sdk-work and --reference-stage from a fresh patched Windows x64 helper build")
    reference = reference_stage / "rdp-manifest.json"
    check(reference.is_file(), "missing reference stage manifest")
    parent = BASE / "ops-packaged"
    parent.mkdir(exist_ok=True)
    work = Path(tempfile.mkdtemp(dir=parent, prefix="run-"))
    print("Isolated run", work, flush=True)
    tmp = work / "tmp"
    tmp.mkdir()
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR")}
    env.update({k: str(tmp) for k in ("TEMP", "TMP", "USERPROFILE", "HOME", "APPDATA", "LOCALAPPDATA")})
    env.update(PATH=r"D:\tools\go1.25.1\go\bin;" + env["SystemRoot"] + r"\System32",
               GOENV="off", GOWORK="off", GOTOOLCHAIN="local", GOPROXY="off", GOTELEMETRY="off",
               GOCACHE=str(work / "go-cache"), GOPATH=str(work / "go"), GOMODCACHE=str(work / "mod"),
               PYTHONUTF8="1", PYTHONDONTWRITEBYTECODE="1")
    crate = Path("crates/ashell-rdp")
    shutil.copytree(ROOT / crate, work / crate)
    sources = tree(work / crate)
    (work / "sources.json").write_text(json.dumps(sources, indent=2))
    shutil.copyfile(reference, work / "rdp-reference-manifest.json")
    (work / "scripts/rdp-loopback").mkdir(parents=True)
    for name in ("rdp-build.py", "rdp-stage.py", "rdp-runtime.py", "rdp-ucrt64.sha256",
                 "rdp-freerdp-3.35.0-win-x64.patch",
                 "rdp-loopback/peer.c", "rdp-loopback/channels.h", "rdp-loopback/run.py",
                 "rdp-loopback/packaged.py"):
        shutil.copyfile(ROOT / "scripts" / name, work / "scripts" / name)
    for name in ("sdk", "ucrt64"):
        shutil.copytree(sdk_work / name, work / "sdkwork" / name)
    with (work / "build.log").open("wb") as log:
        sp.run([sys.executable, "-B", "scripts/rdp-build.py", "helper", "--work", "sdkwork",
                "--stage", "stage", "--reuse-sdk"], cwd=work, env=env, check=True,
               stdout=log, stderr=sp.STDOUT)
    check(tree(ROOT / crate) == sources == tree(work / crate), "helper source changed")
    sp.run([sys.executable, "-B", "scripts/rdp-loopback/packaged.py"], cwd=work, env=env, check=True)


def package():
    stage = ROOT / "stage"
    archive = ROOT / "ashell-rdp-windows-x64.zip"
    baseline = json.loads((ROOT / "rdp-reference-manifest.json").read_text())
    actual = json.loads((stage / "rdp-manifest.json").read_text())
    for field in ("go", "freerdp", "host", "openssl"):
        check(actual[field] == baseline[field], "different release SDK")
    check(actual["host"] == "x86_64-pc-windows-msvc" and actual["freerdp"] == "3.35.0",
          "unexpected platform")
    files = tree(stage)
    check(set(files) == set(baseline["files"]) | {"rdp-manifest.json"}, "package contents")
    for name, digest in baseline["files"].items():
        check(actual["files"][name] == files[name], "manifest mismatch")
        if name != "ashell-rdp.exe":
            check(files[name] == digest, "release dependency changed")
    with zipfile.ZipFile(archive, "x", zipfile.ZIP_DEFLATED) as z:
        for name in files:
            z.write(stage / name, name)
    APP.mkdir()
    with zipfile.ZipFile(archive) as z:
        check(z.namelist() == list(files) and z.testzip() is None, "zip contents")
        z.extractall(APP)
    check(tree(APP) == files, "extracted files")
    sp.run([sys.executable, "-B", ROOT / "scripts/rdp-runtime.py", APP,
            "--sdk", ROOT / "sdkwork/sdk", "--deps", TOOLS], check=True,
           env=dict(os.environ, CC="gcc", PATH=str(TOOLS / "bin") + ";" + os.environ["PATH"]))
    print("Verified ZIP", sha(archive), "helper", files["ashell-rdp.exe"], flush=True)
    return files


def prepare_server():
    # Only the server uses the internal-SSPI SDK. Never run the loopback helper.
    try:
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\FreeRDP\Server",
                            0, winreg.KEY_READ | winreg.KEY_WOW64_64KEY) as key:
            winreg.QueryValueEx(key, "SspiModule")
            raise RuntimeError("custom server SSPI module")
    except FileNotFoundError:
        pass
    flags = (LOOP / "build/CMakeCache.txt").read_text().splitlines()
    check({"WITH_NATIVE_SSPI:BOOL=OFF", "WITH_KRB5:BOOL=OFF"} <= set(flags), "peer config")
    manifest = json.loads((LOOP / "manifest.json").read_text())
    SERVER.mkdir()
    for name, digest in manifest.items():
        if (name.startswith("bin/") and name.endswith(".dll")) or name.endswith("/legacy.dll"):
            dest = SERVER / ("ossl-modules/legacy.dll" if name.endswith("/legacy.dll")
                             else Path(name).name)
            dest.parent.mkdir(exist_ok=True)
            shutil.copyfile(LOOP / name, dest)
            check(sha(dest) == digest, "peer runtime changed")
    check(sha(SERVER / "libwinpr3.dll") != sha(APP / "libwinpr3.dll"), "mixed SDKs")
    here = Path(__file__).parent
    for name in ("run.py", "channels.h", "peer.c"):
        check([digest for path, digest in manifest.items() if path.endswith("/" + name)]
              == [sha(here / name)], "peer source mismatch")
    # The original fixture saves a verifier and key. For pre-auth only, use
    # an empty account database and read the ephemeral key from stdin.
    source = (here / "peer.c").read_text()
    source = source[:source.index("static BOOL account(void)")] + source[source.index("int main(void)"):]
    source = source.replace("CHECK(account());", """
    FILE* empty = fopen("fixture.sam", "wbx");
    CHECK(empty && fclose(empty) == 0);
    char pem[8192] = {0};
    size_t nkey = fread(pem, 1, sizeof(pem)-1, stdin);
    CHECK(nkey && feof(stdin) && nkey < sizeof(pem)-1);
    """).replace('freerdp_key_new_from_file_enc("key.pem", NULL)', 'freerdp_key_new_from_pem(pem)')
    source = source.replace("CHECK(k && cert);", "SecureZeroMemory(pem, sizeof(pem)); CHECK(k && cert);")
    check("key.pem" not in source and "account()" not in source and
          "freerdp_key_new_from_pem(pem)" in source, "peer key input")
    (SERVER / "peer.c").write_text(source)
    shutil.copyfile(here / "channels.h", SERVER / "channels.h")
    sdk = ROOT / "peer-sdk"
    for name in ("include", "lib"):
        shutil.copytree(LOOP / "sdk" / name, sdk / name)
    pc = str(sdk / "lib/pkgconfig")
    env = dict(os.environ, PKG_CONFIG_PATH=pc, PKG_CONFIG_LIBDIR=pc,
               PATH=str(TOOLS / "bin") + ";" + os.environ["PATH"])
    libs = ["freerdp-server3", "freerdp3", "winpr3"]
    pkg = TOOLS / "bin/pkg-config.exe"
    check(sp.check_output([pkg, "--modversion", *libs], env=env).split() == [b"3.35.0"]*3,
          "peer SDK version")
    args = sp.check_output([pkg, "--cflags", "--libs", *libs], env=env, text=True).split()
    sp.run([TOOLS / "bin/gcc.exe", "-O2", "-D__STDC_NO_THREADS__=1", "-DUNICODE",
            "-Werror=incompatible-pointer-types", "peer.c", "-o", "peer.exe", *args, "-lws2_32"],
           cwd=SERVER, env=env, check=True)
    return runpy.run_path(str(here / "run.py"))["receive"]


def certificate(folder, env):
    # Only the public certificate goes to the disposable peer directory.
    conf = folder / "empty.cnf"
    conf.touch(exist_ok=False)

    def openssl(*args):
        return sp.check_output([TOOLS / "bin/openssl.exe", *args], stdin=sp.DEVNULL,
                               env=dict(env, OPENSSL_CONF=str(conf)), cwd=folder,
                               stderr=sp.DEVNULL, timeout=15)

    # With empty config and no keyout, req sends the new key to stdout.
    key = openssl("req", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1",
                   "-subj", "/CN=AShell-Loopback", "-addext", "subjectAltName=IP:" + HOST,
                   "-addext", "extendedKeyUsage=serverAuth", "-addext", "basicConstraints=CA:FALSE",
                   "-out", "cert.pem")
    check(key.startswith(b"-----BEGIN PRIVATE KEY-----"), "key pipe")
    cert = (folder / "cert.pem").read_bytes()
    check(cert.startswith(b"-----BEGIN CERTIFICATE-----") and b"PRIVATE" not in cert, "public PEM")
    openssl("verify", "-check_ss_sig", "-verify_ip", HOST, "-purpose", "sslserver",
            "-trusted", "cert.pem", "cert.pem")
    dates = openssl("x509", "-in", "cert.pem", "-noout", "-dateopt", "iso_8601", "-dates")
    start, end = [datetime.fromisoformat(line.split("=", 1)[1]) for line in dates.decode().splitlines()]
    check(start <= datetime.now(timezone.utc) < end, "certificate lifetime")
    pin = hashlib.sha256(ssl.PEM_cert_to_DER_cert(cert.decode())).hexdigest().upper()
    return key, pin, start, end


def reject(folder, receive, children):
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR")}
    env.update(TEMP=str(folder), TMP=str(folder))
    home = folder / "peer"
    for sub in ("Roaming", "Local"):
        (home / "AppData" / sub).mkdir(parents=True)
    key, pin, start, end = certificate(home, env)

    def launch(exe, cwd, **options):
        p = sp.Popen([exe], env=dict(env, OPENSSL_MODULES=str(exe.parent / "ossl-modules"),
                                     **options), cwd=cwd, stdin=sp.PIPE, stdout=sp.PIPE,
                     stderr=sp.DEVNULL, creationflags=sp.CREATE_NO_WINDOW)
        children.append(p)
        return p

    peer = launch(SERVER / "peer.exe", home, HOME=str(home), USERPROFILE=str(home),
                  APPDATA=str(home / "AppData/Roaming"), LOCALAPPDATA=str(home / "AppData/Local"))
    lines = queue.Queue()

    def read_peer():
        for line in peer.stdout:
            lines.put(line.strip())
        lines.put(None)

    threading.Thread(target=read_peer, daemon=True).start()
    peer.stdin.write(key)
    peer.stdin.close()
    del key
    line = lines.get(timeout=10)
    check(line and line.startswith(b"PORT ") and line[5:].isdigit(), "server start")
    port = int(line[5:])
    check(0 < port <= 65535 and (home / "fixture.sam").stat().st_size == 0, "peer fixture")
    scratch = folder / "scratch"
    scratch.mkdir()
    helper = launch(APP / "ashell-rdp.exe", APP, ASHELL_RDP_SCRATCH=str(scratch))
    events = queue.Queue()
    threading.Thread(target=receive, args=(helper.stdout, events), daemon=True).start()

    def send(kind, **payload):
        body = json.dumps(dict(type=kind, payload=payload)).encode()
        helper.stdin.write(struct.pack("<IB", len(body)+1, 1) + body)
        helper.stdin.flush()

    def expect(kind):
        event, payload = events.get(timeout=15)
        check(event == kind, "expected " + kind)
        return payload

    send("connect", host=HOST, port=port, username="test" + secrets.token_hex(6),
         domain="LOOP", password=secrets.token_hex(32), width=256, height=240,
         textClipboard=True, textToRemote=True, textFromRemote=True, fileClipboard=False)
    data = expect("certificate")
    check(data["host"] == HOST and data["port"] == port and data["changed"] is False and
          data["fingerprint"] == pin and data["issuer"] == data["subject"] == "CN=AShell-Loopback"
          and data["validFrom"] == start.strftime("%Y-%m-%dT%H:%M:%SZ")
          and data["validTo"] == end.strftime("%Y-%m-%dT%H:%M:%SZ")
          and data["pinEligible"] is True, "certificate mismatch")
    homes = list(scratch.glob("ashell-freerdp-*"))
    check(len(homes) == 1, "scratch count")
    for sub in ("", "AppData", "AppData/Local", "AppData/Roaming", "AppData/Roaming/FreeRDP",
                "AppData/Roaming/FreeRDP/licenses"):
        path = homes[0] / sub
        check(path.is_dir() and not path.is_symlink() and not path.is_junction(), "scratch layout")
    print("Verified loopback certificate and private profile", flush=True)
    send("certificateDecision", accept=False, remember=False)
    check(expect("error")["code"] == "RDP_CERTIFICATE_REJECTED", "reject status")
    expect("closed")
    expect("eof")
    check(lines.get(timeout=5) == b"EXIT" and lines.get(timeout=5) is None, "peer events")
    check(helper.wait(timeout=5) == 1 and peer.wait(timeout=5) == 0, "exit codes")
    check(not any(scratch.iterdir()) and (home / "fixture.sam").stat().st_size == 0, "scratch leak")
    print("RDP_CERTIFICATE_REJECTED, closed, EOF, peer EXIT, exits 1/0, scratch removed")


def once(receive, files):
    check(tree(APP) == files, "package changed")
    (ROOT / "attempted").touch(exist_ok=False)
    children = []
    with tempfile.TemporaryDirectory(dir=ROOT / "tmp") as tmp:
        try:
            reject(Path(tmp), receive, children)
        finally:
            for child in reversed(children):
                if child.poll() is None:
                    child.kill()
                child.wait()
                child.stdin.close()
                child.stdout.close()
    check(not Path(tmp).exists() and tree(APP) == files, "cleanup or package mutation")
    print("PASS pre-auth only, both children reaped, package unchanged")


if __name__ == "__main__":
    check(sys.platform == "win32" and not os.environ.get("CI"), "local Windows only")
    if not ROOT.is_relative_to((BASE / "ops-packaged").resolve()):
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--sdk-work", type=Path, default=BASE / "ops-runtime/sdkwork")
        parser.add_argument("--reference-stage", type=Path, default=BASE / "ops-runtime/final")
        args = parser.parse_args()
        snapshot(args.sdk_work.resolve(), args.reference_stage.resolve())
        sys.exit(0)
    check(not sys.argv[1:], "snapshot child takes no arguments")
    files = package()
    reader = prepare_server()
    try:
        once(reader, files)
    except Exception as error:
        # Never print payloads, peer output, private keys or credentials.
        sys.exit(str(error) if type(error) is RuntimeError else type(error).__name__)
