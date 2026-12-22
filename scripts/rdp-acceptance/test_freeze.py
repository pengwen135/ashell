"""Synthetic fixtures only. Do not execute against an actual checkout or tool directory."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import stat
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("freeze", Path(__file__).with_name("freeze.py"))
freeze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(freeze)


def put(path, data=b"fixture"):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


class FreezeTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="aft-", dir="D:/" if os.name == "nt" else "/tmp")
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name)
        self.repo, self.tools, self.dest = base/"repo", base/"tools", base/"af-000000000001"
        for name in freeze.FILES + freeze.REQUIRED:
            put(self.repo/name)
        for folder, extensions in freeze.TREES.items():
            put(self.repo/folder/("fixture."+extensions.split()[0]))
        packages = {"node_modules/"+p: {} for p in ("vue", "vite", "tmp", "@fixture/tool")}
        lock = {"": {"devDependencies": {"@fixture/tool": "1.0.0"}}, **packages}
        put(self.repo/"package-lock.json", json.dumps({"packages": lock}).encode())
        for p in packages:
            put(self.repo/p/"package.json", b"{}")
        put(self.repo/"node_modules/vue/index.js")
        put(self.repo/"node_modules/.bin/vite.cmd")
        put(self.repo/"node_modules/@fixture/tool/dist/main.js")
        self.extra = "src/utils/新增.ts"
        put(self.repo/self.extra, b"untracked")
        put(self.tools/"go1.25.1/go/bin/go.exe")
        build = self.tools/"ashell-rdp-build"
        for name in freeze.RESOURCES:
            put(build/name)
        put(build/"loopback/sdk/include/fixture.h")
        put(build/"loopback/sdk/lib/pkgconfig/fixture.pc")
        for name in ("conpty.lib", "conpty.dll", "OpenConsole.exe"):
            put(build/"cargo/registry/src/index.crates.io-0123/winpty-rs-1.0.8/target/debug"/name)

    def create(self):
        return freeze.create(self.repo, self.tools, self.dest)

    def test_inventory_and_exclusions(self):
        ignored = ["skills/ashell-cli/other.md", "skills/other/SKILL.md", ".git/config", ".env", "src/.env.ts", "src/target/old.ts", "src/secret.key",
                   "dist/app.js", "src-tauri/target/debug/example.rs", "public/rdp-wasm/rdp_web.js",
                   "src-tauri/resources/conpty/bin/conpty.dll", "scripts/rdp-loopback/test.db",
                   "scripts/rdp-proxy-test/old.log", "crates/rdp-web/target/generated.rs",
                   "node_modules/.vite/chunk.js", "node_modules/.tmp/a", "node_modules/vue/.npmrc",
                   "node_modules/vue/credentials.json", "node_modules/vue/key.pem"]
        for name in ignored:
            put(self.repo/name)
        trusted = self.create()
        freeze.verify(self.dest, trusted, self.repo, self.tools)
        for name in ignored:
            self.assertFalse((self.dest/("source" if not name.startswith("node_modules/") else "")/name).exists())
        self.assertFalse((self.dest/"resources").exists())
        resources = json.loads((self.dest/"resources.json").read_bytes())
        self.assertFalse(any("/ops/latest/" in key for key in resources))
        self.assertFalse((self.tools/"ashell-rdp-build/ops/latest").exists())
        self.assertTrue((self.dest/"node_modules/@fixture/tool/dist/main.js").is_file())
        self.assertTrue((self.dest/"node_modules/.bin/vite.cmd").is_file())
        self.assertTrue((self.dest/"node_modules/tmp/package.json").is_file())
        source = json.loads((self.dest/"source.json").read_bytes())
        self.assertEqual(source[self.extra], hashlib.sha256(b"untracked").hexdigest())
        self.assertTrue(set(freeze.REQUIRED) <= source.keys())
        self.assertIn("skills/ashell-cli/SKILL.md", source)
        self.assertIn("docs/rdp-experience.md", source)
        for name in ("src-tauri/src/service/rdp/commands.rs", "crates/ashell-rdp/paste.go",
                     "crates/ashell-rdp/paste_test.go", "scripts/test-rdp-ui-loopback/paste.mjs",
                     "scripts/test-rdp-ui-loopback/paste-peer.h"):
            self.assertIn(name, source)
        freeze.canonical(freeze.FILES + freeze.REQUIRED)
        for name in ("source", "node_modules", "resources"):
            rows = json.loads((self.dest/(name+".json")).read_bytes())
            self.assertEqual(list(rows), sorted(rows))
            self.assertTrue(all("\\" not in key and not Path(key).is_absolute() for key in rows))
        other = self.dest.with_name("af-000000000002")
        self.assertEqual(freeze.create(self.repo, self.tools, other), trusted)

    def test_no_overwrite_or_nested_destination(self):
        self.dest.mkdir()
        put(self.dest/"sentinel")
        with self.assertRaises(FileExistsError):
            self.create()
        self.assertEqual((self.dest/"sentinel").read_bytes(), b"fixture")
        for root in (self.repo, self.tools):
            with self.assertRaises(ValueError):
                freeze.create(self.repo, self.tools, root/"nested")
            self.assertFalse((root/"nested").exists())

    def test_missing_command_or_paste_source_cannot_freeze(self):
        for name in ("src-tauri/src/service/rdp/commands.rs", "crates/ashell-rdp/paste.go",
                     "crates/ashell-rdp/paste_test.go"):
            with self.subTest(name=name):
                path = self.repo/name
                path.unlink()
                try:
                    with self.assertRaises(ValueError) as error:
                        freeze.sources(self.repo)
                    self.assertIn("missing required RDP source " + name, str(error.exception))
                finally:
                    put(path)

    def test_only_named_external_tool_hardlinks_are_allowed(self):
        for name in freeze.LINKED_TOOLS:
            os.link(self.tools/name, (self.tools/name).with_suffix(".alias"))
        trusted = self.create()
        freeze.verify(self.dest, trusted, self.repo, self.tools)
        forbidden = self.tools/"ashell-rdp-build/loopback/ucrt64/bin/openssl.exe"
        os.link(forbidden, forbidden.with_suffix(".alias"))
        with self.assertRaisesRegex(ValueError, "hard-linked"):
            freeze.verify(self.dest, trusted, self.repo, self.tools)

    def test_live_and_sealed_changes(self):
        trusted = self.create()
        for path in (self.repo/self.extra, self.repo/"node_modules/vue/package.json",
                     self.tools/"ashell-rdp-build/loopback/sdk/include/fixture.h"):
            original = path.read_bytes()
            put(path, b"changed")
            freeze.verify(self.dest, trusted)
            with self.assertRaises(ValueError):
                freeze.verify(self.dest, trusted, self.repo, self.tools)
            put(path, original)
        for folder in (self.repo/"src", self.dest/"source/src", self.dest/"node_modules/vue"):
            new = folder/"new.ts"
            put(new)
            with self.assertRaisesRegex(ValueError, "added"):
                freeze.verify(self.dest, trusted, self.repo)
            new.unlink()
        for path in (self.dest/"source"/self.extra, self.dest/"node_modules/vue/package.json"):
            original = path.read_bytes()
            put(path, b"tamper")
            with self.assertRaisesRegex(ValueError, "changed"):
                freeze.verify(self.dest, trusted)
            path.unlink()
            with self.assertRaisesRegex(ValueError, "missing"):
                freeze.verify(self.dest, trusted)
            put(path, original)
        (self.repo/self.extra).unlink()
        with self.assertRaisesRegex(ValueError, "missing"):
            freeze.verify(self.dest, trusted, self.repo)

    def test_external_trust_anchor(self):
        trusted = self.create()
        with self.assertRaisesRegex(ValueError, "untrusted"):
            freeze.verify(self.dest, "0"*64)
        manifest = self.dest/"source.json"
        put(manifest, b"{}")
        with self.assertRaisesRegex(ValueError, "manifest changed"):
            freeze.verify(self.dest, trusted)
        index = self.dest/"baseline.json"
        data = json.loads(index.read_bytes())
        data["manifests"]["source"] = freeze.sha(manifest.read_bytes())
        put(index, freeze.encode(data))
        with self.assertRaisesRegex(ValueError, "untrusted"):
            freeze.verify(self.dest, trusted)

    def test_incomplete_or_unexpected_inputs(self):
        tool = self.repo/"node_modules/@fixture/tool/package.json"
        tool.unlink()
        with self.assertRaisesRegex(ValueError, "missing frontend dependencies"):
            freeze.dependencies(self.repo)
        put(tool, b"{}")
        unknown = self.repo/"node_modules/extra/index.js"
        put(unknown)
        with self.assertRaisesRegex(ValueError, "unexpected installed package"):
            freeze.dependencies(self.repo)
        (self.repo/"scripts/test-rdp-tauri/feature-verify.mjs").unlink()
        with self.assertRaisesRegex(ValueError, "missing required"):
            freeze.sources(self.repo)

    def test_missing_first_baseline_sources(self):
        for name in (
            "src-tauri/src/service/rdp/native/linux/x11.rs",
            "src-tauri/src/service/rdp/native/macos.rs",
            "src-tauri/src/service/rdp/native/win.rs",
            "src-tauri/src/service/rdp/files/drive_ready.rs",
            "src-tauri/src/service/rdp/upload/drop_event.rs",
            "src-tauri/src/service/rdp/save/macos.rs",
            "src-tauri/src/service/rdp/file_clipboard/windows/stage.rs",
            "src-tauri/src/service/rdp/mapping/platform.rs",
            "src-tauri/src/service/rdp/mapping/tree/write.rs",
            "src-tauri/src/service/rdp/tests/mapping/create.rs",
            "src-tauri/src/service/rdp/tests/mapping/write.rs",
            "crates/ashell-rdp/drive_ready_darwin.go",
            "crates/ashell-rdp/file_clipboard_native.go",
            "crates/ashell-rdp/mapping_wire.go",
            "crates/ashell-rdp/mapping_write.go",
            "crates/ashell-rdp/mapping_write_test.go",
            "crates/ashell-rdp/testdata/cursor_test.c",
            "crates/ashell-rdp/testdata/drive_ready_test.c",
            "crates/ashell-rdp/testdata/drive_status_test.c",
            "crates/ashell-rdp/testdata/file_clipboard_test.c",
            "crates/ashell-rdp/testdata/mapping_test.c",
            "src/utils/rdpDirectoryMapping.ts",
            "src/utils/__tests__/rdp-native-upload.test.mjs",
            "scripts/test-rdp-ui-pipe.mjs",
            "scripts/test-rdp-ui-login.mjs",
            "scripts/test-rdp-ui-login-test.mjs",
            "scripts/test-rdp-ui-loopback/file-handover.mjs",
            "scripts/rdp-acceptance/unix-peer.py",
        ):
            with self.subTest(name=name):
                path = self.repo/name
                path.unlink()
                try:
                    with self.assertRaises(ValueError) as error:
                        freeze.sources(self.repo)
                    self.assertEqual(str(error.exception), "missing required RDP source "+name)
                finally:
                    put(path)

    def test_missing_project_skill_prevents_sealing(self):
        (self.repo/"skills/ashell-cli/SKILL.md").unlink()
        with self.assertRaises(FileNotFoundError):
            self.create()
        self.assertFalse((self.dest/"baseline.json").exists())

    def test_sealed_link_and_extra_file(self):
        trusted = self.create()
        extra = self.dest/"source/.env"
        put(extra)
        with self.assertRaisesRegex(ValueError, "added"):
            freeze.verify(self.dest, trusted)
        extra.unlink()
        sealed = self.dest/"source"/self.extra
        sealed.unlink()
        sealed.hardlink_to(self.repo/self.extra)
        with self.assertRaisesRegex(ValueError, "hard-linked"):
            freeze.verify(self.dest, trusted)

    def test_change_during_copy(self):
        original = freeze.inventory

        def race(root, names, copy_to=None, *, offline_resources=False):
            rows = original(root, names, copy_to, offline_resources=offline_resources)
            if copy_to == self.dest/"source":
                put(self.repo/"scripts/test-rdp-tauri/feature-future.mjs")
            return rows

        with patch.object(freeze, "inventory", race), self.assertRaisesRegex(ValueError, "live source added"):
            self.create()
        self.assertFalse((self.dest/"baseline.json").exists())
        with self.assertRaises(FileExistsError):
            self.create()

    def test_paths_and_reparse(self):
        for name in ("../escape", "/absolute", "C:/file", "a\\b", "file:stream", "a//b", "e\u0301.ts"):
            with self.assertRaises(ValueError):
                freeze.canonical([name])
        with self.assertRaises(ValueError):
            freeze.canonical(["A.ts", "a.ts"])
        entry = SimpleNamespace(st_mode=stat.S_IFDIR, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
        with patch.object(Path, "lstat", return_value=entry), self.assertRaises(ValueError):
            freeze.info(self.repo)

    def test_hardlink_rejected(self):
        (self.repo/"src/alias.ts").hardlink_to(self.repo/self.extra)
        with self.assertRaisesRegex(ValueError, "hard-linked"):
            self.create()

    def test_directory_link_rejected(self):
        try:
            (self.repo/"src/escape").symlink_to(self.tools, target_is_directory=True)
        except OSError:
            self.skipTest("directory symlink creation unavailable")
        with self.assertRaisesRegex(ValueError, "link"):
            self.create()


if __name__ == "__main__":
    unittest.main()
