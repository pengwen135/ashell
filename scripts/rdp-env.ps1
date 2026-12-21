# Load in a dedicated PowerShell session. No persistent environment changes.
& {
    $root = 'D:\tools\ashell-rdp-build'
    foreach ($file in @('rust\bin\cargo.exe', 'rust\bin\rustc.exe',
        'bindgen\wasm-bindgen.exe', 'ucrt64\bin\gcc.exe', 'ucrt64\bin\pkg-config.exe')) {
        if (!(Test-Path -LiteralPath "$root\$file" -PathType Leaf)) {
            throw "Missing tool: $root\$file"
        }
    }

    # cc1 needs the UCRT64 libwinpthread DLL before Rust's copy.
    $bins = @("$root\sdk\bin", "$root\ucrt64\bin", "$root\rust\bin", "$root\bindgen")
    $env:Path = ($bins + @($env:Path -split ';' | Where-Object { $_ -and $_ -notin $bins })) -join ';'
    $env:TEMP = $env:TMP = "$root\tmp"
    $env:CARGO_HOME = "$root\cargo"
    $env:CARGO_TARGET_DIR = "$root\target"
    $env:WASM_BINDGEN = "$root\bindgen\wasm-bindgen.exe"
    $env:GOPATH = "$root\go"
    $env:GOCACHE = "$root\go-cache"
    $env:GOMODCACHE = "$root\go\pkg\mod"
    $env:CGO_ENABLED = '1'
    $env:CC = 'gcc'
    $env:CXX = 'g++'
    $env:CGO_CFLAGS = '-O2 -g -D__STDC_NO_THREADS__=1'
    $env:PKG_CONFIG = "$root\ucrt64\bin\pkg-config.exe"
    $env:PKG_CONFIG_PATH = "$root\sdk\lib\pkgconfig"
    $env:PKG_CONFIG_LIBDIR = "$root\ucrt64\lib\pkgconfig;$root\ucrt64\share\pkgconfig"
    $env:SSL_CERT_FILE = "$root\ucrt64\etc\ssl\certs\ca-bundle.crt"
    if (!(Test-Path "$root\sdk\lib\pkgconfig\freerdp-client3.pc")) {
        Write-Warning 'FreeRDP SDK unavailable. Rust tools are ready.'
    }
}
