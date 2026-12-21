"""Synthetic fixtures. Never invoke a compiler, loader, signing tool or test peer."""
import os
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import Mock, patch


peer = runpy.run_path(str(Path(__file__).with_name("unix-peer.py")))


@unittest.skipUnless(os.name == "posix", "Unix fixtures")
class PeerTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="/tmp", prefix="peer-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.repo, self.sdk, self.work = [self.root/name for name in ("repo", "sdk", "work")]
        self.repo.mkdir()
        (self.sdk/"lib/pkgconfig").mkdir(parents=True)

    def test_work_is_private_and_new(self):
        create = peer["paths"]
        for bad in (self.repo/"out", self.sdk/"out", Path("relative")):
            with self.assertRaises(ValueError):
                create(self.repo, self.sdk, bad)
        create(self.repo, self.sdk, self.work)
        self.assertEqual(self.work.stat().st_mode & 0o077, 0)
        with self.assertRaises(FileExistsError):
            create(self.repo, self.sdk, self.work)

    def test_inputs_and_link_boundaries(self):
        with self.assertRaises(ValueError):
            peer["sources"](self.repo)
        for name in ("go.mod", "native.go", "bridge.c", "shared_unix.go", "shared_unix_test.go"):
            (self.repo/name).write_bytes(b"source")
        before = peer["sources"](self.repo)
        (self.repo/"future.go").write_bytes(b"new")
        self.assertNotEqual(peer["sources"](self.repo), before)
        lib = self.sdk/"lib"
        (lib/"real").write_bytes(b"fixture")
        (lib/"alias").symlink_to("real")
        self.assertEqual(peer["sdk_file"](lib, lib/"alias"), lib/"real")
        (lib/"outside").symlink_to(self.repo/"native.go")
        with self.assertRaises(ValueError):
            peer["sdk_file"](lib, lib/"outside")
        (self.repo/"linked.go").symlink_to("native.go")
        with self.assertRaises(ValueError):
            peer["sources"](self.repo)

    def test_environment_and_wrong_version(self):
        env = peer["environment"](self.work, self.sdk, False, "/usr/bin:/bin")
        self.assertEqual(env["PKG_CONFIG_LIBDIR"], str(self.sdk/"lib/pkgconfig"))
        self.assertTrue(all(env[k] == "off" for k in ("GOPROXY", "GOSUMDB", "GOENV", "GOWORK")))
        self.assertFalse({"LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"} & env.keys())
        (self.sdk/"lib/pkgconfig/freerdp-client3.pc").write_bytes(b"fixture")
        with self.assertRaisesRegex(ValueError, "SDK version"):
            peer["sdk_inputs"](self.sdk, False, {}, lambda *args: "3.34.0")

    def fixture(self, mac):
        folder = self.root/("MacOS" if mac else "bin")
        folder.mkdir()
        binary = folder/"rdp-peer.test"
        binary.write_bytes(b"fixture")
        inputs = {}
        for stem in peer["LIBS"]:
            name = "lib"+stem+(".dylib" if mac else ".so")
            path = self.sdk/"lib"/name
            path.write_bytes(stem.encode())
            inputs["lib/"+name] = peer["sha"](path)

        def package(exe, sdk):
            libs = exe.parent/"rdp-lib"
            libs.mkdir()
            for name in inputs:
                (libs/Path(name).name).write_bytes((sdk/name).read_bytes())

        def output(tool, option, item):
            if option == "--print-needed":
                return "libc.so.6"
            return "$ORIGIN/rdp-lib" if item == binary else "$ORIGIN"

        build = dict(MAC=mac, unix_runtime=package, run=Mock(), output=output)
        api = dict(machine=Mock(), unix_closure=Mock())
        return binary, build, api, inputs

    def test_layouts(self):
        for mac in (False, True):
            binary, build, api, inputs = self.fixture(mac)
            libs, origins = peer["layout"](binary, self.sdk, build, api, inputs)
            self.assertEqual(origins, inputs)
            api["unix_closure"].assert_called_once_with(binary)
            if mac:
                self.assertEqual(libs, self.root/"Frameworks")
                self.assertFalse((binary.parent/"rdp-lib").exists())
                for item in [binary, *libs.iterdir()]:
                    build["run"].assert_any_call("codesign", "--verify", "--strict", item)
            else:
                self.assertEqual(libs, binary.parent/"rdp-lib")
                build["run"].assert_called_once_with("patchelf", "--set-rpath", "$ORIGIN/rdp-lib", binary)

    def test_wrong_runtime_and_machine(self):
        binary, build, api, inputs = self.fixture(False)
        api["machine"].side_effect = SystemExit("wrong architecture")
        with self.assertRaises(SystemExit):
            peer["layout"](binary, self.sdk, build, api, inputs)
        api["machine"].side_effect = None
        inputs["lib/libwinpr3.so"] = "0"*64
        with self.assertRaisesRegex(ValueError, "SDK runtime mismatch"):
            peer["layout"](binary, self.sdk, build, api, inputs)
        api["unix_closure"].assert_not_called()

    def test_empty_environment_and_exact_case(self):
        binary = self.root/"peer"
        with patch("subprocess.check_output", return_value="TestUnixSharedPipePeer\n") as output:
            peer["check_peer"](binary)
            self.assertEqual(output.call_args.kwargs["env"], {})
            self.assertEqual(output.call_args.args[0], [binary, "-test.list=^TestUnixSharedPipePeer$"])
            for bad in ("", "AnotherTest\n", "TestUnixSharedPipePeer\nAnotherTest\n"):
                output.return_value = bad
                with self.assertRaises(ValueError):
                    peer["check_peer"](binary)


if __name__ == "__main__":
    unittest.main()
