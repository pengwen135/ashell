"""Prepare only the local GFX-01 cgo test peer. No SDK build or release staging."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shlex
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
MODULES = ("freerdp-client3", "freerdp3", "winpr3")
LIBS = (*MODULES, "ssl", "crypto", "z")
CASE = "TestUnixSharedPipePeer"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def paths(repo, sdk, work):
    require(sdk.is_absolute() and work.is_absolute() and ".." not in work.parts, "absolute paths required")
    sdk = sdk.resolve(strict=True)
    work = work.parent.resolve(strict=True)/work.name
    for parent in (repo, sdk):
        require(not work.is_relative_to(parent) and not parent.is_relative_to(work), "work overlaps inputs")
    require(sdk.is_dir() and not sdk.is_relative_to(repo) and not repo.is_relative_to(sdk),
            "dedicated external SDK required")
    require(re.fullmatch(r"/[a-zA-Z0-9_./+-]+", str(sdk)), "use a simple SDK prefix without spaces")
    work.mkdir(mode=0o700)
    return sdk, work


def sources(crate):
    rows = {}
    for p in sorted(crate.iterdir()):
        if p.name in ("go.mod", "go.sum") or p.suffix in (".go", ".c", ".h"):
            require(p.is_file() and not p.is_symlink(), "invalid source "+p.name)
            rows[p.name] = sha(p)
    require({"go.mod", "native.go", "bridge.c", "shared_unix.go", "shared_unix_test.go"} <= rows.keys(),
            "missing Unix peer sources")
    return rows


def environment(work, sdk, mac, path):
    require(all(Path(p).is_absolute() for p in path.split(":")), "absolute tool PATH entries required")
    link = "-L"+str(sdk/"lib")
    link += " -Wl,-headerpad_max_install_names" if mac else " -Wl,-rpath-link,"+str(sdk/"lib")
    return dict(PATH=path, HOME=str(work), TMPDIR=str(work), LC_ALL="C", GOENV="off",
                GOWORK="off", GOTOOLCHAIN="local", GOPROXY="off", GOSUMDB="off", GOVCS="*:off",
                GOTELEMETRY="off", GOMAXPROCS="2", GOPATH=str(work/"go"), GOCACHE=str(work/"cache"),
                GOMODCACHE=str(work/"modules"), CGO_ENABLED="1", CGO_LDFLAGS=link,
                PKG_CONFIG_LIBDIR=str(sdk/"lib/pkgconfig"), PKG_CONFIG_PATH="")


def sdk_file(sdk, path):
    # Installed SONAME symlinks are normal, but their targets must stay in the SDK.
    real = path.resolve(strict=True)
    require(real.is_relative_to(sdk) and real.is_file(), "foreign SDK input "+path.name)
    return real


def sdk_inputs(sdk, mac, api, output):
    lib = sdk/"lib"
    pc = lib/"pkgconfig"
    require(lib.resolve(strict=True) == lib and pc.resolve(strict=True) == pc, "SDK library layout")
    rows = {}
    for module in MODULES:
        path = pc/(module+".pc")
        rows[str(path.relative_to(sdk))] = sha(sdk_file(sdk, path))
        require(output("pkg-config", "--modversion", module) == "3.35.0", "SDK version "+module)
        for key, expected in (("pcfiledir", pc), ("libdir", lib)):
            require(Path(output("pkg-config", "--variable="+key, module)).resolve(strict=True) == expected,
                    "foreign pkg-config "+key+" for "+module)
    flags = shlex.split(output("pkg-config", "--cflags", "--libs", *MODULES))
    require({"-l"+m for m in MODULES} <= set(flags), "missing FreeRDP link flags")
    require(any(f.startswith("-I") for f in flags), "missing SDK include path")
    for flag in flags:
        if flag.startswith(("-I", "-L")):
            folder = Path(flag[2:])
            require(folder.is_absolute() and folder.resolve(strict=True).is_relative_to(sdk),
                    "foreign SDK search path "+flag)
        else:
            require(flag.startswith(("-l", "-D", "-pthread")) and "/" not in flag,
                    "unexpected SDK flag "+flag)
    for header in ("include/freerdp3/freerdp/freerdp.h", "include/winpr3/winpr/path.h"):
        rows[header] = sha(sdk_file(sdk, sdk/header))
    suffix = ".dylib" if mac else ".so"
    for stem in LIBS:
        name = "lib"+stem+suffix
        real = sdk_file(lib, lib/name)
        api["machine"](real)
        rows["lib/"+name] = sha(real)
    for path in lib.glob("lib*"):
        if path.is_symlink() and (".so" in path.name or path.name.endswith(".dylib")):
            sdk_file(lib, path)
    return rows


def layout(binary, sdk, build, api, inputs):
    mac = build["MAC"]
    api["machine"](binary)
    build["unix_runtime"](binary, sdk)
    libs = binary.parent/"rdp-lib"
    if mac:
        libs = libs.rename(binary.parent.parent/"Frameworks")
    else:
        build["run"]("patchelf", "--set-rpath", "$ORIGIN/rdp-lib", binary)
    originals = {}
    for item in [*sorted(libs.iterdir()), binary]:
        require(item.is_file() and not item.is_symlink(), "unexpected stage entry")
        api["machine"](item)
        if item != binary:
            source = sdk_file(sdk/"lib", sdk/"lib"/item.name)
            api["machine"](source)
            originals["lib/"+item.name] = sha(source)
        if mac:
            build["run"]("codesign", "--verify", "--strict", item)
        else:
            expected = "$ORIGIN/rdp-lib" if item == binary else "$ORIGIN"
            require(build["output"]("patchelf", "--print-rpath", item) == expected, "private rpath")
            deps = build["output"]("patchelf", "--print-needed", item).splitlines()
            require(all("/" not in dep for dep in deps), "non-relocatable dependency")
    suffix = ".dylib" if mac else ".so"
    for stem in LIBS:
        prefix = "lib/lib"+stem+"."
        matches = [value for name, value in originals.items() if name.startswith(prefix)]
        require(matches == [inputs["lib/lib"+stem+suffix]], "SDK runtime mismatch "+stem)
    api["unix_closure"](binary)
    return libs, originals


def check_peer(binary):
    listed = subprocess.check_output([binary, "-test.list=^"+CASE+"$"], cwd=binary.parent,
                                     env={}, stdin=subprocess.DEVNULL, text=True, timeout=20)
    require(listed.splitlines() == [CASE], "missing or ambiguous cgo test peer")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", required=True, type=Path)
    parser.add_argument("--work", required=True, type=Path)
    args = parser.parse_args()
    require(sys.platform in ("darwin", "linux"), "native Linux or macOS required")
    sdk, work = paths(ROOT, args.sdk, args.work)
    mac = sys.platform == "darwin"
    # CLI child process only. The reused packaging functions inherit this allowlist.
    env = environment(work, sdk, mac, os.environ["PATH"])
    os.environ.clear()
    os.environ.update(env)
    build = runpy.run_path(str(ROOT/"scripts/rdp-build.py"))
    api = runpy.run_path(str(ROOT/"scripts/rdp-stage.py"))
    output = build["output"]
    arch = build["ARCH"]
    require(arch in ("x86_64", "aarch64") and arch == api["ARCH"], "native x64/ARM64 required")
    if mac and arch == "x86_64":
        require(output("/usr/sbin/sysctl", "-in", "sysctl.proc_translated") in ("", "0"),
                "use native arm64 tools outside Rosetta")
    host = "amd64" if arch == "x86_64" else "arm64"
    require(output("go", "env", "GOHOSTOS", "GOHOSTARCH").splitlines() == [sys.platform, host],
            "Go host mismatch")
    version = output("go", "env", "GOVERSION")
    require(re.fullmatch(r"go1\.[0-9]+(?:\.[0-9]+)?", version) and int(version.split(".")[1]) >= 25,
            "local Go 1.25+ required")
    inputs = sdk_inputs(sdk, mac, api, output)
    crate = ROOT/"crates/ashell-rdp"
    require(crate.resolve(strict=True) == crate, "linked Go source directory")
    source = sources(crate)
    copy = work/"src"
    copy.mkdir()
    for name in source:
        shutil.copyfile(crate/name, copy/name)
    require(sources(copy) == source, "Go snapshot changed")
    folder = work/("MacOS" if mac else "bin")
    folder.mkdir()
    binary = folder/"rdp-peer.test"
    build["run"]("go", "test", "-c", "-p=2", "-mod=readonly", "-buildvcs=false", "-trimpath",
                 "-o", binary, ".", cwd=copy)
    libs, origins = layout(binary, sdk, build, api, inputs)
    check_peer(binary)
    require(source == sources(crate) == sources(copy), "source drift")
    require(inputs == sdk_inputs(sdk, mac, api, output), "SDK drift")
    files = {str(p.relative_to(work)): sha(p) for p in [binary, *libs.iterdir()]}
    record = dict(host=build["HOST"], go=version, freerdp="3.35.0", source=source,
                  sdk=str(sdk), inputs=inputs, runtime_sources=origins, files=files)
    manifest = work/"peer.json"
    with manifest.open("x", encoding="utf8") as out:
        json.dump(record, out, sort_keys=True, indent=2)
    print("peer.json SHA-256", sha(manifest))
    print("ASHELL_RDP_TEST_PEER="+shlex.quote(str(binary)))


if __name__ == "__main__":
    main()
