"""RDP release builds and local Windows ARM64 cross-checks. Run from the checkout with a private --work directory."""
import argparse
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
WIN = sys.platform == "win32"
MAC = sys.platform == "darwin"
# Do not let host-tool PATH changes select a different TLS client or MSYS tar.
CURL = Path(os.environ["SystemRoot"]) / "System32/curl.exe" if WIN else "curl"
TAR = Path(os.environ["SystemRoot"]) / "System32/tar.exe" if WIN else "tar"
# Python may itself run under Windows x64 emulation.
native = platform.machine()
if WIN:
    import ctypes
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    if hasattr(kernel, "IsWow64Process2"):
        process, system = ctypes.c_ushort(), ctypes.c_ushort()
        if not kernel.IsWow64Process2(ctypes.c_void_p(-1), ctypes.byref(process), ctypes.byref(system)):
            raise ctypes.WinError(ctypes.get_last_error())
        native = {0xAA64: "arm64", 0x8664: "amd64"}.get(system.value, native)
ARCH = {"amd64": "x86_64", "arm64": "aarch64"}.get(native.lower(), native)
LINUX = "-unknown-linux-musl" if Path("/etc/alpine-release").exists() else "-unknown-linux-gnu"
HOST = ARCH + ("-pc-windows-msvc" if WIN else "-apple-darwin" if MAC else LINUX)
EXE = ".exe" if WIN else ""
CLI = "0.2.130"
CLI_HASH = {
    "x86_64-pc-windows-msvc": "844d23f1b56097549b936dd2e0d561fadebc1e8c9e985d5068b6b919654104ad",
    "x86_64-unknown-linux-gnu": "9687f3bb551b9f66f37ed32a40d7913a00f7962db653054e56857bc306c3227f",
    "aarch64-unknown-linux-gnu": "99ffc93ce80081b91632e2b539b782821a8f3439ab0fddc645287462b2f55d3d",
    "x86_64-apple-darwin": "eb209c115b7cb95832423c1aa3f4d06d6c53f63ef74fc4b6fb79ef0b2eea5f10",
    "aarch64-apple-darwin": "b90ddb9357f584b1af897d58ad77e4cce2b48fc17e2a967bc249a87f72809444",
}
FREERDP = "https://github.com/FreeRDP/FreeRDP/releases/download/3.35.0/freerdp-3.35.0.tar.gz"
FREERDP_HASH = "573106e98d0a5cc74d7321ac0966bc0a73a5e02f2c0acca72a2de30fbe39acb8"
GFX_PATCH = ROOT / "scripts/rdp-freerdp-3.35.0-win-x64.patch"
GFX_PATCH_SHA = "3711c87bd2c35196732592eb7b90b10071757fde6275d8fa129086d083534b99"
GFX_LICENSE = "share/ashell/FreeRDP-WinPR.txt"
OPENSSL = "https://github.com/openssl/openssl/releases/download/openssl-3.5.6/openssl-3.5.6.tar.gz"
OPENSSL_HASH = "deae7c80cba99c4b4f940ecadb3c3338b13cb77418409238e57d7f31f2a3b736"
ZLIB = "https://github.com/madler/zlib/releases/download/v1.3.2/zlib-1.3.2.tar.gz"
ZLIB_HASH = "bb329a0a2cd0274d05519d61c667c062e06990d72e125ee2dfa8de64f0119d16"
JOBS = str(min(8, os.cpu_count() or 2))


def run(*cmd, cwd=ROOT):
    subprocess.run(cmd, cwd=cwd, check=True)


def output(*cmd):
    return subprocess.check_output(cmd, text=True).strip()


def digest(path):
    with path.open("rb") as src:
        h = hashlib.sha256()
        for chunk in iter(lambda: src.read(1024 * 1024), b""):
            h.update(chunk)
        return h.hexdigest()


def fetch(work, url, sha):
    archive = work / url.rsplit("/", 1)[1]
    if not archive.exists():
        run(CURL, "--proto", "=https", "--proto-redir", "=https", "-fsSL",
            "--retry", "3", "-o", archive, url)
    if digest(archive) != sha:
        raise SystemExit(f"SHA256 mismatch: {archive}")
    return archive


def extract(work, url, sha):
    archive = fetch(work, url, sha)
    folder = work / archive.name.removesuffix(".tar.gz")
    run(TAR, "-xf", archive, "-C", work)
    return folder


