"""Build a test-only variant of a pinned isolated Windows proxy fixture."""
import difflib
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys

from interruption import fixture
from run import BASE, TOOLS, check, digest

ADAPTER = r"""
// Test harness only. The process cwd is a fresh private runtime.
fn storage_fault_112() -> io::Error {
    let err = io::Error::from_raw_os_error(112);
    std::fs::write("fault.hit", err.raw_os_error().unwrap().to_string()).unwrap();
    // Bounded observation window. No network or shared synchronization.
    for _ in 0..500 {
        if std::path::Path::new("fault.release").exists() { break; }
        std::thread::sleep(Duration::from_millis(10));
    }
    err
}

async fn fixture_upload(file: &mut File, data: &[u8], written: &mut usize) -> io::Result<()> {
    if *written >= 1048576 && std::path::Path::new("fault.upload").exists() {
        file.flush().await?;
        return Err(storage_fault_112());
    }
    file.write_all(data).await?;
    *written += data.len();
    Ok(())
}

fn fixture_zip(out: &mut impl io::Write, data: &[u8], written: &mut usize) -> io::Result<()> {
    if *written >= 1048576 && std::path::Path::new("fault.zip").exists() {
        return Err(storage_fault_112());
    }
    out.write_all(data)?;
    *written += data.len();
    Ok(())
}
"""

EDITS = {
    "files.rs": [
        ("let mut stream = body.into_data_stream();",
         "let mut fixture_written = 0;\n        let mut stream = body.into_data_stream();"),
        ("file.write_all(&bytes).await", "fixture_upload(&mut file, &bytes, &mut fixture_written).await"),
    ],
    "files/snapshot.rs": [
        ("let mut zip = ZipWriter::new(out);",
         "let mut fixture_written = 0;\n    let mut zip = ZipWriter::new(out);"),
        ("zip.write_all(&buffer[..n])", "super::fixture_zip(&mut zip, &buffer[..n], &mut fixture_written)"),
    ],
}


def instrument(work):
    delta = []
    for name, edits in EDITS.items():
        path = work/"src-tauri/src/service/rdp"/name
        original = path.read_bytes().decode()
        nl = "\r\n" if "\r\n" in original else "\n"
        text = original
        for old, new in edits:
            check(text.count(old) == 1, "unexpected write site "+name)
            text = text.replace(old, new.replace("\n", nl))
        if name == "files.rs":
            text += ADAPTER.replace("\n", nl)
        path.write_bytes(text.encode())
        delta.extend(difflib.unified_diff(original.splitlines(True), text.splitlines(True),
                                         "control/"+name, "fault/"+name))
    (work/"storage-fault.diff").write_bytes("".join(delta).encode())


def main():
    check(sys.platform == "win32" and BASE.resolve() == BASE and len(sys.argv) == 3,
          "Windows only: build name and trusted fixture SHA-256 required")
    source, _ = fixture(sys.argv[1:], building_fault=True)
    data = (source/"fixture.json").read_bytes()
    check(hashlib.sha256(data).hexdigest() == sys.argv[2], "control changed")
    original = json.loads(data)["files"]
    check("storage-fault.diff" not in original, "expected non-injected control")
    work = BASE/("ops-proxy-"+secrets.token_hex(4))
    work.mkdir(mode=0o700)
    print("private build", work, flush=True)
    check(shutil.disk_usage(work).free > 16*1024**3, "insufficient build headroom")
    for k, sha in original.items():
        if k.startswith(("target/", "cargo/registry/src/")):
            continue
        dest = work/k
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source/k, dest)
        check(digest(dest) == sha, "copied input "+k)
    (work/"control.json").write_bytes(data)
    check(digest(work/"control.json") == sys.argv[2], "control changed")
    shutil.copyfile(__file__, work/"storage-fault-build.py")
    shutil.copytree(source/"cargo/registry/index", work/"cargo/registry/index")
    instrument(work)
    inputs = {k: digest(work/k) for k in original
              if not k.startswith(("target/", "cargo/registry/src/"))}
    for k in ("control.json", "storage-fault-build.py", "storage-fault.diff"):
        inputs[k] = digest(work/k)
    (work/"storage-inputs.json").write_bytes((json.dumps(inputs, indent=2)+"\n").encode())
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR")}
    tmp = work/"tmp"
    tmp.mkdir()
    env.update({k: str(tmp) for k in ("USERPROFILE","HOME","APPDATA","LOCALAPPDATA","TMP","TEMP")})
    env.update(PATH=os.pathsep.join(map(str, (TOOLS/"ucrt64/bin", TOOLS/"rust/bin",
                                               Path(env["SystemRoot"])/"System32", env["SystemRoot"]))),
               PATHEXT=".COM;.EXE;.BAT;.CMD", ComSpec=str(Path(env["SystemRoot"])/"System32/cmd.exe"),
               CARGO_HOME=str(work/"cargo"), CARGO_TARGET_DIR=str(work/"target"),
               CARGO_NET_OFFLINE="true", CARGO_PROFILE_DEV_DEBUG="0", CARGO_INCREMENTAL="0",
               CMAKE_BUILD_PARALLEL_LEVEL="3", RAYON_NUM_THREADS="3")
    cargo = str(TOOLS/"rust/bin/cargo.exe")
    with (work/"build.log").open("xb") as log:
        def run(*cmd):
            subprocess.run(cmd, cwd=work/"src-tauri", env=env, stdout=log,
                           stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, check=True)
        run(str(TOOLS/"rust/bin/rustc.exe"), "-vV")
        run(cargo, "-V")
        run(str(TOOLS/"ucrt64/bin/gcc.exe"), "-dumpfullversion")
        run(cargo, "tree", "--offline", "--locked", "--no-default-features", "--features",
            "server", "-i", "winpty-rs")
        crate, = (work/"cargo/registry/src").glob("*/winpty-rs-1.0.8")
        sdk = crate/"target/debug"
        sdk.mkdir(parents=True)
        for filename in ("conpty.dll","conpty.lib","OpenConsole.exe"):
            lib = sdk/filename
            shutil.copyfile(source/lib.relative_to(work), lib)
            check(digest(lib) == original[lib.relative_to(work).as_posix()], "private ConPTY")
        run(cargo, "build", "--config", "profile.dev.package.'sha2@0.11.3'.opt-level=3",
            "--offline", "--locked", "--no-default-features", "--features", "server",
            "--bin", "ui-router", "-j", "3")
    files = {k: digest(work/k) for k in original}
    changed = {k for k in files if files[k] != original[k]}
    check(changed == {"target/debug/ui-router.exe", *("src-tauri/src/service/rdp/"+p for p in EDITS)},
          "unexpected build delta")
    for k, sha in inputs.items():
        check(digest(work/k) == sha, "input changed during build: "+k)
        files[k] = sha
    files["storage-inputs.json"] = digest(work/"storage-inputs.json")
    manifest = work/"fixture.json"
    manifest.write_bytes((json.dumps(dict(format=1, files=files), indent=2)+"\n").encode())
    # The first build digest identifies the output, as it does for build.ps1.
    print("fixture", work.name, digest(manifest), "host", files["target/debug/ui-router.exe"])
    print("verified control", source.name, len(original), "inputs", sys.argv[2])


if __name__ == "__main__":
    main()
