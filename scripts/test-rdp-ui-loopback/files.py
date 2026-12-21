"""Build only picker inputs and peer-local sources. Never access the shared drive."""
import hashlib
import json
from pathlib import Path
import runpy
import sys
import zipfile


def check(ok, label):
    if not ok:
        raise RuntimeError(label)


def verify(label, name, actual, expected):
    sha = hashlib.sha256(actual).hexdigest()
    check(len(actual) == len(expected) and sha == hashlib.sha256(expected).hexdigest()
          and actual == expected, label+" mismatch "+name)
    print(label, name, len(actual), sha)


def main():
    base = Path(sys.argv[1]).resolve(strict=True)
    check(base.name == "loop" and base.parent.name == "private"
          and base.parent.parent.name.startswith("ashell-rdp-ui-"), "isolated UI fixture")
    source = base/"sources"
    peer = base/"peer"
    vectors = runpy.run_path(str(Path(__file__).resolve().parents[1]/"rdp-loopback/files.py"))["vectors"]
    if sys.argv[2:] == ["prepare"]:
        source.mkdir()
        for i, _, name, data in vectors():
            dest = source/name if i < 5 else peer/f"peer-{i}.bin"
            dest.parent.mkdir(parents=True, exist_ok=True)
            with dest.open("xb") as f:
                f.write(data)
        return
    check(sys.argv[2] == "verify" and len(sys.argv) == 5, "invalid mode")
    downloads = Path(sys.argv[3]).resolve(strict=True)
    check(downloads == base.parent.parent/"downloads", "unexpected download path")
    reports = json.loads(sys.argv[4])
    check(len(reports) == 10, "missing or repeated RDPDR close")
    check(sorted(p.name for p in downloads.iterdir()) == ["from-server.bin", "项目.zip"],
          "extra or missing browser download")
    archive = downloads/"项目.zip"
    members = {"项目/", "项目/甲/", "项目/乙/", "项目/乙/深层/", "项目/空目录/"}
    with zipfile.ZipFile(archive) as z:
        check(z.testzip() is None, "ZIP CRC")
        for i, _, name, data in vectors():
            size = len(data)
            calls = (size + 65535) // 65536
            check(reports[i] == [i, size, calls+1 if i < 5 else max(1, calls)], "RDPDR counts")
            local = (peer/f"peer-{i}.bin").read_bytes()
            if i < 5:
                check((source/name).read_bytes() == data, "picker source changed")
                verify("peer-read", name, local, data)
            else:
                check(local == data, "peer source changed")
                if i == 5:
                    actual = (downloads/name).read_bytes()
                else:
                    members.add(name)
                    actual = z.read(name)
                verify("browser-disk", name, actual, data)
        check(sorted(z.namelist()) == sorted(members), "ZIP tree or duplicate member")
        for name in members:
            if name.endswith("/"):
                check(z.getinfo(name).is_dir() and not z.read(name), "directory entry")
        print("ZIP", len(members), "entries including empty directory", archive.stat().st_size,
              hashlib.sha256(archive.read_bytes()).hexdigest())


if __name__ == "__main__":
    main()