ARM_TARGET = "aarch64-pc-windows-msvc"
LLVM = "llvm-mingw-20261215-ucrt-x86_64"
LLVM_HASH = "3a8a99a53ba23f48e8f9c41214e3170a97aeb1b0b7d9dd2eb4e2c514669a2797"


def wasm(work):
    # Windows 11 ARM can run the pinned x64 host CLI. Output is wasm32.
    cli_host = "x86_64-pc-windows-msvc" if HOST == ARM_TARGET else HOST
    if output("rustc", "-V").split()[1] != "1.100.1":
        raise SystemExit("RDP Wasm requires Rust 1.100.1")
    name = "wasm-bindgen-" + CLI + "-" + cli_host.replace("-gnu", "-musl")
    url = f"https://github.com/wasm-bindgen/wasm-bindgen/releases/download/{CLI}/{name}.tar.gz"
    binary = extract(work, url, CLI_HASH[cli_host.replace("-linux-musl", "-linux-gnu")]) / ("wasm-bindgen" + EXE)
    if output(binary, "--version") != "wasm-bindgen " + CLI:
        raise SystemExit("wasm-bindgen CLI mismatch")
    os.environ["WASM_BINDGEN"] = str(binary)
    manifest = ROOT / "crates/rdp-web/Cargo.toml"
    lock = manifest.with_name("Cargo.lock")
    before = digest(lock)
    # A copied snapshot can have older mtimes than an unrelated cached build.
    key = hashlib.sha256(before.encode())
    for file in [manifest, *sorted((manifest.parent / "src").rglob("*"))]:
        if file.is_file():
            key.update(file.relative_to(manifest.parent).as_posix().encode())
            key.update(bytes.fromhex(digest(file)))
    os.environ["CARGO_TARGET_DIR"] = str(work / "wasm-target" / key.hexdigest()[:20])
    # Offline resolution also needs metadata for target-specific dependencies such as ash.
    run("cargo", "fetch", "--locked", "--manifest-path", manifest)
    os.environ["CARGO"] = shutil.which("cargo")
    os.environ["CARGO_NET_OFFLINE"] = "true"
    run("node", "scripts/build-rdp-web.mjs")
    if digest(lock) != before:
        raise SystemExit("Wasm lockfile was modified")
    dist = ROOT / "public/rdp-wasm"
    files = ["rdp_web.js", "rdp_web_bg.wasm"]
    (dist / "SHA256SUMS").write_text("".join(f"{digest(dist / n)}  {n}\n" for n in files), encoding="ascii", newline="\n")


def windows_tools(work, arm, reuse):
    packages = (ROOT / "scripts/rdp-ucrt64.sha256").read_text().splitlines()

    def download(line):
        sha, name = line.split()
        return fetch(work, "https://repo.msys2.org/mingw/ucrt64/" + name, sha)

    if arm:
        # Keep UCRT64 host utilities, exclude the x64 GCC compiler and sysroot.
        packages = [line for line in packages if not any(
            "ucrt-x86_64-" + pkg + "-" in line for pkg in
            ("gcc", "headers", "crt", "binutils", "winpthreads", "windows-default-manifest"))]
    if not reuse:
        with concurrent.futures.ThreadPoolExecutor(6) as pool:
            for archive in pool.map(download, packages):
                run(TAR, "-xf", archive, "-C", work, "ucrt64")
    tools = work / "ucrt64"
    os.environ["PATH"] = str(tools / "bin") + os.pathsep + os.environ["PATH"]
    os.environ["CC"], os.environ["CXX"] = "gcc", "g++"
    os.environ["CGO_CFLAGS"] = "-O2 -g -D__STDC_NO_THREADS__=1"
    os.environ["PKG_CONFIG"] = str(tools / "bin/pkg-config.exe")
    if not arm:
        return tools
    if not reuse:
        url = f"https://github.com/mstorsjo/llvm-mingw/releases/download/20261215/{LLVM}.zip"
        run(TAR, "-xf", fetch(work, url, LLVM_HASH), "-C", work)
        for line in (ROOT / "scripts/rdp-clangarm64.sha256").read_text().splitlines():
            sha, name = line.split()
            archive = fetch(work, "https://repo.msys2.org/mingw/clangarm64/" + name, sha)
            run(TAR, "-xf", archive, "-C", work, "clangarm64")
    os.environ["PATH"] = str(work / LLVM / "bin") + os.pathsep + os.environ["PATH"]
    os.environ.update(CC="aarch64-w64-mingw32-clang", CXX="aarch64-w64-mingw32-clang++")
    return work / "clangarm64"


