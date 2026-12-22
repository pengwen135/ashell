param(
    [Parameter(Mandatory)][string]$OutputParent,
    [Parameter(Mandatory)][string]$Baseline,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$BaselineSha256,
    [ValidateSet('Browser','Desktop','Bench','All')][string]$Suite = 'Browser',
    [switch]$NegativeLoopback,
    [switch]$Files
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$repo = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '../..')).FullName
$parent = Get-Item -LiteralPath $OutputParent
if (!$IsWindows -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -or !$parent.PSIsContainer) {
    throw 'Windows x64, PowerShell 7 and an existing physical output directory are required.'
}
for ($item = $parent; $null -ne $item; $item = $item.Parent) {
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Output must use a physical directory.' }
}
$parentPath = $parent.FullName.TrimEnd('\')
foreach ($protected in @($repo, 'D:\tools', 'D:\qa-rdp-4b675f85', 'D:\q2-387a28a4', $Baseline)) {
    $protectedPath = [IO.Path]::GetFullPath($protected).TrimEnd('\')
    if ($parentPath.Equals($protectedPath,'OrdinalIgnoreCase') -or
        $parentPath.StartsWith($protectedPath+'\','OrdinalIgnoreCase')) { throw 'Use a separate acceptance output directory.' }
}
$batch = Join-Path $parent.FullName ("rdp-regression-" + [guid]::NewGuid().ToString('N').Substring(0,12))
New-Item -Path $batch -ItemType Directory | Out-Null
$results = [System.Collections.Generic.List[object]]::new()
function Invoke-Case([string]$Name, [string]$Command, [string[]]$Arguments) {
    $log = Join-Path $batch "$Name.log"
    try {
        & $Command @Arguments *> $log
        $code = $LASTEXITCODE
    } catch {
        $_ | Out-String | Add-Content -LiteralPath $log
        $code = 1
    }
    $results.Add([pscustomobject]@{ name = $Name; exit = $code; log = "$Name.log" })
    Write-Host "$Name exit $code"
    return ($code -eq 0)
}
function Record-Skip([string]$Name, [string]$Reason) {
    $results.Add([pscustomobject]@{ name = $Name; exit = $null; omitted = $Reason })
}

$envNames = @('RDP_UI_TMP','RDP_BROWSER','RDP_TAURI_TMP','RDP_BENCH_TMP','RDP_ACCEPTANCE_BASE',
    'RDP_ACCEPTANCE_SHA256','TEMP','TMP','VITE_FS_WRITE_CACHE')
$savedEnv = @{}
foreach ($name in $envNames) { $savedEnv[$name] = [Environment]::GetEnvironmentVariable($name,'Process') }
Push-Location $repo
try {
    $env:RDP_UI_TMP = $env:RDP_BENCH_TMP = $env:TEMP = $env:TMP = $batch
    $env:VITE_FS_WRITE_CACHE = '0'
    $env:RDP_ACCEPTANCE_BASE = $Baseline
    $env:RDP_ACCEPTANCE_SHA256 = $BaselineSha256
    if (!(Invoke-Case 'freeze' 'python' @('-I','-B','scripts/rdp-acceptance/freeze.py','verify',
        $Baseline,$BaselineSha256,'--current','--resources'))) { throw 'Freeze verification failed.' }
    if (!(Invoke-Case 'wasm' 'python' @('-I','-B','scripts/rdp-acceptance/wasm.py'))) { throw 'Wasm input verification failed.' }
    $null = Invoke-Case 'contract' 'node' @('--test','scripts/test-rdp-ui-contract-test.mjs')
    $null = Invoke-Case 'freeze-selftest' 'python' @('-I','-B','scripts/rdp-acceptance/test_freeze.py')
    if ($Suite -in 'Browser','All') {
        $browsers = [ordered]@{
            Chrome = 'C:/Program Files/Google/Chrome/Application/chrome.exe'
            Edge = 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'
        }
        $cases = [ordered]@{
            experience = @('--experience')
            direct = @('--experience','--saved')
            input = @('--input')
            cursor = @('--cursor')
            shortcuts = @('--shortcuts')
            legacy = @('--shortcuts','--old-capabilities')
            legacyPaste = @('--shortcuts','--legacy-paste-capability')
            axum = @('--axum')
            loop = @('--loopback','--strict-loopback')
            pasteLoop = @('--loopback','--strict-loopback','--paste-loopback')
        }
        if ($NegativeLoopback) {
            $cases['drive-denied'] = @('--loopback','--drive-denied')
            $cases['silent'] = @('--loopback','--silent')
        }
        if ($Files) {
            $cases['placement'] = @('--axum','--placement')
            $cases['files'] = @('--loopback','--files','--file-handover')
        }
        foreach ($browser in $browsers.Keys) {
            if (!(Test-Path -LiteralPath $browsers[$browser] -PathType Leaf)) {
                foreach ($case in $cases.Keys) { Record-Skip "$browser-$case" 'browser missing' }
                Record-Skip "$browser-wasm" 'browser missing'
                continue
            }
            $env:RDP_BROWSER = $browsers[$browser]
            $locale = @()
            if ($browser -eq 'Edge') { $locale = @('--en') }
            $null = Invoke-Case "$browser-wasm" 'node' @('scripts/test-rdp-web.mjs',$env:RDP_UI_WASM)
            foreach ($case in $cases.Keys) {
                if ($env:RDP_UI_PEER_BIN -and $case -in 'drive-denied','silent','files') {
                    Record-Skip "$browser-$case" 'display-only peer selected'
                    continue
                }
                $arguments = @('scripts/test-rdp-ui.mjs',$env:RDP_UI_WASM) + $cases[$case] + $locale
                $null = Invoke-Case "$browser-$case" 'node' $arguments
            }
        }
    }
    if ($Suite -in 'Desktop','All') {
        $env:RDP_TAURI_TMP = Join-Path $batch 'rdp-tauri-cycle'
        $null = Invoke-Case 'dx12-cycle' 'node' @('scripts/test-rdp-tauri.mjs','--fresh','--overlap','--require-cursor','--native-cycle')
        if (Test-Path -LiteralPath (Join-Path $env:RDP_TAURI_TMP 'target/debug/rdp-probe.exe') -PathType Leaf) {
            $null = Invoke-Case 'dx12-return' 'node' @('scripts/test-rdp-tauri.mjs','--run','--require-cursor')
            $wasm = $env:RDP_UI_WASM
            try {
                $env:RDP_UI_WASM = Join-Path $env:RDP_TAURI_TMP 'dist/rdp-wasm'
                $null = Invoke-Case 'dx12-wasm' 'python' @('-I','-B','scripts/rdp-acceptance/wasm.py')
            } finally { $env:RDP_UI_WASM = $wasm }
        } else { Record-Skip 'dx12-return' 'same-batch host unavailable' }
    }
    if ($Suite -in 'Bench','All') {
        $null = Invoke-Case 'ipc-1080p' 'python' @('-B','scripts/rdp-bench/run.py')
    }
    $null = Invoke-Case 'wasm-after' 'python' @('-I','-B','scripts/rdp-acceptance/wasm.py')
    $null = Invoke-Case 'freeze-after' 'python' @('-I','-B','scripts/rdp-acceptance/freeze.py','verify',
        $Baseline,$BaselineSha256,'--current','--resources')
} finally {
    Pop-Location
    $results | ConvertTo-Json -AsArray -Depth 4 | Set-Content -LiteralPath (Join-Path $batch 'results.json') -Encoding utf8
    foreach ($name in $envNames) { [Environment]::SetEnvironmentVariable($name,$savedEnv[$name],'Process') }
    Write-Host "Evidence $batch"
}
if ($results.Where({ $_.exit -ne 0 }).Count) { exit 1 }
