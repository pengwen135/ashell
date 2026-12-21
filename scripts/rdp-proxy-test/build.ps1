# Optional target reuse is restricted to a previous exclusive proxy build.
param([ValidatePattern('^ops-proxy-[0-9a-f]{8}$')][string]$Previous)
$ErrorActionPreference = 'Stop'
$env:CARGO_NET_OFFLINE = 'true'
$base = 'D:\tools\ashell-rdp-build'
# Set RDP_PROXY_TMP for all entries to keep the offline tool cache read-only.
$outputRoot = if ($env:RDP_PROXY_TMP) { $env:RDP_PROXY_TMP } else { $base }
$rootItem = Get-Item -LiteralPath $outputRoot
$repo = (Get-Item -LiteralPath "$PSScriptRoot\..\..").FullName
if ($outputRoot -notmatch '^[a-z]:[\\/]' -or !$rootItem.PSIsContainer -or
    ($rootItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
    $rootItem.FullName -eq $repo -or $rootItem.FullName.StartsWith("$repo\", [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Expected a private local proxy workspace outside the repository'
}
$work = New-Item -ItemType Directory -Path "$outputRoot\ops-proxy-$([guid]::NewGuid().ToString('N').Substring(0,8))"
Write-Output $work.FullName
$env:TEMP = $env:TMP = (New-Item -ItemType Directory -Path "$work\tmp").FullName
node "$PSScriptRoot\build.mjs" $work.FullName
if ($LASTEXITCODE) { throw 'Snapshot failed' }
$env:CARGO_HOME = "$work\cargo"
$env:CARGO_TARGET_DIR = "$work\target"
$inputs = "$base\cargo"
if ($Previous) {
    $inputs = "$outputRoot\$Previous\cargo"
    $env:CARGO_TARGET_DIR = "$outputRoot\$Previous\target"
}
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$env:PATH = "$base\ucrt64\bin;$base\rust\bin;$env:PATH"
foreach ($part in 'index','cache') {
    robocopy "$inputs\registry\$part" "$work\cargo\registry\$part" /E /R:0 /W:0 /NP /NFL /NDL /NJH /NJS
    if ($LASTEXITCODE -ge 8) { throw 'Offline crate copy failed' }
}
Set-Location "$work\src-tauri"
# winpty-rs expects the ConPTY SDK under its own extracted crate, even for server.
# Populate that private location before build.rs runs so NuGet is never invoked.
cargo tree --offline --locked --no-default-features --features server -i winpty-rs > "$work\tree.log"
if ($LASTEXITCODE) { throw 'Missing offline inputs' }
$crate = @(Get-ChildItem "$work\cargo\registry\src\*\winpty-rs-1.0.8" -Directory)
if ($crate.Count -ne 1) { throw 'Expected locked winpty-rs' }
$dest = New-Item -ItemType Directory -Force -Path "$($crate[0].FullName)\target\debug"
$sdk = "$inputs\registry\src\$($crate[0].Parent.Name)\winpty-rs-1.0.8\target\debug"
foreach ($name in 'conpty.dll','OpenConsole.exe') {
    $binary = "$work\src-tauri\resources\conpty\x86_64\$name"
    if ((Get-FileHash $binary).Hash -ne (Get-FileHash "$sdk\$name").Hash) { throw 'ConPTY version mismatch' }
    Copy-Item -LiteralPath $binary -Destination $dest.FullName
}
if ((Get-FileHash "$sdk\conpty.lib").Hash -ne '6486D242E32CE361480DD7EFC84EDA39423007FAC53A9923F218A620F013CC1E') {
    throw 'Unexpected ConPTY import library'
}
Copy-Item -LiteralPath "$sdk\conpty.lib" -Destination $dest.FullName
# Keep control and storage-fault-build.py on the same dev profile.
cargo build --config "profile.dev.package.'sha2@0.11.3'.opt-level=3" --locked --offline --no-default-features --features server --bin ui-router -j 4 *> "$work\build.log"
if ($LASTEXITCODE) { throw 'Check isolated build.log' }
if ($Previous) {
    $out = New-Item -ItemType Directory -Force -Path "$work\target\debug"
    foreach ($name in 'ui-router.exe','conpty.dll','winpty.dll') {
        Copy-Item -LiteralPath "$env:CARGO_TARGET_DIR\debug\$name" -Destination $out.FullName
    }
}
node "$PSScriptRoot\build.mjs" $work.FullName --manifest
if ($LASTEXITCODE) { throw 'Fixture digest failed' }
