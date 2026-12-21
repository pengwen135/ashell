"""Offline portable packaging contracts. No desktop, network or real credentials."""
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import struct
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("portable", Path(__file__).with_name("rdp-portable.py"))
portable = importlib.util.module_from_spec(spec)
spec.loader.exec_module(portable)


class WindowsPortable(unittest.TestCase):
    def test_closed_listener_only_accepts_connection_failure(self):
        def event(kind, **payload):
            body = json.dumps(dict(type=kind, payload=payload)).encode()
            return struct.pack("<IB", len(body) + 1, 1) + body

        closed = event("closed")
        portable.check_events(event("error", code="RDP_CONNECTION_FAILED") + closed)
        for result in (closed, event("ready") + closed, event("certificate") + closed,
                       event("error", code="RDP_CONFIGURATION_FAILED") + closed,
                       event("error", code="RDP_INVALID_IPC") + closed,
                       event("error", code="RDP_AUTHENTICATION_FAILED") + closed):
            with self.assertRaises(SystemExit):
                portable.check_events(result)

    def test_build_key_prevents_mixing(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(
                os.environ, GITHUB_RUN_ID="1", GITHUB_RUN_ATTEMPT="1"):
            root = Path(tmp)
            (root / "public/rdp-wasm").mkdir(parents=True)
            (root / "public/rdp-wasm/SHA256SUMS").write_bytes(b"wasm")
            manifest = root / "rdp-manifest.json"
            with patch.multiple(portable, ROOT=root, RESOURCES=root):
                manifest.write_bytes(b"first")
                old = portable.build_key("commit")
                exe = root / "ashell.exe"
                exe.write_bytes(old.encode() + b"ASHELL_RDP_SCRATCH OPENSSL_MODULES")
                self.assertNotEqual(old, portable.build_key("another"))
                manifest.write_bytes(b"replacement")
                with self.assertRaises(SystemExit):
                    portable.check_markers(exe, portable.build_key("commit"))
                with self.assertRaises(SystemExit):
                    portable.check_markers(manifest, portable.SCRATCH)

    def test_dynamic_loader_requires_locked_x64_member(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache = root / "registry/cache/index"
            cache.mkdir(parents=True)
            crate = cache / "webview2-com-sys-1.crate"
            with tarfile.open(crate, "w:gz") as archive:
                for arch in ("x86", "x64"):
                    entry = tarfile.TarInfo(f"webview2-com-sys-1/{arch}/WebView2Loader.dll")
                    entry.size = 3
                    archive.addfile(entry, io.BytesIO(arch.encode()))
            digest = hashlib.sha256(crate.read_bytes()).hexdigest()
            (root / "Cargo.lock").write_text(
                '[[package]]\nname="webview2-com-sys"\nversion="1"\n'
                'source="registry+https://github.com/rust-lang/crates.io-index"\n'
                f'checksum="{digest}"\n', encoding="utf-8")
            with patch.object(portable, "TAURI", root), patch.dict(os.environ, CARGO_HOME=tmp):
                self.assertEqual(portable.loader_bytes(), b"x64")
                crate.write_bytes(b"tampered")
                with self.assertRaises(SystemExit):
                    portable.loader_bytes()

    def test_static_and_dynamic_imports(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, SystemRoot=tmp):
            folder = Path(tmp)
            main = folder / "ashell.exe"
            main.write_bytes(b"fixture")
            dynamic = []
            with patch.dict(portable.stage, machine=lambda _: None,
                            pe_imports=lambda p: dynamic if p == main else []), \
                    patch.object(portable, "loader_bytes", return_value=b"x64") as loader:
                portable.windows_images(folder, provision=True)
                loader.assert_not_called()
                dynamic.append("webview2loader.dll")
                portable.windows_images(folder, provision=True)
                portable.windows_images(folder)
                (folder / portable.LOADER).write_bytes(b"x86")
                with self.assertRaises(SystemExit):
                    portable.windows_images(folder)


if __name__ == "__main__":
    unittest.main()
