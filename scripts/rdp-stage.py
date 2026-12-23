"""Validate the actual installation layout before handing it to a bundler."""
import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import platform
import shutil
import stat
import struct
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TAURI = ROOT / "src-tauri"
WIN, MAC = sys.platform == "win32", sys.platform == "darwin"
EXE = ".exe" if WIN else ""
HELPER = "ashell-rdp" + EXE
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
TARGET = ARCH + ("-pc-windows-msvc" if WIN else "-apple-darwin" if MAC else LINUX)


def windows_dlls(arch):
    suffix = "arm64" if arch == "aarch64" else "x64"
    return {"libfreerdp3.dll", "libfreerdp-client3.dll", "libwinpr3.dll",
            f"libcrypto-4-{suffix}.dll", f"libssl-4-{suffix}.dll", "libz-1.dll"}


DLLS = windows_dlls(ARCH)
PROVIDER = "ossl-modules/legacy.dll"
# Extracted from the corresponding locked MSYS2 OpenSSL 4.1.1-3 archives.
PROVIDER_SHA = {
    "x86_64": "d639f7416a5a4334f3d9abc55ebca8513e8f17a88af3b311499adb048a2db47b",
    "aarch64": "30107364f7d2c8d259e2e6fe24928d6bd0b01e0c444c92d4529e3aef4ef18727",
}
TLS_SHA = {
    "libcrypto-4-x64.dll": "650a87d86fd91240dcb6582837a7c3751ee1500fd101e38fa722547364071f6c",
    "libssl-4-x64.dll": "1af1aa851e3cce8a2358b7aee5254992025deb76ae3f2f935241e3903878d65d",
    "libcrypto-4-arm64.dll": "1620172521f7d3b2fe5b0e9be357d0eb577957397b8743a1d5e0ca943909bf8e",
    "libssl-4-arm64.dll": "c86f3b0c8d9433fbd4f8f1d6775a823a975f623ecde5ebb8a790e0b7b05ba4b5",
}
SYSTEM = set("""advapi32 bcrypt credui crypt32 dbghelp gdi32 kernel32 ncrypt ntdll
    ole32 rpcrt4 shell32 shlwapi user32 winmm ws2_32 ucrtbase""".split())


def require(ok, message):
    if not ok:
        raise SystemExit(f"RDP staging failed: {message}")


def sha(file):
    require(file.is_file() and file.stat().st_size > 0, f"missing or empty {file}")
    return hashlib.sha256(file.read_bytes()).hexdigest()


def pe_imports(file):
    """Read PE32+ import and delay-load descriptors without executing target code."""
    data = file.read_bytes()
    pe = struct.unpack_from("<I", data, 60)[0]
    count, optional_size = struct.unpack_from("<H12xH", data, pe + 6)
    opt = pe + 24
    require(struct.unpack_from("<H", data, opt)[0] == 0x20b, file)
    sections = [struct.unpack_from("<III", data, opt + optional_size + i * 40 + 12)
                for i in range(count)]

    def offset(rva):
        for start, size, raw in sections:
            if start <= rva < start + size:
                return raw + rva - start
        raise SystemExit(f"Invalid PE RVA {rva} in {file}")

    for index, stride, field in [(1, 20, 12), (13, 32, 4)]:
        rva, size = struct.unpack_from("<II", data, opt + 112 + index * 8)
        if not rva:
            continue
        for i in range(0, size, stride):
            pos = offset(rva + i)
            name = struct.unpack_from("<I", data, pos + field)[0]
            if not name:
                break
            start = offset(name)
            yield data[start:data.index(b"\0", start)].decode("ascii").lower()
        else:
            raise SystemExit(f"Unterminated PE imports in {file}")


