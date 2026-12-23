"""Freeze local RDP acceptance inputs. No build, subprocess, package manager or network."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import unicodedata

REPO = Path(__file__).absolute().parents[2]
TOOLS = Path("D:/tools")

# Exact config, lock and packaged inputs. Never walk the repository root.
FILES = """
.cargo/config.toml index.html ai-harness.html env.d.ts vite.config.ts eslint.config.js
package.json package-lock.json tsconfig.json tsconfig.app.json tsconfig.node.json
public/icon.png public/icon-nobg.png public/icon.ico public/tauri.svg public/vite.svg
docs/rdp-experience.md
skills/ashell-cli/SKILL.md
src-tauri/build.rs src-tauri/Cargo.toml src-tauri/Cargo.lock src-tauri/tauri.conf.json
src-tauri/tauri.windows.conf.json src-tauri/capabilities/default.json
src-tauri/resources/conpty/x86_64/conpty.dll src-tauri/resources/conpty/x86_64/OpenConsole.exe
src-tauri/resources/winpty/x86_64/winpty.dll src-tauri/resources/winpty/x86_64/winpty.lib
src-tauri/resources/winpty/x86_64/winpty-agent.exe
crates/ashell-rdp/go.mod crates/rdp-renderer/Cargo.toml crates/rdp-renderer/Cargo.lock
crates/rdp-web/Cargo.toml crates/rdp-web/Cargo.lock
scripts/build-rdp-web.mjs scripts/rdp-env.ps1 scripts/rdp-ucrt64.sha256
scripts/rdp-build.py scripts/rdp-stage.py scripts/rdp-runtime.py scripts/rdp-ci-layout.py
scripts/rdp-freerdp-3.35.0-win-x64.patch
scripts/test-rdp-tauri.mjs scripts/test-rdp-web.mjs scripts/test-rdp-web-page.mjs
""".split()
TREES = {
    "src": "vue ts js mjs css svg",
    "src-tauri/src": "rs",
    "src-tauri/assets/icons-default": "svg png jpg jpeg webp ico",
    "src-tauri/icons": "ico png icns bmp xml",
    "crates/ashell-rdp": "go c h",
    "crates/rdp-renderer/src": "rs wgsl",
    "crates/rdp-web/src": "rs wgsl",
    "scripts/rdp-acceptance": "py md ps1",
    "scripts/rdp-bench": "py h",
    "scripts/rdp-loopback": "py c h cmake mjs",
    "scripts/rdp-proxy-test": "py mjs ps1",
    "scripts/test-rdp-tauri": "py mjs rs html md",
    "scripts/test-rdp-ui-loopback": "py mjs h",
}
# Detect an incomplete checkout even before comparing it with an earlier inventory.
REQUIRED = """
src/components/RdpView.vue src/components/RdpScreen.vue src/utils/rdpNativeCursor.ts
src-tauri/src/service/rdp/native/cursor.rs src-tauri/src/service/rdp/files/snapshot.rs
src-tauri/src/service/rdp/files.rs src-tauri/src/service/rdp/storage.rs
src-tauri/src/service/rdp/commands.rs crates/ashell-rdp/paste.go crates/ashell-rdp/paste_test.go
crates/rdp-renderer/src/cursor.wgsl crates/rdp-web/src/lib.rs crates/ashell-rdp/cursor.go
scripts/rdp-acceptance/freeze.py scripts/test-rdp-ui.mjs scripts/test-rdp-ui-rust.mjs
scripts/test-rdp-ui-pipe.mjs scripts/test-rdp-ui-login.mjs scripts/test-rdp-ui-login-test.mjs
scripts/rdp-acceptance/test_freeze.py scripts/rdp-acceptance/README.md
scripts/rdp-acceptance/wasm.py scripts/rdp-acceptance/test_wasm.py scripts/rdp-loopback/resize-ui.py
scripts/test-rdp-ui-cursor.mjs scripts/test-rdp-ui-fixture.mjs scripts/test-rdp-ui-input.mjs
scripts/test-rdp-ui-contract.mjs scripts/test-rdp-ui-contract-test.mjs scripts/test-rdp-ui-shortcuts.mjs
scripts/test-rdp-ui-experience.mjs scripts/test-rdp-ui-cleanup.mjs scripts/test-rdp-ui-reuse.mjs
scripts/test-rdp-ui-toolbar.mjs scripts/test-rdp-tauri/presentation.mjs
scripts/rdp-acceptance/windows-regression.ps1
scripts/rdp-loopback/peer.c scripts/rdp-loopback/channels.h scripts/rdp-loopback/files-peer.h
scripts/rdp-loopback/repaint-peer.h
scripts/test-rdp-tauri/run.mjs scripts/test-rdp-tauri/verify.mjs scripts/test-rdp-tauri/replay.mjs
scripts/test-rdp-tauri/cursor-page.mjs scripts/test-rdp-tauri/cursor-replay.mjs
scripts/rdp-proxy-test/build.mjs scripts/rdp-proxy-test/run.py
scripts/test-rdp-ui-placement.mjs scripts/rdp-loopback/cursor-ui.py scripts/test-rdp-ui-loopback/build.py
scripts/test-rdp-tauri/feature-cycle.mjs scripts/test-rdp-tauri/feature-verify.mjs
scripts/test-rdp-tauri/feature-replay.mjs scripts/test-rdp-tauri/cursor-verify.mjs
scripts/rdp-proxy-test/feature-flags.py scripts/rdp-proxy-test/storage-fault.py
scripts/rdp-proxy-test/storage-fault-build.py scripts/rdp-proxy-test/snapshot-cancel.py
scripts/rdp-proxy-test/interruption.py scripts/rdp-proxy-test/build.ps1

