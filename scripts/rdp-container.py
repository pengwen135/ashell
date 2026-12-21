"""Exercise an already loaded local Alpine image and an extracted AShell Web archive."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import posixpath
import re
import secrets
import signal
import subprocess
import sys
import tempfile
import time

ARCHES = {"linux/amd64": "x86_64", "linux/arm64": "aarch64"}
GPU = re.compile(rb"/lib(?:vulkan|EGL|GLX|GL\.|GLES|OpenGL|cuda|X11|wayland-client)", re.I)
SCRATCH = "/var/tmp/ashell-rdp"
STOP_HELPER = """
set -eu
pipe="$TMPDIR/idle-ipc"
mkfifo "$pipe"
exec 3<>"$pipe"
env -i /app/ashell-rdp <&3 3>&- &
child=$!
sleep 1
test "$(cat /proc/$child/comm)" = ashell-rdp
kill -TERM "$child"
rc=0
wait "$child" || rc=$?
test "$rc" = 143 || test "$rc" = 0
exec 3>&-
rm "$pipe"
test ! -e /proc/$child
"""
# Only synthetic records on the container's fresh tmpfs. Keep a non-matching
# owner as a control so wiping the whole temp directory cannot pass this test.
SEED = """
set -eu
umask 077
leases=/data/.ashell/rdp-leases
mkdir -p "$leases"
for owner in 1 2; do
    name=ashell-rdp-$(printf '%024d' "$owner")
    mkdir "$TMPDIR/$name"
    printf '%032d' 1 > "$leases/$name"
    printf '%032d' "$owner" > "$TMPDIR/$name/.owner"
    echo synthetic > "$TMPDIR/$name/payload"
done
exec /app/ashell-server --bind 127.0.0.1:8090 --dist /app/dist
"""
RECOVERED = """
set -eu
leases=/data/.ashell/rdp-leases
old=ashell-rdp-$(printf '%024d' 1)
keep=ashell-rdp-$(printf '%024d' 2)
test ! -e "$leases/$old"
test ! -e "$TMPDIR/$old"
test -f "$leases/$keep"
test -s "$TMPDIR/$keep/payload"
"""
HEADLESS = """
set -eu
test "$(id -u)" = 1000
test "$HOME" = /data
test "$TMPDIR" = /var/tmp/ashell-rdp
test "$(stat -c %u:%a "$TMPDIR")" = 1000:700
test -w "$TMPDIR"
test -s /etc/ssl/certs/ca-certificates.crt
test -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}${LD_LIBRARY_PATH:-}${OPENSSL_MODULES:-}"
test ! -e /dev/dri
test ! -e /dev/nvidiactl
test ! -e /dev/nvidia0
test ! -e /tmp/.X11-unix
test "${ASHELL_RDP_ENABLED:-1}" != 0
test -x /app/ashell-rdp
test -x /app/app-ai
test -x "$1"
test -s /data/.ashell/ashell.db
test -s /data/.ashell/secret.key
test "$(stat -c %a /data/.ashell/secret.key)" = 600
test "$(cat /proc/1/comm)" = ashell-server
for proc in /proc/[0-9]*/comm; do
    if grep -qx ashell-rdp "$proc" 2>/dev/null; then exit 1; fi