def windows_graphics_runtime(folder, client):
    require(all(name in client for name in (b"rdpgfx\0", b"Microsoft::Windows::RDS::Graphics\0",
                                           b"rdpgfx_stats_decoder_backend\0")),
            "missing built-in RDPGFX client")
    core = (folder / "libfreerdp3.dll").read_bytes()
    require(all(name in core for name in (b"gdi_graphics_pipeline_init\0",
                                         b"gdi_graphics_pipeline_uninit\0")),
            "missing RDPGFX software graphics pipeline")
    require(all(name in core for name in (b"ashell_gfx_probe\0", b"D3D11CreateDevice\0",
                                           b"MFCreateDXGIDeviceManager\0",
                                           b"MediaFoundation-D3D11\0")),
            "missing patched Windows x64 AVC decoder")
    require(b"ashell_gfx_recovered\0" in core, "missing RDPGFX recovery query")
    require(b"ashell_gfx_damage_generation\0" in core, "missing RDPGFX damage generation query")
    optional = {"mf.dll", "mfplat.dll", "mfreadwrite.dll", "msmpeg2vdec.dll", "d3d11.dll", "dxgi.dll"}
    require(not any((folder / name).exists() for name in optional),
            "unexpected private system graphics or media DLL")


def windows_runtime(folder):
    helper = folder / HELPER
    binary = helper.read_bytes()
    require("winmm.dll" in pe_imports(helper)
            and all(name in binary for name in (b"ashell-rdpsnd-waveout-v1", b"waveOutOpen",
                                                b"waveOutWrite", b"freerdp_rdpsnd_get_context"))
            and b"waveOutSetVolume" not in binary,
            "missing session-local RDPSND output or unexpected mixer control")
    client = (folder / "libfreerdp-client3.dll").read_bytes()
    require(all(name in client for name in (b"rdpsnd\0", b"VirtualChannelEntryEx\0", b"DVCPluginEntry\0",
                                            b"freerdp_rdpsnd_get_context")), "missing RDPSND client")
    if ARCH == "x86_64":
        windows_graphics_runtime(folder, client)
    require(b"WITH_NATIVE_SSPI=ON" in (folder / "libwinpr3.dll").read_bytes(),
            "WinPR was not built with native Windows SSPI")
    module = folder / PROVIDER
    require(module.parent.resolve() == folder / "ossl-modules" and not module.is_symlink()
            and sha(module) == PROVIDER_SHA[ARCH], "wrong private OpenSSL provider")
    require(set(module.parent.iterdir()) == {module}, "unexpected OpenSSL module")
    for file in folder.glob("*.dll"):
        name = file.name.lower()
        require(name not in {"legacy.dll", "secur32.dll", "sspicli.dll"}, f"shadow DLL {name}")
        if name.startswith(("libcrypto-", "libssl-", "libfreerdp", "libwinpr", "libz-")):
            require(name in DLLS, f"unexpected RDP runtime {name}")
    # OpenSSL loads this second root dynamically, outside the PE import graph.
    pending, seen = [PROVIDER, HELPER], set()
    while pending:
        name = pending.pop()
        if name in seen:
            continue
        seen.add(name)
        file = folder / name
        machine(file)
        if name in TLS_SHA:
            require(sha(file) == TLS_SHA[name], f"wrong locked OpenSSL DLL {name}")
        if name == PROVIDER:
            require(DLLS <= seen, f"unreferenced DLLs {DLLS - seen}")
            require(any(d.startswith("libcrypto-") and d in DLLS for d in pe_imports(file)),
                    "provider crypto import")
        for dep in pe_imports(file):
            if dep in DLLS:
                pending.append(dep)
            else:
                system = (dep.startswith("api-ms-win-") or dep == "winspool.drv" or
                          dep.endswith(".dll") and dep[:-4] in SYSTEM)
                require(system and not (folder / dep).exists(), f"{name} unexpected import {dep}")


def machine(file, arch=None):
    arch = arch or ARCH
    with file.open("rb") as stream:
        header = stream.read(64)
        if WIN:
            require(header[:2] == b"MZ", file)
            stream.seek(int.from_bytes(header[60:64], "little"))
            expected = 0xAA64 if arch == "aarch64" else 0x8664
            require(stream.read(6) == struct.pack("<4sH", b"PE\0\0", expected),
                    f"{file} expected PE Machine {expected:#06x}")
        elif MAC:
            require(header[:4] == b"\xcf\xfa\xed\xfe", file)
            require(int.from_bytes(header[4:8], "little") ==
                    (0x100000c if arch == "aarch64" else 0x1000007), file)
        else:
            require(header[:6] == b"\x7fELF\x02\x01", file)
            require(int.from_bytes(header[18:20], "little") ==
                    (183 if arch == "aarch64" else 62), file)