src/components/RdpFiles.vue src/api/rdp.ts src/composables/useFileDropBridge.ts
src/locales/en-US/rdp.ts src/locales/zh-CN/rdp.ts
src/utils/rdp.ts src/utils/rdpChannels.ts src/utils/rdpCursor.ts src/utils/rdpDesktopFiles.ts
src/utils/rdpDiagnostics.ts src/utils/rdpDirectoryMapping.ts src/utils/rdpFileClipboard.ts
src/utils/rdpFiles.ts src/utils/rdpFrame.ts src/utils/rdpIme.ts src/utils/rdpNative.ts
src/utils/rdpNativeSave.ts src/utils/rdpNativeUpload.ts src/utils/rdpWeb.ts
src/utils/__tests__/rdp.test.mjs src/utils/__tests__/rdp-cursor.test.mjs
src/utils/__tests__/rdp-diagnostics.test.mjs src/utils/__tests__/rdp-directory-mapping.test.mjs
src/utils/__tests__/rdp-file-clipboard.test.mjs src/utils/__tests__/rdp-files.test.mjs
src/utils/__tests__/rdp-handover.test.mjs src/utils/__tests__/rdp-ime.test.mjs
src/utils/__tests__/rdp-native-cursor.test.mjs src/utils/__tests__/rdp-native-save.test.mjs
src/utils/__tests__/rdp-native-upload.test.mjs src/utils/__tests__/rdp-rendering.test.mjs

src-tauri/src/lib.rs src-tauri/src/handlers/rdp.rs
crates/rdp-renderer/src/lib.rs crates/rdp-renderer/src/gpu.rs crates/rdp-renderer/src/unix.rs
crates/rdp-renderer/src/cursor.rs crates/rdp-renderer/src/desktop.wgsl crates/rdp-renderer/src/readback.rs

scripts/rdp-acceptance/unix-peer.py scripts/rdp-acceptance/test_unix_peer.py
scripts/test-rdp-ui-flow.mjs scripts/test-rdp-ui-session.mjs scripts/test-rdp-ui-proxy.mjs
scripts/test-rdp-ui-loopback/file-handover.mjs scripts/test-rdp-ui-loopback/files.mjs
scripts/test-rdp-ui-loopback/files.py scripts/test-rdp-ui-loopback/flow.mjs scripts/test-rdp-ui-loopback/peer.mjs
scripts/test-rdp-ui-loopback/paste.mjs scripts/test-rdp-ui-loopback/paste-peer.h
scripts/rdp-loopback/files.py scripts/rdp-loopback/build.py scripts/rdp-loopback/run.py
scripts/rdp-loopback/cursor-peer.h scripts/rdp-loopback/cursor-handover.mjs scripts/rdp-loopback/cursor-ui.mjs
scripts/rdp-loopback/resize-peer.h scripts/rdp-loopback/resize-ui.mjs
scripts/test-rdp-tauri/build.py scripts/test-rdp-tauri/compile.py scripts/test-rdp-tauri/bundle.mjs
scripts/test-rdp-tauri/host.rs scripts/test-rdp-tauri/index.html scripts/test-rdp-tauri/observe.py
scripts/test-rdp-tauri/page.mjs scripts/test-rdp-tauri/peer.mjs

