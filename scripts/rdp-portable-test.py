"""Offline portable packaging contracts. No desktop, network or real credentials."""
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import stat
import struct
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("portable", Path(__file__).with_name("rdp-portable.py"))
portable = importlib.util.module_from_spec(spec)
spec.loader.exec_module(portable)


class WindowsPortable(unittest.TestCase):
    def test_graphics_sdk_rejects_unpatched_core_and_private_media_dll(self):
        validate = portable.stage["windows_graphics_runtime"]
        client = b"rdpgfx\0Microsoft::Windows::RDS::Graphics\0rdpgfx_stats_decoder_backend\0"
        gdi = b"gdi_graphics_pipeline_init\0gdi_graphics_pipeline_uninit\0"
        patched = gdi + (b"ashell_gfx_probe\0D3D11CreateDevice\0MFCreateDXGIDeviceManager\0"
                         b"MediaFoundation-D3D11\0")
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            core = folder / "libfreerdp3.dll"
            core.write_bytes(gdi)
            with self.assertRaisesRegex(SystemExit, "missing patched Windows x64 AVC decoder"):
                validate(folder, client)
            core.write_bytes(patched)
            with self.assertRaisesRegex(SystemExit, "missing RDPGFX recovery query"):
                validate(folder, client)
            patched += b"ashell_gfx_recovered\0"
            core.write_bytes(patched)
            with self.assertRaisesRegex(SystemExit, "missing RDPGFX damage generation query"):
                validate(folder, client)
            core.write_bytes(patched + b"ashell_gfx_damage_generation\0")
            validate(folder, client)
            with self.assertRaisesRegex(SystemExit, "missing built-in RDPGFX client"):
                validate(folder, b"")
            (folder / "mfplat.dll").touch()
            with self.assertRaisesRegex(SystemExit, "unexpected private system graphics or media DLL"):
                validate(folder, client)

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

    def test_package_and_scratch_are_under_canonical_runner_temp(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            (root / "hop").mkdir()
            with patch.dict(os.environ, RUNNER_TEMP=str(root / "hop" / "..")):
                parent = portable.runner_temp()
                self.assertEqual(parent, root)
                with portable.private_temp(parent, "package") as base:
                    self.assertEqual(base.parent, root)
                    with portable.private_temp(base, "scratch") as scratch:
                        self.assertEqual(scratch.parent, base)
                        self.assertEqual(scratch, scratch.resolve(strict=True))
                self.assertFalse(base.exists())
            with self.assertRaisesRegex(SystemExit, "outside its parent"):
                portable.checked_directory(root / "hop", root.parent, "package")

    def test_stage_uses_canonical_root_and_reports_digest_failure(self):
        validate = portable.stage["validate"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            folder = root / "stage"
            folder.mkdir()
            (root / "hop").mkdir()
            helper = portable.stage["HELPER"]
            files = {}
            provider = "fixture-provider.dll"
            for name in [helper, provider, "rdp-licenses/FreeRDP-WinPR.txt"]:
                path = folder / name
                path.parent.mkdir(exist_ok=True)
                path.write_bytes(b"fixture")
                files[name] = portable.sha(path)
            (folder / "rdp-manifest.json").write_text(json.dumps(dict(
                host=portable.stage["TARGET"], freerdp="3.35.0", go="1.25.1",
                openssl="4.1.1-3", files=files)), encoding="utf-8")
            probed = []
            with patch.dict(validate.__globals__, WIN=True, MAC=False, DLLS=set(),
                            PROVIDER=provider, windows_runtime=lambda _: None,
                            machine=lambda _: None, smoke=probed.append):
                alias = root / "hop" / ".." / "stage"
                self.assertEqual(validate(alias), files)
                self.assertEqual(probed, [folder / helper])
                (folder / helper).write_bytes(b"changed")
                with self.assertRaisesRegex(SystemExit, "manifest SHA-256 mismatch"):
                    validate(alias)
                self.assertEqual(len(probed), 1)

    def test_manifest_rejects_escape_and_reparse_point_before_hashing(self):
        manifest_file = portable.stage["manifest_file"]
        root = Path("stage")
        with self.assertRaisesRegex(SystemExit, "out-of-stage path"):
            manifest_file(root, "../ashell-rdp.exe")
        reparse_directory = SimpleNamespace(st_mode=stat.S_IFDIR,
                                            st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
        with patch.object(Path, "lstat", return_value=reparse_directory):
            with self.assertRaisesRegex(SystemExit, "symlink or reparse point"):
                manifest_file(root, "ossl-modules/legacy.dll")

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