def clean_env(folder):
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "TEMP", "TMP")
           if WIN and k in os.environ}
    if WIN:
        env["OPENSSL_MODULES"] = str(folder / "ossl-modules")
    return env


def unix_closure(path):
    libdir = path.parent.parent / ("Frameworks" if MAC else "lib/ashell-rdp")
    if not MAC and (path.parent / "rdp-lib").is_dir():
        libdir = path.parent / "rdp-lib"
    expected = {p.name for p in libdir.iterdir()}
    seen = set()
    if MAC:
        pending = [path]
        while pending:
            item = pending.pop()
            lines = subprocess.check_output(["otool", "-L", item], text=True).splitlines()
            for line in lines[1 if item == path else 2:]:
                ref = line.strip().split(" (compatibility")[0]
                name = Path(ref).name
                if name not in expected:
                    require(ref.startswith(("/usr/lib/", "/System/Library/")), ref)
                    continue
                prefix = "@loader_path/../Frameworks/" if item == path else "@loader_path/"
                require(ref == prefix + name, ref)
                if name not in seen:
                    seen.add(name)
                    pending.append(libdir / name)
    else:
        deps = subprocess.check_output(["ldd", path], env={"PATH": "/usr/bin:/bin"}, text=True)
        require("not found" not in deps, deps)
        for line in deps.splitlines():
            name = line.strip().split(" => ", 1)[0]
            if name in expected or name.startswith(("libfreerdp", "libwinpr", "libcrypto", "libssl", "libz.")):
                require(" => " in line, line)
                lib = Path(line.split(" => ", 1)[1].split(" (", 1)[0]).resolve()
                require(lib == libdir / name, line)
                seen.add(name)
    require(expected == seen, f"private dependency mismatch {expected ^ seen}")


def smoke(path):
    machine(path)
    if not WIN:
        unix_closure(path)
    env = clean_env(path.parent)
    for data, code in [(b"", 0), (b"\x03\0\0\0\x01{}", 2)]:
        p = subprocess.run([path], cwd=path.parent, env=env, input=data,
                           capture_output=True, timeout=15)
        require(p.returncode == code, f"{path} returned {p.returncode}, expected {code}")
        if data:
            n, kind = struct.unpack_from("<IB", p.stdout)
            event = json.loads(p.stdout[5:4+n])
            require(kind == 1 and event["type"] == "error" and
                    event["payload"]["code"] == "RDP_INVALID_IPC", "invalid helper protocol")
    print(f"Verified {path} ({ARCH}, clean environment, EOF and invalid IPC)")


def wasm(dist):
    folder = dist / "rdp-wasm"
    lines = (folder / "SHA256SUMS").read_text().splitlines()
    for name in ["rdp_web.js", "rdp_web_bg.wasm"]:
        require(f"{sha(folder / name)}  {name}" in lines, name)
    require("createDesktop" in (folder / "rdp_web.js").read_text(encoding="utf8"), "Wasm glue")
    require((folder / "rdp_web_bg.wasm").read_bytes()[:8] == b"\0asm\x01\0\0\0", "Wasm binary")


def embedded(main):
    machine(main)
    # Tauri compresses the values but keeps the asset lookup keys in the executable.
    with main.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
        for key in (b"rdp-wasm/rdp_web_bg.wasm", b"rdp-wasm/rdp_web.js", b"rdp-wasm/SHA256SUMS"):
            require(data.find(key) >= 0, f"{main} missing {key!r}")


def unlinked_stat(path, label):
    try:
        info = path.lstat()
    except OSError as exc:
        raise SystemExit(f"RDP staging failed: {label}: cannot inspect entry (errno {exc.errno})") from None
    require(not stat.S_ISLNK(info.st_mode) and
            not getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT,
            f"{label}: symlink or reparse point")
    return info