src-tauri/src/service/rdp/mod.rs src-tauri/src/service/rdp/capabilities.rs
src-tauri/src/service/rdp/cleanup.rs src-tauri/src/service/rdp/cursor.rs src-tauri/src/service/rdp/flow.rs
src-tauri/src/service/rdp/frame.rs src-tauri/src/service/rdp/handover.rs src-tauri/src/service/rdp/ipc.rs
src-tauri/src/service/rdp/protocol.rs src-tauri/src/service/rdp/native.rs
src-tauri/src/service/rdp/native/geometry.rs src-tauri/src/service/rdp/native/win.rs
src-tauri/src/service/rdp/native/linux.rs src-tauri/src/service/rdp/native/linux/x11.rs
src-tauri/src/service/rdp/native/macos.rs src-tauri/src/service/rdp/native/unix.rs
src-tauri/src/service/rdp/native/unix/host.rs src-tauri/src/service/rdp/native/unix/worker.rs
src-tauri/src/service/rdp/shared.rs src-tauri/src/service/rdp/shared/unix.rs
src-tauri/src/service/rdp/files/drive_ready.rs src-tauri/src/service/rdp/files/upload.rs
src-tauri/src/service/rdp/upload.rs src-tauri/src/service/rdp/upload/drop_event.rs
src-tauri/src/service/rdp/upload/source.rs src-tauri/src/service/rdp/upload/unix.rs
src-tauri/src/service/rdp/upload/windows.rs src-tauri/src/service/rdp/save.rs
src-tauri/src/service/rdp/save/macos.rs src-tauri/src/service/rdp/save/source.rs
src-tauri/src/service/rdp/save/unix.rs src-tauri/src/service/rdp/save/windows.rs
src-tauri/src/service/rdp/file_clipboard.rs src-tauri/src/service/rdp/file_clipboard/desktop.rs
src-tauri/src/service/rdp/file_clipboard/worker.rs src-tauri/src/service/rdp/file_clipboard/windows.rs
src-tauri/src/service/rdp/file_clipboard/windows/stage.rs src-tauri/src/service/rdp/file_clipboard/unix.rs
src-tauri/src/service/rdp/file_clipboard/unix/stage.rs src-tauri/src/service/rdp/file_clipboard/linux.rs
src-tauri/src/service/rdp/file_clipboard/linux/display.rs
src-tauri/src/service/rdp/file_clipboard/linux/formats.rs
src-tauri/src/service/rdp/file_clipboard/linux/wire.rs src-tauri/src/service/rdp/file_clipboard/macos.rs
src-tauri/src/service/rdp/file_clipboard/macos/sheet.rs
src-tauri/src/service/rdp/file_clipboard/macos/appkit.rs src-tauri/src/service/rdp/mapping.rs
src-tauri/src/service/rdp/mapping/desktop.rs src-tauri/src/service/rdp/mapping/platform.rs
src-tauri/src/service/rdp/mapping/tree.rs src-tauri/src/service/rdp/mapping/tree/write.rs
src-tauri/src/service/rdp/tests.rs
src-tauri/src/service/rdp/tests/cursor.rs src-tauri/src/service/rdp/tests/native_unix.rs
src-tauri/src/service/rdp/tests/placement.rs src-tauri/src/service/rdp/tests/unix.rs
src-tauri/src/service/rdp/tests/linux.rs src-tauri/src/service/rdp/tests/macos.rs
src-tauri/src/service/rdp/tests/windows.rs src-tauri/src/service/rdp/tests/windows/shared.rs
src-tauri/src/service/rdp/tests/windows/negotiation.rs src-tauri/src/service/rdp/tests/windows/runtime.rs
src-tauri/src/service/rdp/tests/windows/certificates.rs src-tauri/src/service/rdp/tests/drive_ready.rs
src-tauri/src/service/rdp/tests/upload.rs src-tauri/src/service/rdp/tests/upload_errors.rs
src-tauri/src/service/rdp/tests/save.rs src-tauri/src/service/rdp/tests/save_macos.rs
src-tauri/src/service/rdp/tests/file_clipboard.rs src-tauri/src/service/rdp/tests/file_clipboard/desktop.rs
src-tauri/src/service/rdp/tests/file_clipboard/worker.rs
src-tauri/src/service/rdp/tests/file_clipboard/linux.rs
src-tauri/src/service/rdp/tests/file_clipboard/macos.rs
src-tauri/src/service/rdp/tests/file_clipboard/unix.rs
src-tauri/src/service/rdp/tests/file_clipboard/windows.rs src-tauri/src/service/rdp/tests/mapping.rs
src-tauri/src/service/rdp/tests/mapping/grants.rs src-tauri/src/service/rdp/tests/mapping/tree.rs
src-tauri/src/service/rdp/tests/mapping/create.rs src-tauri/src/service/rdp/tests/mapping/write.rs