done
cat /proc/1/maps
"""


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def verify_http(headers, body, digest):
    statuses = re.findall(rb"(?im)^\s*HTTP/\S+\s+(\d+)", headers)
    types = re.findall(rb"(?im)^\s*content-type:\s*([^;\s]+)", headers)
    require(statuses == [b"200"], "Wasm HTTP status or redirect")
    require([v.lower() for v in types] == [b"application/wasm"], "Wasm MIME")
    require(body.startswith(b"\0asm\x01\0\0\0") and hashlib.sha256(body).hexdigest() == digest,
            "Wasm bytes differ from the verified archive")


def verify_libs(output, expected):
    require(not GPU.search(output), "display or GPU dependency in helper")
    require(b"not found" not in output and b"Error " not in output, "unresolved helper dependency")
    found = set()
    for line in output.decode().splitlines():
        name, sep, path = line.strip().partition(" => ")
        if name in expected or name.startswith(("libfreerdp", "libwinpr", "libssl", "libcrypto", "libz.")):
            require(sep and posixpath.normpath(path.split(" (")[0]) == "/app/rdp-lib/" + name,
                    "helper resolved a non-private library")
            found.add(name)
    require(found == expected and found, "private helper dependency closure")


def test_container(docker, image, target, stage, archive):
    label = "archive" if archive else "image"
    name = "ashell-rdp-" + label + "-" + secrets.token_hex(8)
    options = ["--name", name, "--platform", target, "--pull=never", "--network=none",
               "--log-driver=none", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges",
               "--pids-limit=128"]
    for path in ["/data", SCRATCH, "/tmp"]:
        options += ["--tmpfs", path + ":rw,noexec,nosuid,nodev,size=128m,uid=1000,gid=1000,mode=0700"]
    if archive:
        options += ["--mount", f"type=bind,src={stage},dst=/app,readonly", "--entrypoint=/bin/sh"]
    cid = docker("create", *options, image, *(["-c", SEED] if archive else [])).stdout.decode().strip()
    require(re.fullmatch("[0-9a-f]{64}", cid), "unexpected local container ID")

    def inside(*cmd, **kw):
        return docker("exec", "-i", cid, *cmd, **kw)

    try:
        for attempt in range(1 if archive else 2):
            docker("start", cid)
            deadline = time.monotonic() + 40
            while True:
                health = inside("wget", "-T", "2", "-qO-", "http://127.0.0.1:8090/health", check=False)
                if health.returncode == 0:
                    require(json.loads(health.stdout).get("status") == "ok", "health response")
                    break
                require(time.monotonic() < deadline, "health timeout")
                require(docker("inspect", "-f", "{{.State.Running}}", cid).stdout.strip() == b"true",
                        "server exited before health check")
                time.sleep(0.5)
            cli = "/app/ashell-cli" if archive else "/usr/local/bin/ashell-cli"
            maps = inside("sh", "-c", HEADLESS, "check", cli).stdout
            require(maps and not GPU.search(maps), "display or GPU library loaded by server")
            if archive:
                inside("sh", "-c", RECOVERED)
            wasm = "rdp-wasm/rdp_web_bg.wasm"
            response = inside("wget", "-S", "-T", "8", "-O", "-", "http://127.0.0.1:8090/" + wasm)
            verify_http(response.stderr, response.stdout, digest(stage / "dist" / wasm))
            if not attempt:
                meta = json.loads((stage / "rdp-manifest.json").read_text())
                require(meta["host"] == ARCHES[target] + "-unknown-linux-musl", "wrong helper architecture")
                sums = {"/app/" + k: v for k, v in meta["files"].items()}
                for path in ["ashell-server", "app-ai", "rdp-manifest.json", "dist/rdp-wasm/rdp_web.js"]:
                    sums["/app/" + path] = digest(stage / path)
                sums[cli] = digest(stage / "ashell-cli")
                checks = "".join(f"{sha}  {path}\n" for path, sha in sums.items())
                inside("sha256sum", "-c", "-", data=checks.encode())
                deps = inside("env", "-i", "PATH=/usr/bin:/bin", "ldd", "/app/ashell-rdp")
                verify_libs(deps.stdout + deps.stderr,
                            {k[8:] for k in meta["files"] if k.startswith("rdp-lib/")})
                inside("env", "-i", "/app/ashell-rdp")
                inside("sh", "-c", STOP_HELPER)
                inside("sh", "-c", HEADLESS, "check", cli)
                require(json.loads(inside("wget", "-T", "2", "-qO-",
                                          "http://127.0.0.1:8090/health").stdout).get("status") == "ok",
                        "server unhealthy after idle helper termination")
            docker("stop", "--time=10", cid)
            require(docker("inspect", "-f", "{{.State.ExitCode}}", cid).stdout.strip() == b"0",
                    "server did not exit cleanly on SIGTERM")
            print(f"Verified {target} {label} start {attempt + 1}, headless HTTP, Wasm and shutdown")
    finally:
        docker("rm", "-f", "-v", cid)


def digest(path):
    with path.open("rb") as stream:
        h = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
        return h.hexdigest()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("platform", choices=ARCHES)
    p.add_argument("image")
    p.add_argument("extracted", type=Path)
    args = p.parse_args()
    require(sys.platform == "linux" and platform.machine() == ARCHES[args.platform], "native Linux only")
    require(Path("/var/run/docker.sock").is_socket(), "local Docker socket required")
    require(re.fullmatch(r"ashell-rdp-check:[a-z0-9.-]+", args.image), "expected local smoke image tag")
    stage = args.extracted.resolve(strict=True)
    require((stage / "rdp-manifest.json").is_file() and (stage / "ashell-server").is_file(),
            "extracted AShell Web archive required")
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    with tempfile.TemporaryDirectory() as config:
        def docker(*args, data=b"", check=True):
            result = subprocess.run(["docker", "--host=unix:///var/run/docker.sock", "--config", config, *args],
                                    input=data, capture_output=True, timeout=25,
                                    env={"PATH": os.environ["PATH"], "HOME": config})
            if check and result.returncode:
                operation = args[3] if args[0] == "exec" else args[0]
                if operation == "sh":
                    operation = {HEADLESS: "headless checks", RECOVERED: "lease recovery",
                                 STOP_HELPER: "idle helper cleanup"}.get(args[5], "shell")
                raise RuntimeError(f"local Docker {operation} failed ({result.returncode})")
            return result

        actual = docker("image", "inspect", "--format", "{{.Os}}/{{.Architecture}}", args.image)
        require(actual.stdout.decode().strip() == args.platform, "image platform mismatch")
        for archive in (False, True):
            test_container(docker, args.image, args.platform, stage, archive)


if __name__ == "__main__":
    main()