def unix_deps(work, sdk, licenses):
    ssl = extract(work, OPENSSL, OPENSSL_HASH)
    zlib = extract(work, ZLIB, ZLIB_HASH)
    run("perl", "Configure", "shared", "no-tests", "no-module", "--libdir=lib",
        f"--prefix={sdk}", "--openssldir=/etc/ssl", cwd=ssl)
    run("make", "-j", JOBS, "build_sw", cwd=ssl)
    run("make", "install_sw", cwd=ssl)
    run("./configure", f"--prefix={sdk}", cwd=zlib)
    run("make", "-j", JOBS, cwd=zlib)
    run("make", "install", cwd=zlib)
    shutil.copy2(ssl / "LICENSE.txt", licenses / "OpenSSL.txt")
    shutil.copy2(zlib / "LICENSE", licenses / "zlib.txt")
    return sdk


def check_windows_audio_sdk(sdk):
    # --reuse-sdk may have no CMakeCache. Check the installed headers,
    # import library and client DLL, including the two channel entry points.
    config = (sdk / "include/freerdp3/freerdp/config.h").read_text()
    client = (sdk / "bin/libfreerdp-client3.dll").read_bytes()
    imports = (sdk / "lib/libfreerdp-client3.dll.a").read_bytes()
    # Internal C symbol names can disappear when ARM64 binaries are stripped.
    symbols = (b"rdpsnd\0", b"VirtualChannelEntryEx\0", b"DVCPluginEntry\0", b"freerdp_rdpsnd_get_context")
    if ("#define CHANNEL_RDPSND_CLIENT" not in config
            or not all(name in client for name in symbols)
            or b"freerdp_rdpsnd_get_context" not in imports):
        raise SystemExit("Windows SDK lacks RDPSND client support. Rebuild without --reuse-sdk.")


def windows_graphics_stamp(sdk):
    headers = sdk / "include/freerdp3/freerdp"
    files = [headers / "config.h", headers / "gdi/gfx.h", sdk / GFX_LICENSE]
    for lib in ("libfreerdp3", "libfreerdp-client3", "libwinpr3"):
        files.extend((sdk / f"bin/{lib}.dll", sdk / f"lib/{lib}.dll.a"))
    return {"source": FREERDP_HASH, "patch": GFX_PATCH_SHA,
            "files": {p.relative_to(sdk).as_posix(): digest(p) for p in files}}


def check_windows_graphics_sdk(sdk, reuse):
    headers = sdk / "include/freerdp3/freerdp"
    config = set((headers / "config.h").read_text().splitlines())
    required = ("WITH_CHANNELS", "CHANNEL_DRDYNVC_CLIENT", "CHANNEL_RDPGFX", "CHANNEL_RDPGFX_CLIENT",
                "WITH_MEDIA_FOUNDATION", "WITH_GFX_H264")
    gfx = headers / "gdi/gfx.h"
    features = {"#define ASHELL_GFX_V1 1", "#define ASHELL_GFX_RECOVERY_V1 1",
                "#define ASHELL_GFX_DAMAGE_V1 1"}
    core_imports = (sdk / "lib/libfreerdp3.dll.a").read_bytes()
    if (not all(f"#define {name}" in config for name in required)
            or not (headers / "client/rdpgfx.h").is_file()
            or not features.issubset(gfx.read_text().splitlines())
            or b"rdpgfx_stats_decoder_backend" not in (sdk / "lib/libfreerdp-client3.dll.a").read_bytes()
            or not all(symbol in core_imports for symbol in
                       (b"gdi_graphics_pipeline_init", b"ashell_gfx_probe",
                        b"ashell_gfx_recovered", b"ashell_gfx_damage_generation"))):
        raise SystemExit("Windows x64 SDK needs the RDPGFX client and patched AVC decoder. "
                         "Rebuild without --reuse-sdk.")
    receipt = sdk / "ashell-freerdp-sdk.json"
    expected = windows_graphics_stamp(sdk)
    if reuse:
        if not receipt.is_file() or json.loads(receipt.read_text()) != expected:
            raise SystemExit("Windows x64 SDK source or DLLs changed. Rebuild without --reuse-sdk.")
    else:
        receipt.write_text(json.dumps(expected, indent=2), encoding="utf-8")
    return expected