def manifest_file(root, name):
    relative = Path(name)
    require(relative.parts and not relative.anchor and ".." not in relative.parts,
            "manifest contains an out-of-stage path")
    path = root
    for part in relative.parts:
        path /= part
        info = unlinked_stat(path, name)
    require(path.resolve(strict=True).is_relative_to(root), f"{name}: resolves outside stage")
    require(stat.S_ISREG(info.st_mode) and info.st_size > 0, f"{name}: not a nonempty regular file")
    return path


def validate(stage, inspect_only=False):
    require(stat.S_ISDIR(unlinked_stat(stage, "stage root").st_mode), "stage root is not a directory")
    stage = stage.resolve(strict=True)
    meta = json.loads(manifest_file(stage, "rdp-manifest.json").read_text())
    require(meta["host"] == TARGET and meta["freerdp"] == "3.35.0", "wrong target or FreeRDP")
    files = meta["files"]
    require(HELPER in files and "rdp-licenses/FreeRDP-WinPR.txt" in files, "incomplete manifest")
    require(meta["go"] == "1.25.1" and meta["openssl"] == ("4.1.1-3" if WIN else "3.5.6"),
            "Go or TLS version mismatch")
    if WIN:
        require({n for n in files if n.lower().endswith(".dll")} == DLLS | {PROVIDER}, "wrong DLL manifest")
    else:
        require({p.relative_to(stage).as_posix() for p in (stage / "rdp-lib").iterdir()}
                == {n for n in files if n.startswith("rdp-lib/")}, "private library manifest mismatch")
        for lib in ("freerdp-client", "freerdp3", "winpr", "ssl", "crypto", "z"):
            require(any(f.startswith("rdp-lib/lib" + lib) for f in files), "missing " + lib)
    for name, expected in files.items():
        f = manifest_file(stage, name)
        actual = sha(f)
        require(actual == expected, f"{name}: manifest SHA-256 mismatch (actual {actual})")
        if name.startswith("rdp-lib/") or name.endswith(".dll"):
            machine(f)
    if WIN:
        windows_runtime(stage)
        if inspect_only:
            print(f"Verified {TARGET} PE imports and hashes only (no execution)")
            return files
    if MAC:
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / "Contents/MacOS"
            folder.mkdir(parents=True)
            shutil.copytree(stage / "rdp-lib", folder.parent / "Frameworks")
            shutil.copy2(stage / HELPER, folder)
            smoke(folder / HELPER)
    else:
        smoke(stage / HELPER)
    return files


def windows_resources(arch, licenses):
    mapping = json.loads((TAURI / "tauri.windows.conf.json").read_text())["bundle"]["resources"]
    if arch == "aarch64":
        # Tauri merges resource maps using JSON Merge Patch. Null deletes inherited keys.
        for key in list(mapping):
            if key.startswith("resources/winpty/"):
                mapping[key] = None
    for name in [*sorted(windows_dlls(arch)), PROVIDER, *licenses]:
        mapping["resources/rdp/" + name] = name
    return mapping


def desktop(stage):
    files = validate(stage)
    dest = TAURI / "binaries"
    dest.mkdir(exist_ok=True)
    shutil.copy2(stage / HELPER, dest / f"ashell-rdp-{TARGET}{EXE}")
    resources = TAURI / "resources/rdp"
    shutil.copytree(stage, resources, ignore=shutil.ignore_patterns(HELPER))
    bundle = {"externalBin": ["binaries/app-ai", "binaries/ashell-rdp"]}
    licenses = ["rdp-manifest.json", *[f for f in files if f.startswith("rdp-licenses/")]]
    if WIN:
        bundle["resources"] = windows_resources(ARCH, licenses)
    else:
        bundle["resources"] = ["resources/agent/skills/ashell-cli/SKILL.md",
                               *["resources/rdp/" + name for name in licenses]]
        libs = [name for name in files if name.startswith("rdp-lib/")]
        require(libs, "no shared libraries")
        if MAC:
            bundle["macOS"] = {"frameworks": ["resources/rdp/" + name for name in libs]}
        else:
            mapping = {"/usr/lib/ashell-rdp/" + Path(n).name: "resources/rdp/" + n for n in libs}
            # Direct links of the desktop host only. Both RPM targets use 64-bit ELF provides.
            require(ARCH in ("x86_64", "aarch64"), f"unsupported Linux desktop architecture: {ARCH}")
            bundle["linux"] = {
                "deb": {"files": mapping, "depends": ["ca-certificates", "libx11-6", "libxext6"]},
                "rpm": {"files": mapping, "depends": [
                    "ca-certificates", "libX11.so.6()(64bit)", "libXext.so.6()(64bit)",
                ]},
            }
    config = {"bundle": bundle, "build": {"beforeBundleCommand":
              "node scripts/sign-macos.mjs && python scripts/rdp-stage.py bundle"}}
    (TAURI / "tauri.rdp.generated.json").write_text(json.dumps(config, indent=2))