crates/ashell-rdp/bridge.c crates/ashell-rdp/bridge.h crates/ashell-rdp/channels.c
crates/ashell-rdp/cursor.c crates/ashell-rdp/cursor_test.go crates/ashell-rdp/native.go
crates/ashell-rdp/native.h crates/ashell-rdp/native_test.go crates/ashell-rdp/capabilities.go
crates/ashell-rdp/capabilities_test.go crates/ashell-rdp/certificate.go
crates/ashell-rdp/certificate_test.go crates/ashell-rdp/frame.go crates/ashell-rdp/frame_test.go
crates/ashell-rdp/protocol.go crates/ashell-rdp/protocol_test.go crates/ashell-rdp/serve.go
crates/ashell-rdp/session.go crates/ashell-rdp/shared.go crates/ashell-rdp/shared_test.go
crates/ashell-rdp/shared_no_unix.go crates/ashell-rdp/shared_other.go crates/ashell-rdp/shared_unix.go
crates/ashell-rdp/shared_unix_test.go crates/ashell-rdp/shared_windows.go
crates/ashell-rdp/shared_windows_test.go crates/ashell-rdp/drive.go crates/ashell-rdp/drive_unix.go
crates/ashell-rdp/drive_windows.go crates/ashell-rdp/drive_status.c crates/ashell-rdp/drive_ready.h
crates/ashell-rdp/drive_ready.go crates/ashell-rdp/drive_ready_test.go
crates/ashell-rdp/drive_ready_darwin.go crates/ashell-rdp/drive_ready_darwin_test.go
crates/ashell-rdp/drive_ready_stub.go crates/ashell-rdp/file_clipboard.c crates/ashell-rdp/file_clipboard.h
crates/ashell-rdp/file_clipboard.go crates/ashell-rdp/file_clipboard_native.go
crates/ashell-rdp/file_clipboard_protocol.go crates/ashell-rdp/file_clipboard_test.go
crates/ashell-rdp/mapping.c crates/ashell-rdp/mapping.h crates/ashell-rdp/mapping.go
crates/ashell-rdp/mapping_native.go crates/ashell-rdp/mapping_protocol.go crates/ashell-rdp/mapping_wire.go
crates/ashell-rdp/mapping_write.go crates/ashell-rdp/mapping_write_test.go
crates/ashell-rdp/mapping_test.go crates/ashell-rdp/testdata/cursor_test.c
crates/ashell-rdp/testdata/drive_ready_test.c crates/ashell-rdp/testdata/drive_status_test.c
crates/ashell-rdp/testdata/file_clipboard_test.c crates/ashell-rdp/testdata/mapping_test.c
""".split()

# Digest only. The three Cargo.lock files pin crate versions and checksums.
RESOURCES = """
loopback/manifest.json loopback/build/CMakeCache.txt loopback/windows.cmake
loopback/ucrt64/bin/openssl.exe loopback/ucrt64/bin/gcc.exe loopback/ucrt64/bin/pkg-config.exe
loopback/ucrt64/lib/ossl-modules/legacy.dll
ops-runtime/final/rdp-manifest.json
ops-runtime/final/ossl-modules/legacy.dll ops-runtime/sdkwork/ucrt64/bin/openssl.exe
bindgen/wasm-bindgen.exe rust/bin/cargo.exe rust/bin/rustc.exe
ucrt64/bin/gcc.exe ucrt64/bin/pkg-config.exe
""".split() + ["loopback/bin/"+name+".dll" for name in
               "libfreerdp3 libfreerdp-client3 libfreerdp-server3 libwinpr3 libssl-4-x64 libcrypto-4-x64 libz-1".split()]
SKIP = {"__pycache__", "target", "coverage", "cache", "_cacache", "logs", "tmp", "temp"}
PRIVATE = {".log", ".db", ".db3", ".sqlite", ".sqlite3", ".pem", ".key", ".pfx", ".p12",
           ".pyc", ".tsbuildinfo", ".bak", ".tmp", ".dmp", ".kdbx", ".crt", ".der", ".jks", ".sqlite-wal", ".db-wal", ".db-shm"}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def component(name):
    require(name and name not in (".", "..") and name == unicodedata.normalize("NFC", name)
            and not name.endswith((" ", ".")) and not re.search(r'[/\\:\x00-\x1f]', name)
            and not (os.name == "nt" and os.path.isreserved(name)), "noncanonical path")


LINKED_TOOLS = {
    f"ashell-rdp-build/{toolchain}/bin/{program}.exe"
    for toolchain in ("loopback/ucrt64", "ucrt64")
    for program in ("gcc", "pkg-config")
}


def info(path, allow_hardlink=False):
    entry = path.lstat()
    reparse = getattr(entry, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    require(not stat.S_ISLNK(entry.st_mode) and not reparse, "link or reparse point")
    if not stat.S_ISDIR(entry.st_mode):
        require(stat.S_ISREG(entry.st_mode) and (allow_hardlink or entry.st_nlink == 1),
                "special or hard-linked file")
    return entry


def directory(path):
    require(path.is_absolute() and not path.drive.startswith("\\") and ".." not in path.parts,
            "absolute local path required")
    current = Path(path.anchor)
    for name in path.parts[1:]:
        component(name)
        current /= name
        require(stat.S_ISDIR(info(current).st_mode), "expected directory")
    return path


def file_at(root, name, allow_hardlink=False):
    for part in name.split("/"):
        component(part)
    path = root/name
    directory(path.parent)
    require(stat.S_ISREG(info(path, allow_hardlink).st_mode), "expected file")
    return path


def paths(root, *, mode, extensions=""):
    """Never descend into an excluded directory or follow a reparse point."""
    extensions = {"."+s for s in extensions.split()}
    directory(root)

    def visit(folder):
        for p in folder.iterdir():
            name = p.name.casefold()
            if mode != "sealed":
                if name.startswith(".") and not (mode == "deps" and name in (".bin", ".package-lock.json")):
                    continue
                # A locked npm package can itself be named tmp or cache.
                package = mode == "deps" and folder == root
                if (name in SKIP and not package) or (mode == "source" and name in {"dist", "build", "node_modules"}):
                    continue
                if (p.suffix.lower() in PRIVATE or re.search(r"\.(db|sqlite3?)-(journal|wal|shm)$", name)
                        or name in {"credentials", "credentials.json", "secrets.json", "id_rsa", "id_ed25519"}):
                    continue
            component(p.name)
            if stat.S_ISDIR(info(p).st_mode):
                if mode == "sealed":
                    require(any(p.iterdir()), "unexpected empty directory")
                yield from visit(p)
            elif not extensions or p.suffix.lower() in extensions:
                yield p.relative_to(root).as_posix()
    yield from visit(root)


def canonical(names):
    result = sorted(names)
    seen = set()
    for name in result:
        for part in name.split("/"):
            component(part)
        require(name.casefold() not in seen, "duplicate or case collision")
        seen.add(name.casefold())
    return result


def sources(repo):
    names = list(FILES)
    for prefix, extensions in TREES.items():
        names.extend(prefix+"/"+rel for rel in paths(repo/prefix, mode="source", extensions=extensions))
    for p in directory(repo/"scripts").iterdir():
        if re.fullmatch(r"test-rdp-ui(?:-[a-z0-9-]+)?\.mjs", p.name):
            names.append("scripts/"+p.name)
    if os.path.lexists(repo/"crates/ashell-rdp/go.sum"):
        names.append("crates/ashell-rdp/go.sum")
    missing = sorted(set(REQUIRED) - set(names))
    require(not missing, "missing required RDP source "+", ".join(missing))
    return canonical(names)


def dependencies(repo):
    lock = json.loads(file_at(repo, "package-lock.json").read_bytes())["packages"]
    names = canonical(paths(repo/"node_modules", mode="deps"))
    direct = {"vite", "vue"}
    for field in ("dependencies", "devDependencies"):
        direct.update(lock[""].get(field, {}))
    missing = {pkg+"/package.json" for pkg in direct}.difference(names)
    require(not missing, "missing frontend dependencies "+", ".join(sorted(missing)))
    for name in names:
        parts = name.split("/")
        if parts[0] in (".bin", ".package-lock.json"):
            continue
        length = 2 if parts[0].startswith("@") else 1
        require(len(parts) > length and "node_modules/"+"/".join(parts[:length]) in lock,
                "unexpected installed package")
    return names


def resources(tools):
    build = directory(tools/"ashell-rdp-build")
    names = list(RESOURCES)
    for part, extensions in (("include", "h hpp inl"), ("lib", "pc a lib")):
        prefix = "loopback/sdk/"+part
        inputs = list(paths(build/prefix, mode="source", extensions=extensions))
        require(inputs, "missing SDK inputs")
        names.extend(prefix+"/"+name for name in inputs)
    registry = directory(build/"cargo/registry/src")
    indexes = [p.name for p in registry.iterdir() if re.fullmatch(r"index\.crates\.io-[a-f0-9]+", p.name)]
    require(len(indexes) == 1, "expected one offline crates.io registry")
    prefix = "cargo/registry/src/"+indexes[0]+"/winpty-rs-1.0.8/target/debug/"
    names.extend(prefix+s for s in ("conpty.lib", "conpty.dll", "OpenConsole.exe"))
    return canonical(["ashell-rdp-build/"+name for name in names] + ["go1.25.1/go/bin/go.exe"])


def encode(data):
    return (json.dumps(data, sort_keys=True, ensure_ascii=False, separators=(",", ":"))+"\n").encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def identity(entry):
    return (stable_identity(entry), entry.st_ctime_ns)


def stable_identity(entry):
    return (entry.st_dev, entry.st_ino, entry.st_size, entry.st_mtime_ns, entry.st_nlink,
            getattr(entry, "st_birthtime_ns", None))


def inventory(root, names, copy_to=None, *, offline_resources=False):
    require(not offline_resources or copy_to is None, "tool inventory is read-only")
    rows = {}
    created = set()
    for name in names:
        linked_tool = offline_resources and name in LINKED_TOOLS
        source = file_at(root, name, linked_tool)
        before = identity(info(source, linked_tool)) if linked_tool else None
        with source.open("rb") as stream:
            if copy_to is None:
                if linked_tool:
                    handle = identity(os.fstat(stream.fileno()))
                    # Windows reports different ctime semantics for path and handle stats.
                    require((handle[0] == before[0] if os.name == "nt" else handle == before),
                            "tool changed before read")
                rows[name] = hashlib.file_digest(stream, "sha256").hexdigest()
                if linked_tool:
                    require(identity(os.fstat(stream.fileno())) == handle and
                            identity(info(source, True)) == before, "tool changed during read")
                continue
            parent = directory(copy_to)
            for part in name.split("/")[:-1]:
                parent /= part
                if parent not in created:
                    parent.mkdir()
                    created.add(parent)
                else:
                    require(stat.S_ISDIR(info(parent).st_mode), "expected output directory")
            target = copy_to/name
            digest = hashlib.sha256()
            with target.open("xb") as out:
                while block := stream.read(1024*1024):
                    digest.update(block)
                    out.write(block)
            rows[name] = digest.hexdigest()
    return rows


def compare(expected, actual, label):
    for name in sorted(expected.keys() | actual.keys()):
        if name not in actual:
            raise ValueError(f"{label} missing {name}")
        if name not in expected:
            raise ValueError(f"{label} added {name}")
        require(expected[name] == actual[name], f"{label} changed {name}")


def verify(dest, trusted, repo=None, tools=None):
    directory(dest)
    require(re.fullmatch("[0-9a-f]{64}", trusted), "external SHA-256 required")
    root = file_at(dest, "baseline.json").read_bytes()
    require(sha(root) == trusted, "untrusted baseline")
    index = json.loads(root)
    groups = ("source", "node_modules", "resources")
    require(index["format"] == 1 and set(index["manifests"]) == set(groups), "format")
    expected = {"baseline.json", "source", "node_modules", *(g+".json" for g in groups)}
    require({p.name for p in dest.iterdir()} == expected, "unexpected baseline layout")
    for group in groups:
        data = file_at(dest, group+".json").read_bytes()
        require(sha(data) == index["manifests"][group], "manifest changed "+group)
        rows = json.loads(data)
        require(rows and list(rows) == canonical(rows) and encode(rows) == data, "manifest order")
        if group != "resources":
            folder = dest/group
            names = canonical(paths(folder, mode="sealed"))
            # Reject extra files without opening their contents.
            compare(dict.fromkeys(rows), dict.fromkeys(names), group)
            compare(rows, inventory(folder, names), group)
        if repo is not None and group == "source":
            compare(rows, inventory(repo, sources(repo)), "live source")
        if repo is not None and group == "node_modules":
            compare(rows, inventory(repo/"node_modules", dependencies(repo)), "live dependencies")
        if tools is not None and group == "resources":
            compare(rows, inventory(tools, resources(tools), offline_resources=True), "offline resources")


def publish(dest, name, data):
    with (directory(dest)/name).open("xb") as stream:
        stream.write(data)


def create(repo, tools, dest):
    directory(repo)
    directory(tools)
    directory(dest.parent)
    require(not dest.is_relative_to(repo) and not dest.is_relative_to(tools), "external destination required")
    component(dest.name)
    dest.mkdir(mode=0o700)  # Atomic, including the private Windows ACL on Python 3.13+.
    for group in ("source", "node_modules"):
        (dest/group).mkdir()
    snapshots = {
        "source": inventory(repo, sources(repo), dest/"source"),
        "node_modules": inventory(repo/"node_modules", dependencies(repo), dest/"node_modules"),
        "resources": inventory(tools, resources(tools), offline_resources=True),
    }
    # Re-enumerate the live allowlist as well as hashing all frozen bytes.
    compare(snapshots["node_modules"], inventory(repo/"node_modules", dependencies(repo)), "live dependencies")
    compare(snapshots["resources"], inventory(tools, resources(tools), offline_resources=True), "offline resources")
    compare(snapshots["source"], inventory(repo, sources(repo)), "live source")
    manifests = {}
    for group, rows in snapshots.items():
        data = encode(rows)
        publish(dest, group+".json", data)
        manifests[group] = sha(data)
    index = encode({"format": 1, "manifests": manifests})
    publish(dest, "baseline.json", index)
    trusted = sha(index)
    verify(dest, trusted)
    return trusted


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="action", required=True)
    modes.add_parser("create")
    check = modes.add_parser("verify")
    check.add_argument("baseline", type=Path)
    check.add_argument("sha256")
    check.add_argument("--current", action="store_true", help="also compare source and installed deps")
    check.add_argument("--resources", action="store_true", help="also compare external offline inputs")
    args = parser.parse_args()
    require(sys.platform == "win32" and sys.version_info >= (3, 13), "Windows Python 3.13+ required")
    if args.action == "create":
        dest = Path("D:/")/("af-"+os.urandom(6).hex())
        print("Destination", dest, flush=True)
        trusted = create(REPO, TOOLS, dest)
        print("baseline.json SHA-256", trusted)
    else:
        require(args.baseline.parent == Path("D:/") and re.fullmatch("af-[0-9a-f]{12}", args.baseline.name),
                "expected private D:/af-<12 hex> baseline")
        verify(args.baseline, args.sha256, REPO if args.current else None, TOOLS if args.resources else None)
        print("Verified frozen copies", "current="+str(args.current), "resources="+str(args.resources))


if __name__ == "__main__":
    main()