def windows_graphics_source(work, scratch, patch):
    archive = fetch(work, FREERDP, FREERDP_HASH)
    run(TAR, "-xf", archive, "-C", scratch)
    src = scratch / "freerdp-3.35.0"
    env = dict(os.environ, GIT_CEILING_DIRECTORIES=str(scratch))
    subprocess.run(["git", "apply", "--no-index", "--whitespace=nowarn", "-"],
                   cwd=src, env=env, input=patch, check=True)
    return src


def build_sdk(work, sdk, licenses, reuse, arm):
    graphics = WIN and not arm
    if graphics:
        patch = GFX_PATCH.read_bytes().replace(b"\r\n", b"\n")
        if hashlib.sha256(patch).hexdigest() != GFX_PATCH_SHA:
            raise SystemExit("FreeRDP Windows x64 patch SHA-256 mismatch")
    if WIN:
        deps = windows_tools(work, arm, reuse)
        for name in ["openssl", "zlib"]:
            shutil.copy2(deps / f"share/licenses/{name}/LICENSE", licenses / (name + ".txt"))
    else:
        deps = unix_deps(work, sdk, licenses)
    if reuse:
        if WIN:
            check_windows_audio_sdk(sdk)
        if graphics:
            stamp = check_windows_graphics_sdk(sdk, reuse=True)
            shutil.copy2(sdk / GFX_LICENSE, licenses / "FreeRDP-WinPR.txt")
            return stamp
        shutil.copy2(work / "freerdp-3.35.0/LICENSE", licenses / "FreeRDP-WinPR.txt")
        return
    if graphics:
        with tempfile.TemporaryDirectory(prefix="freerdp-gfx-", dir=work) as scratch:
            src = windows_graphics_source(work, Path(scratch), patch)
            build_freerdp(work, sdk, licenses, src, deps, arm, graphics)
        (sdk / GFX_LICENSE).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(licenses / "FreeRDP-WinPR.txt", sdk / GFX_LICENSE)
        return check_windows_graphics_sdk(sdk, reuse=False)
    src = extract(work, FREERDP, FREERDP_HASH)
    build_freerdp(work, sdk, licenses, src, deps, arm, graphics)


def build_freerdp(work, sdk, licenses, src, deps, arm, graphics):
    shutil.copy2(src / "LICENSE", licenses / "FreeRDP-WinPR.txt")
    disabled = """CLIENT SERVER SERVER_CHANNELS SAMPLE FFMPEG SWSCALE MANPAGES AAD WINPR_JSON
        CUPS FUSE SMARTCARD PCSC WEBVIEW KRB5 OPUS X11 WAYLAND ALSA PULSE PKCS11
        SYSTEMD OPENH264 LIBSMB2 GSSAPI ICU SMARTCARD_PCSC WINPR_TOOLS"""
    flags = ["-DWITH_" + name + "=OFF" for name in disabled.split()]
    if WIN:
        flags.append("-DWITH_NATIVE_SSPI=ON")
        # The helper links -lwinmm directly for its private PCM output.
        # Do not build the stock mixer backend (winmm.lib) or microphone.
        flags.extend(["-DCHANNEL_RDPSND=ON", "-DCHANNEL_RDPSND_CLIENT=ON",
                      "-DCHANNEL_AUDIN=OFF", "-DWITH_WINMM=OFF"])
        if graphics:
            flags.extend(["-DWITH_CHANNELS=ON", "-DCHANNEL_DRDYNVC=ON", "-DCHANNEL_DRDYNVC_CLIENT:BOOL=ON",
                          "-DCHANNEL_RDPGFX=ON", "-DCHANNEL_RDPGFX_CLIENT:BOOL=ON",
                          "-DCMAKE_WINDOWS_VERSION=WIN10", "-DWITH_MEDIA_FOUNDATION=ON"])
        flags.append("-DCMAKE_C_FLAGS=-D__STDC_NO_THREADS__=1")
        if arm:
            flags.extend(["-DCMAKE_SYSTEM_NAME=Windows", "-DCMAKE_SYSTEM_PROCESSOR=ARM64",
                          "-DCMAKE_RC_COMPILER=aarch64-w64-mingw32-windres",
                          f"-DCMAKE_FIND_ROOT_PATH={deps.as_posix()}",
                          "-DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER",
                          "-DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY",
                          "-DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY",
                          "-DCMAKE_FIND_ROOT_PATH_MODE_PACKAGE=ONLY",
                          f"-DOPENSSL_ROOT_DIR={deps.as_posix()}", f"-DZLIB_ROOT={deps.as_posix()}"])
    else:
        flags.extend([f"-DOPENSSL_ROOT_DIR={sdk}", f"-DZLIB_ROOT={sdk}", "-DCMAKE_INSTALL_LIBDIR=lib"])
        if MAC:
            flags.append("-DCMAKE_INSTALL_NAME_DIR=@rpath")
    build = work / "freerdp-build"
    fresh = ["--fresh"] if graphics else []
    run("cmake", *fresh, "-S", src, "-B", build, "-G", "Ninja", "-DCMAKE_BUILD_TYPE=Release",
        "-DCMAKE_INSTALL_PREFIX=" + sdk.as_posix(), "-DCMAKE_PREFIX_PATH=" + deps.as_posix(),
        "-DUSE_UNWIND=OFF", "-DCHANNEL_URBDRC=OFF", "-DWITH_JSON_DISABLED=ON",
        "-DWITH_CLIENT_COMMON=ON", "-DWITH_CLIENT_CHANNELS=ON", "-DWITH_OPENSSL=ON",
        "-DBUILD_SHARED_LIBS=ON", *flags)
    cache = (build / "CMakeCache.txt").read_text()
    channels = ("DRDYNVC", "DISP", "CLIPRDR", "RDPDR", "DRIVE", "RDPSND")
    if graphics:
        channels += ("RDPGFX",)
    for channel in channels:
        if f"CHANNEL_{channel}_CLIENT:BOOL=ON" not in cache:
            raise SystemExit("Missing FreeRDP channel " + channel)
    run("cmake", "--build", build, "-j", JOBS)
    run("cmake", "--install", build)
    if WIN:
        check_windows_audio_sdk(sdk)


