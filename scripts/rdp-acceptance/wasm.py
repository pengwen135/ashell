"""Windows acceptance inputs. Load by absolute path with runpy, including under -I."""
import ctypes
import hashlib
import os
from pathlib import Path
import re
import shutil
import stat


FILES = ("rdp_web.js", "rdp_web_bg.wasm")
KEYS = ("RDP_UI_WASM", "RDP_UI_WASM_JS_SHA256", "RDP_UI_WASM_BG_SHA256")
LEGACY = Path("D:/tools/ashell-rdp-build/ops/latest/public/rdp-wasm")


def require(ok, reason):
    if not ok:
        raise RuntimeError("Wasm integrity: "+reason)


def entry(path, folder=False):
    # lstat alone can follow reparse tags other than name surrogates on Windows.
    attrs = ctypes.windll.kernel32.GetFileAttributesW(str(path))
    if attrs == -1:
        raise ctypes.WinError()
    require(not attrs & stat.FILE_ATTRIBUTE_REPARSE_POINT, "link or reparse point")
    s = path.lstat()
    require(not (s.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT)
            and not stat.S_ISLNK(s.st_mode), "link or reparse point")
    if folder:
        require(stat.S_ISDIR(s.st_mode), "expected directory")
    else:
        require(stat.S_ISREG(s.st_mode) and s.st_nlink == 1, "expected single regular file")
    return path


def local(path):
    # Reject UNC, device paths, mapped drives and SUBST before opening any input.
    require(os.name == "nt" and path.is_absolute() and re.fullmatch("[A-Za-z]:", path.drive)
            and ".." not in path.parts and not os.path.isreserved(path), "local absolute path required")
    device = ctypes.create_unicode_buffer(1024)
    require(ctypes.windll.kernel32.QueryDosDeviceW(path.drive, device, len(device))
            and re.fullmatch(r"\\Device\\HarddiskVolume\d+", device.value, re.I),
            "local volume required")
    current = Path(path.anchor)
    for part in path.parts[1:]:
        current = entry(current/part, folder=True)
    return path


def digest(path):
    with entry(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def inputs(env, legacy=None):
    if not any(key in env for key in KEYS):
        require(legacy is not None, "explicit inputs required")
        src = local(legacy)
        lines = entry(src/"SHA256SUMS").read_text(encoding="utf8").splitlines()
        pins = {name: digest(src/name) for name in FILES}
        for name, pin in pins.items():
            require(pin+"  "+name in lines, "legacy SHA256SUMS "+name)
        return src, pins

    require(all(env.get(key) for key in KEYS), "directory and both SHA-256 values required")
    pins = dict(zip(FILES, (env[key].lower() for key in KEYS[1:]), strict=True))
    require(all(re.fullmatch("[a-f0-9]{64}", pin) for pin in pins.values()), "invalid SHA-256")
    src = Path(env[KEYS[0]])
    old = LEGACY.parents[1]
    require(not src.is_relative_to(old), "legacy input forbidden")
    local(src)
    require(not src.resolve(strict=True).is_relative_to(old), "legacy input forbidden")
    for name, pin in pins.items():
        require(digest(src/name) == pin, "source "+name)
    return src, pins


def stage(dest):
    src, pins = inputs(os.environ, LEGACY)
    local(dest.parent)
    dest.mkdir()
    for name in FILES:
        with entry(src/name).open("rb") as stream, (dest/name).open("xb") as out:
            shutil.copyfileobj(stream, out)
    for name, pin in pins.items():
        require(digest(dest/name) == pin, "copy "+name)
    print("Wasm", "explicit" if KEYS[0] in os.environ else "legacy", pins, flush=True)


if __name__ == "__main__":
    source, expected = inputs(os.environ)
    print("Wasm", source, expected)
