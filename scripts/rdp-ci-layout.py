"""Test Tauri resource mappings and desktop dependency overrides, not final packages."""
import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location("rdp_stage", Path(__file__).with_name("rdp-stage.py"))
stage = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(stage)
TAURI = stage.TAURI
SKILL = "resources/agent/skills/ashell-cli/SKILL.md"
PROVIDER = "ossl-modules/legacy.dll"


class DesktopPaths(unittest.TestCase):
    def layout(self, arch, platform, runtime):
        win = platform == "pc-windows-msvc"
        target = f"{arch}-{platform}"
        suffix = ".exe" if win else ""
        helper = "ashell-rdp" + suffix
        files = [helper, *runtime, "rdp-licenses/FreeRDP-WinPR.txt"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            payload = root / "stage"
            dest = root / "src-tauri"
            dest.mkdir()
            shutil.copyfile(TAURI / "tauri.windows.conf.json", dest / "tauri.windows.conf.json")
            for name in [*files, "rdp-manifest.json"]:
                path = payload / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(name)
            # Exercise the production mapping and file-copy code with file-name fixtures.
            with patch.multiple(stage, TAURI=dest, TARGET=target, ARCH=arch, EXE=suffix,
                                HELPER=helper, WIN=win, MAC=platform == "apple-darwin"), \
                    patch.object(stage, "validate", return_value=files):
                stage.desktop(payload)
            config = json.loads((dest / "tauri.rdp.generated.json").read_text())
            bundle = config["bundle"]
            if win or platform == "apple-darwin":
                self.assertNotIn("linux", bundle)
            self.assertEqual(bundle["externalBin"], ["binaries/app-ai", "binaries/ashell-rdp"])
            self.assertEqual((dest / f"binaries/ashell-rdp-{target}{suffix}").read_text(), helper)
            self.assertFalse((dest / "resources/rdp" / helper).exists())
            for name in [*files[1:], "rdp-manifest.json"]:
                self.assertEqual((dest / "resources/rdp" / name).read_text(), name)
            self.assertIn(SKILL, bundle["resources"])
            for name in ["rdp-manifest.json", "rdp-licenses/FreeRDP-WinPR.txt"]:
                self.assertIn("resources/rdp/" + name, bundle["resources"])
            return bundle

    def test_windows(self):
        for arch, suffix in [("x86_64", "x64"), ("aarch64", "arm64")]:
            with self.subTest(arch=arch):
                runtime = ["libfreerdp3.dll", "libfreerdp-client3.dll", "libwinpr3.dll",
                           f"libcrypto-4-{suffix}.dll", f"libssl-4-{suffix}.dll", "libz-1.dll", PROVIDER]
                mapping = self.layout(arch, "pc-windows-msvc", runtime)["resources"]
                for name in runtime:
                    self.assertEqual(mapping["resources/rdp/" + name], name)
                for name in ["conpty.dll", "OpenConsole.exe"]:
                    self.assertEqual(mapping["resources/conpty/bin/" + name], name)
                    with patch.object(stage, "WIN", True):
                        stage.machine(TAURI / "resources/conpty" / arch / name, arch)
                for name in ["winpty.dll", "winpty-agent.exe"]:
                    self.assertEqual(mapping["resources/winpty/bin/" + name],
                                     name if arch == "x86_64" else None)

    def test_unix(self):
        for arch in ["x86_64", "aarch64"]:
            with self.subTest(arch=arch, os="macOS"):
                libs = ["rdp-lib/libwinpr3.3.dylib", "rdp-lib/libcrypto.3.dylib"]
                bundle = self.layout(arch, "apple-darwin", libs)
                self.assertCountEqual(bundle["macOS"]["frameworks"], ["resources/rdp/" + n for n in libs])
            with self.subTest(arch=arch, os="Linux"):
                libs = ["rdp-lib/libwinpr3.so.3", "rdp-lib/libcrypto.so.3"]
                bundle = self.layout(arch, "unknown-linux-gnu", libs)
                expected = {
                    "deb": ["ca-certificates", "libx11-6", "libxext6"],
                    "rpm": ["ca-certificates", "libX11.so.6()(64bit)", "libXext.so.6()(64bit)"],
                }
                for kind, dependencies in expected.items():
                    self.assertEqual(bundle["linux"][kind]["files"], {
                        "/usr/lib/ashell-rdp/" + Path(n).name: "resources/rdp/" + n for n in libs})
                    self.assertCountEqual(bundle["linux"][kind]["depends"], dependencies)

    def test_linux_base_dependencies_not_shadowed(self):
        # JSON Merge Patch replaces arrays. Reconcile new base entries before staging.
        for name in ("tauri.conf.json", "tauri.linux.conf.json"):
            path = TAURI / name
            if name == "tauri.linux.conf.json" and not path.exists():
                continue
            linux = json.loads(path.read_text(encoding="utf-8")).get("bundle", {}).get("linux", {})
            for kind in ("deb", "rpm"):
                with self.subTest(config=name, package=kind):
                    self.assertFalse(linux.get(kind, {}).get("depends"))


if __name__ == "__main__":
    unittest.main()