def unix_runtime(helper, sdk):
    """Copy only required SONAMEs. No SDK paths or loader environment at runtime."""
    lib = helper.parent / "rdp-lib"
    lib.mkdir()
    pending = [helper]
    while pending:
        item = pending.pop()
        if MAC:
            refs = [s.strip().split(" (compatibility")[0] for s in output("otool", "-L", item).splitlines()[1:]]
            if item != helper:
                refs = refs[1:]
                run("install_name_tool", "-id", "@rpath/" + item.name, item)
        else:
            refs = output("patchelf", "--print-needed", item).splitlines()
            run("patchelf", "--set-rpath", "$ORIGIN/rdp-lib:$ORIGIN/../lib/ashell-rdp"
                if item == helper else "$ORIGIN", item)
        for ref in refs:
            name = Path(ref).name
            src = sdk / "lib" / name
            if not src.is_file():
                if MAC and not ref.startswith(("/usr/lib/", "/System/Library/")):
                    raise SystemExit("Non-system dependency " + ref)
                continue
            dest = lib / name
            if not dest.exists():
                shutil.copyfile(src, dest)
                dest.chmod(0o755)
                pending.append(dest)
            if MAC:
                prefix = "@loader_path/../Frameworks/" if item == helper else "@loader_path/"
                run("install_name_tool", "-change", ref, prefix + name, item)
    for stem in ("freerdp-client", "freerdp", "winpr", "ssl", "crypto", "z"):
        if not any(lib.glob(f"lib{stem}[0-9.]*")):
            raise SystemExit("Private runtime missing " + stem)
    if MAC:
        for item in [*lib.iterdir(), helper]:
            run("codesign", "--force", "--sign", "-", "--identifier", "com.vcqr.ashell." + item.name, item)
            run("codesign", "--verify", "--strict", item)


