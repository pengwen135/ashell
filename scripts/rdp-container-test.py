"""Local regression checks for the headless gate. No Docker daemon required."""
from pathlib import Path
import hashlib
import runpy
import unittest
from subprocess import CompletedProcess

api = runpy.run_path(str(Path(__file__).with_name("rdp-container.py")))
check_http, check_libs = api["verify_http"], api["verify_libs"]


class ContainerGate(unittest.TestCase):
    def test_wasm(self):
        body = b"\0asm\x01\0\0\0"
        sha = hashlib.sha256(body).hexdigest()
        header = b"  HTTP/1.1 200 OK\r\n  content-type: application/wasm\r\n"
        check_http(header, body, sha)
        for h, data in [(header.replace(b"200", b"404"), body),
                        (b"HTTP/1.1 302 Found\n" + header, body),
                        (header.replace(b"application/wasm", b"text/html"), body),
                        (header, body + b"x"), (header, b"<html>")]:
            with self.assertRaises(RuntimeError):
                check_http(h, data, sha)

    def test_musl(self):
        for arch in api["ARCHES"].values():
            data = (f"/lib/ld-musl-{arch}.so.1 (0x1000)\n"
                    " libwinpr3.so.3 => /app/rdp-lib/libwinpr3.so.3 (0x2000)\n"
                    " libcrypto.so.3 => /app/rdp-lib/libcrypto.so.3 (0x3000)\n").encode()
            expected = {"libwinpr3.so.3", "libcrypto.so.3"}
            check_libs(data, expected)
            for bad in (data.replace(b"/app/rdp-lib", b"/usr/lib"), data.split(b" libcrypto")[0],
                        data + b"Error relocating helper", data + b"/usr/lib/libvulkan.so.1",
                        data + b" libX11.so.6 => /usr/lib/libX11.so.6"):
                with self.assertRaises(RuntimeError):
                    check_libs(bad, expected)

    def test_failure_cleanup(self):
        for archive in [False, True]:
            calls = []
            cid = "a" * 64

            def failed_start(*args):
                calls.append(args)
                if args[0] == "start":
                    raise RuntimeError("start failed")
                return CompletedProcess(args, 0, stdout=cid.encode())

            with self.assertRaisesRegex(RuntimeError, "start failed"):
                api["test_container"](failed_start, "fixture", "linux/amd64", Path("/fixture"), archive)
            self.assertEqual(calls[-1], ("rm", "-f", "-v", cid))
            for option in ("--network=none", "--read-only", "--pull=never", "--cap-drop=ALL"):
                self.assertIn(option, calls[0])
            self.assertEqual(calls[0].count("--tmpfs"), 3)
            self.assertEqual("--mount" in calls[0], archive)


if __name__ == "__main__":
    unittest.main()