def bundle(release):
    wasm(ROOT / "dist")
    require(sha(ROOT / "dist/rdp-wasm/SHA256SUMS") == sha(ROOT / "public/rdp-wasm/SHA256SUMS"),
            "dist does not contain this build's Wasm")
    embedded(release / ("ashell" + EXE))
    require((release / ("app-ai" + EXE)).stat().st_size > 0, "AI sidecar")
    resources = TAURI / "resources/rdp"
    files = json.loads((resources / "rdp-manifest.json").read_text())["files"]
    require(sha(release / HELPER) == files[HELPER], "externalBin mismatch")
    require(sha(TAURI / "binaries" / f"ashell-rdp-{TARGET}{EXE}") == files[HELPER], "sidecar changed")
    for name, expected in files.items():
        if name != HELPER:
            require(sha(resources / name) == expected, name)
    if WIN:
        if ARCH == "aarch64":
            for name in ("conpty.dll", "OpenConsole.exe"):
                machine(release / name)
        for name in DLLS | {PROVIDER}:
            require(sha(release / name) == files[name], name)
        windows_runtime(release)
        smoke(release / HELPER)
    else:
        # Reproduce the bundle's runtime-relative paths before tauri-action uploads it.
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            folder = base / ("Contents/MacOS" if MAC else "usr/bin")
            folder.mkdir(parents=True)
            shutil.copytree(resources / "rdp-lib", folder.parent / ("Frameworks" if MAC else "lib/ashell-rdp"))
            shutil.copy2(release / HELPER, folder)
            if MAC:
                for file in [folder / HELPER, *(folder.parent / "Frameworks").iterdir()]:
                    subprocess.run(["codesign", "--verify", "--strict", file], check=True)
            smoke(folder / HELPER)


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("mode", choices=["inspect-arm64", "check", "desktop", "portable", "server", "wasm", "bundle"])
    p.add_argument("directory", type=Path, nargs="?")
    p.add_argument("--target", default=TARGET)
    args = p.parse_args()
    if args.mode == "inspect-arm64":
        require(WIN and args.directory and not os.environ.get("CI"), "local Windows inspection only")
        ARCH, TARGET = "aarch64", "aarch64-pc-windows-msvc"
        DLLS = windows_dlls(ARCH)
        validate(args.directory.resolve(), inspect_only=True)
        sys.exit(0)
    require(args.target == TARGET, f"host {TARGET} cannot stage {args.target}")
    if args.mode == "bundle":
        require(not args.directory or not os.environ.get("CI"), "CI requires the release layout")
        bundle(args.directory.resolve() if args.directory else TAURI / "target" / TARGET / "release")
    elif not args.directory:
        p.error("directory required")
    else:
        path = args.directory.resolve()
        if args.mode == "desktop":
            desktop(path)
        elif args.mode == "wasm":
            wasm(path)
        elif args.mode == "portable":
            require(WIN, "portable is Windows only")
            embedded(path / "ashell.exe")
            source = TAURI / "resources/rdp"
            shutil.copytree(source, path, dirs_exist_ok=True)
            shutil.copy2(TAURI / "binaries" / f"ashell-rdp-{TARGET}.exe", path / HELPER)
            validate(path)
        else:
            if WIN and (path / "ashell.exe").is_file():
                embedded(path / "ashell.exe")
            if args.mode == "server":
                machine(path / "ashell-server")
                machine(path / "ashell-cli")
                require((path / "app-ai").stat().st_size > 0, "AI sidecar")
                wasm(path / "dist")
            validate(path)
