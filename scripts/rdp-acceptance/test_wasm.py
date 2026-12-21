"""Synthetic files only. No browser, SDK, build, proxy or network."""
import hashlib
import os
from pathlib import Path
import runpy
import shutil
import stat
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


wasm = runpy.run_path(str(Path(__file__).with_name("wasm.py")))
stage = wasm["stage"]
keys = wasm["KEYS"]


@unittest.skipUnless(os.name == "nt", "Windows local volumes")
class WasmTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="D:/", prefix="aw-")
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.src, self.dest = root/"fresh", root/"private"
        self.legacy = root/"ops/latest/public/rdp-wasm"
        self.src.mkdir()
        self.data = {"rdp_web.js": b"fixture", "rdp_web_bg.wasm": b"\0asm-test"}
        for name, data in self.data.items():
            (self.src/name).write_bytes(data)
        self.env = dict(zip(keys, [str(self.src), *(hashlib.sha256(b).hexdigest()
                                                   for b in self.data.values())], strict=True))
        # Replace only this runpy module's references. Never edit the process environment.
        self.enterContext(patch.dict(stage.__globals__, LEGACY=self.legacy,
                                     os=SimpleNamespace(name="nt", path=os.path, environ=self.env)))

    def test_two_files_only(self):
        stage(self.dest)
        self.assertEqual({p.name: p.read_bytes() for p in self.dest.iterdir()}, self.data)
        (self.src/"SHA256SUMS").write_bytes(b"ignore")
        (self.src/"unrelated").mkdir()
        second = self.dest.with_name("second")
        stage(second)
        self.assertEqual({p.name for p in second.iterdir()}, set(self.data))
        with self.assertRaises(FileExistsError):
            stage(second)

    def test_incomplete_or_wrong_pins(self):
        for key in keys:
            value = self.env.pop(key)
            with self.assertRaisesRegex(RuntimeError, "both SHA"):
                stage(self.dest)
            self.env[key] = ""
            with self.assertRaisesRegex(RuntimeError, "both SHA"):
                stage(self.dest)
            self.env[key] = value
        for key in keys[1:]:
            old = self.env[key]
            for bad in ("bad", "0"*64):
                self.env[key] = bad
                with self.assertRaises(RuntimeError):
                    stage(self.dest)
            self.env[key] = old
        self.assertFalse(self.dest.exists())

    def test_legacy_only_without_override(self):
        shutil.copytree(self.src, self.legacy)
        sums = self.legacy/"SHA256SUMS"
        sums.write_text("".join(f"{self.env[k]}  {n}\n" for k,n in zip(keys[1:], self.data)))
        self.env[keys[0]] = str(self.legacy)
        with self.assertRaisesRegex(RuntimeError, "legacy input forbidden"):
            stage(self.dest)
        self.env[keys[0]] = str(self.src)
        (self.src/"rdp_web.js").unlink()
        with self.assertRaises(FileNotFoundError):
            stage(self.dest)
        self.env.clear()
        with self.assertRaisesRegex(RuntimeError, "explicit inputs"):
            wasm["inputs"](self.env)
        stage(self.dest)
        sums.write_text("invalid")
        with self.assertRaisesRegex(RuntimeError, "SHA256SUMS"):
            stage(self.dest.with_name("invalid"))

    def test_copy_integrity(self):
        def corrupt(stream, out):
            out.write(stream.read()+b"changed")
        with patch.object(shutil, "copyfileobj", corrupt), self.assertRaisesRegex(RuntimeError, "copy"):
            stage(self.dest)

    def test_nonlocal_before_io(self):
        with patch.object(Path, "lstat", side_effect=AssertionError("unexpected I/O")):
            for path in ("relative", "D:relative", "D:/a/../b", "//invalid/share/a", "//?/D:/a"):
                self.env[keys[0]] = path
                with self.assertRaisesRegex(RuntimeError, "local absolute"):
                    stage(self.dest)

    def test_reparse_and_hardlink(self):
        fake = SimpleNamespace(st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
        with patch.object(Path, "lstat", return_value=fake), self.assertRaisesRegex(RuntimeError, "reparse"):
            stage(self.dest)
        (self.src/"alias").hardlink_to(self.src/"rdp_web_bg.wasm")
        with self.assertRaisesRegex(RuntimeError, "single regular file"):
            stage(self.dest)

    def test_link_in_ancestor(self):
        alias = self.src.parent/"alias"
        try:
            alias.symlink_to(self.src, target_is_directory=True)
        except OSError:
            self.skipTest("directory symlink creation unavailable")
        self.env[keys[0]] = str(alias/"nested")
        with self.assertRaisesRegex(RuntimeError, "reparse"):
            stage(self.dest)


if __name__ == "__main__":
    unittest.main()