def helper(work, stage, reuse, cross):
    arm = cross or HOST == ARM_TARGET
    if cross and (HOST != "x86_64-pc-windows-msvc" or os.environ.get("CI")):
        raise SystemExit("Cross compilation is for local Windows x64 verification only")
    os.environ.update(GOTOOLCHAIN="local", GOWORK="off", CGO_ENABLED="1")
    if arm:
        os.environ.update(GOOS="windows", GOARCH="arm64")
        if not cross and output("go", "env", "GOHOSTARCH") != "arm64":
            raise SystemExit("Native Windows ARM64 Go required")
    if stage.exists() and any(stage.iterdir()):
        raise SystemExit("Helper stage must be empty")
    if reuse and (not WIN or os.environ.get("CI")):
        raise SystemExit("--reuse-sdk is for local Windows verification only")
    if output("go", "env", "GOVERSION") != "go1.25.1":
        raise SystemExit("Go 1.25.1 required")
    sdk = work / "sdk"
    licenses = stage / "rdp-licenses"
    licenses.mkdir(parents=True)
    if not WIN:
        os.environ["PKG_CONFIG_PATH"] = str(sdk / "lib/pkgconfig")
    graphics_stamp = build_sdk(work, sdk, licenses, reuse, arm)
    if graphics_stamp:
        # Go's build cache does not track the external cgo libraries.
        sdk_hash = hashlib.sha256(json.dumps(graphics_stamp, sort_keys=True).encode("ascii")).hexdigest()
        os.environ["CGO_CFLAGS"] += f" -DASHELL_FREERDP_SDK_{sdk_hash}=1"
    os.environ["PKG_CONFIG_PATH"] = str(sdk / "lib/pkgconfig")
    if WIN:
        os.environ["PKG_CONFIG_LIBDIR"] = os.environ["PKG_CONFIG_PATH"]
    os.environ["PATH"] = str(sdk / "bin") + os.pathsep + os.environ["PATH"]
    if not WIN:
        os.environ["DYLD_LIBRARY_PATH" if MAC else "LD_LIBRARY_PATH"] = str(sdk / "lib")
        os.environ["CGO_LDFLAGS"] = "-L" + str(sdk / "lib") + (" -Wl,-headerpad_max_install_names" if MAC else "")
    for module in ("freerdp-client3", "freerdp3", "winpr3"):
        if output("pkg-config", "--modversion", module) != "3.35.0":
            raise SystemExit("SDK mismatch " + module)
    crate = ROOT / "crates/ashell-rdp"
    binary = stage / ("ashell-rdp" + EXE)
    if arm:
        os.environ["PATH"] = str(work / "clangarm64/bin") + os.pathsep + os.environ["PATH"]
    if cross:
        run("go", "test", "-mod=readonly", "-c", "-o", work / "rdp.test.exe", ".", cwd=crate)
    else:
        run("go", "test", "-mod=readonly", "-count=1", "-v", "./...", cwd=crate)
    run("go", "build", "-mod=readonly", "-buildvcs=false", "-trimpath", "-o", binary, ".", cwd=crate)
    if WIN:
        for name in ["libfreerdp3.dll", "libfreerdp-client3.dll", "libwinpr3.dll"]:
            shutil.copy2(sdk / "bin" / name, stage)
        suffix = "arm64" if arm else "x64"
        deps = work / ("clangarm64" if arm else "ucrt64")
        for name in [f"libcrypto-4-{suffix}.dll", f"libssl-4-{suffix}.dll", "libz-1.dll"]:
            shutil.copy2(deps / "bin" / name, stage)
        (stage / "ossl-modules").mkdir()
        shutil.copy2(deps / "lib/ossl-modules/legacy.dll", stage / "ossl-modules")
    else:
        unix_runtime(binary, sdk)
    shutil.copy2(Path(output("go", "env", "GOROOT")) / "LICENSE", licenses / "Go.txt")
    files = {f.relative_to(stage).as_posix(): digest(f) for f in sorted(stage.rglob("*")) if f.is_file()}
    (stage / "rdp-manifest.json").write_text(json.dumps({
        "host": ARM_TARGET if arm else HOST, "go": "1.25.1", "freerdp": "3.35.0",
        "openssl": "4.1.1-3" if WIN else "3.5.6", "files": files
    }, indent=2))
    run(sys.executable, ROOT / "scripts/rdp-runtime.py", stage, "--sdk", sdk,
        "--deps", deps if WIN else sdk, *(["--cross-arm64"] if cross else []))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("task", choices=["wasm", "helper"])
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--stage", type=Path)
    parser.add_argument("--reuse-sdk", action="store_true")
    parser.add_argument("--cross-arm64", action="store_true")
    args = parser.parse_args()
    if args.cross_arm64 and args.task != "helper":
        parser.error("--cross-arm64 requires helper")
    work = args.work.resolve()
    work.mkdir(exist_ok=True, parents=True)
    if HOST != ARM_TARGET and HOST.replace("-linux-musl", "-linux-gnu") not in CLI_HASH:
        raise SystemExit(f"RDP unsupported on {HOST}")
    if args.task == "wasm":
        wasm(work)
    elif args.stage:
        helper(work, args.stage.resolve(), args.reuse_sdk, args.cross_arm64)
    else:
        parser.error("helper requires an empty --stage directory")
