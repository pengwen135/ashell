"""Offline test of the packaged WinPR backend. Compile for the target, even under emulated Python."""
import argparse
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

STAGE = Path(__file__).with_name("rdp-stage.py")
api = runpy.run_path(str(STAGE))
WIN, MAC = api["WIN"], api["MAC"]

SOURCE = r"""
#include <stdio.h>
#include <string.h>
#include <winpr/sspi.h>
#include <winpr/ssl.h>
#include <winpr/custom-crypto.h>
#include <openssl/provider.h>
#include <openssl/ssl.h>
#ifdef ASHELL_PROBE_RDPGFX
#include <freerdp/client/channels.h>
#include <freerdp/gdi/gfx.h>
#if ASHELL_GFX_V1 != 1 || ASHELL_GFX_RECOVERY_V1 != 1 || ASHELL_GFX_DAMAGE_V1 != 1
#error Expected the patched FreeRDP SDK
#endif
#endif

#define CHECK(test) do { if (!(test)) { fprintf(stderr, "Runtime check failed: %s\n", #test); return 1; } } while (0)

int main(void) {
#ifdef ASHELL_PROBE_RDPGFX
    CHECK(freerdp_channels_load_static_addin_entry("rdpgfx", NULL, NULL,
                                                  FREERDP_ADDIN_CHANNEL_DYNAMIC));
    CHECK(!ashell_gfx_recovered(NULL));
    CHECK(ashell_gfx_damage_generation(NULL) == 0);
    puts("Verified built-in RDPGFX client entry and recovery query");
    /* A machine without Media Foundation or a hardware device must still load this SDK. */
    for (unsigned attempt = 0; attempt < 2; attempt++) {
        const UINT32 caps = ashell_gfx_probe();
        CHECK(!(caps & ~7u));
        CHECK(!(caps & 2u) || (caps & 1u));
        CHECK(!(caps & 4u) || (caps & 1u));
        printf("AVC capability probe: 0x%x\n", (unsigned)caps);
    }
#endif
    CHECK(winpr_InitializeSSL(WINPR_SSL_INIT_DEFAULT));
    CHECK(OPENSSL_version_major() == OPENSSL_VERSION_MAJOR);
    CHECK(OPENSSL_version_minor() == OPENSSL_VERSION_MINOR);
    CHECK(OPENSSL_version_patch() == OPENSSL_VERSION_PATCH);
    CHECK(OSSL_PROVIDER_available(NULL, "default"));
    SSL_CTX *tls = SSL_CTX_new(TLS_client_method());
    CHECK(tls);
    SSL_CTX_free(tls);
    SecurityFunctionTableW *table = InitSecurityInterfaceExW(0);
    CHECK(table && table->InitializeSecurityContextW && table->AcquireCredentialsHandleW);
#ifdef _WIN32
    /* Compare dispatch addresses only. Never call any credential function. */
    SecurityFunctionTableW *system_table = InitSecurityInterfaceW();
    CHECK(system_table && table->InitializeSecurityContextW == system_table->InitializeSecurityContextW);
    CHECK(table->AcquireCredentialsHandleW == system_table->AcquireCredentialsHandleW);
    puts("Verified native Windows SSPI");
    wchar_t path[32768];
    DWORD n = GetFullPathNameW(L"ossl-modules\\legacy.dll", 32768, path, NULL);
    CHECK(n && n < 32768 && GetModuleHandleW(path));
#else
    EVP_MD *md = EVP_MD_fetch(NULL, "MD4", "provider=legacy");
    CHECK(md);
    EVP_MD_free(md);
#endif
    CHECK(OSSL_PROVIDER_available(NULL, "legacy"));
    /* FreeRDP core/license.c uses this primitive independently of SSPI. */
    const BYTE synthetic[16] = {0};
    WINPR_RC4_CTX *ctx = winpr_RC4_New(synthetic, sizeof(synthetic));
    CHECK(ctx);
    winpr_RC4_Free(ctx);
    puts("Verified TLS context, default/legacy providers and licensing primitive");
    return 0;
}
"""


def probe(stage, sdk, deps, cross):
    mode = "inspect-arm64" if cross else "check"
    subprocess.run([sys.executable, STAGE, mode, stage], check=True)
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        folder = base / "MacOS" if MAC else base
        folder.mkdir(exist_ok=True)
        src = base / "probe.c"
        src.write_text(SOURCE, encoding="ascii")
        binary = folder / ("probe" + api["EXE"])
        flags = []
        graphics = []
        if WIN:
            for name in [*api["windows_dlls"]("aarch64" if cross else api["ARCH"]), api["PROVIDER"]]:
                (folder / name).parent.mkdir(exist_ok=True)
                shutil.copyfile(stage / name, folder / name)
            flags = ["-D__STDC_NO_THREADS__=1", "-lsecur32"]
            if not cross and api["ARCH"] == "x86_64":
                graphics = ["-DASHELL_PROBE_RDPGFX", "-I" + str(sdk / "include/freerdp3"),
                            "-lfreerdp-client3", "-lfreerdp3"]
        else:
            shutil.copytree(stage / "rdp-lib", base / ("Frameworks" if MAC else "rdp-lib"))
            flags = ["-Wl,-headerpad_max_install_names"] if MAC else ["-Wl,-rpath,$ORIGIN/rdp-lib"]
        subprocess.run([os.environ.get("CC", "cc"), src, "-o", binary,
                        "-I" + str(sdk / "include/winpr3"), "-I" + str(deps / "include"),
                        "-L" + str(sdk / "lib"), "-L" + str(deps / "lib"), *graphics,
                        "-lwinpr3", "-lssl", "-lcrypto", *flags], check=True)
        api["machine"](binary, "aarch64" if cross else api["ARCH"])
        if cross:
            print("Cross-compiled probe only. Native ARM64 runtime still required.")
            return
        if MAC:
            refs = subprocess.check_output(["otool", "-L", binary], text=True).splitlines()[1:]
            for line in refs:
                ref = line.strip().split(" (compatibility")[0]
                name = Path(ref).name
                if (base / "Frameworks" / name).is_file():
                    subprocess.run(["install_name_tool", "-change", ref,
                                    "@loader_path/../Frameworks/" + name, binary], check=True)
            subprocess.run(["codesign", "--force", "--sign", "-", binary], check=True)
        env = api["clean_env"](folder)
        if not WIN:
            # No fallback to a host or SDK provider on Unix.
            empty = base / "empty"
            empty.mkdir()
            env["OPENSSL_MODULES"] = str(empty)
        subprocess.run([binary], cwd=folder, env=env, stdin=subprocess.DEVNULL, timeout=15, check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("stage", type=Path)
    parser.add_argument("--sdk", type=Path, required=True)
    parser.add_argument("--deps", type=Path, required=True)
    parser.add_argument("--cross-arm64", action="store_true")
    args = parser.parse_args()
    probe(args.stage.resolve(), args.sdk.resolve(), args.deps.resolve(), args.cross_arm64)
