param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/shared-perf-tests'),
    # Optional payload files (archive payload.sbcPB, legacy or v1) to benchmark.
    [string[]] $Bench = @()
)

# Offline proof for Heimdall.Native.Shared PayloadCodec v1 and SpawnBudget. Compiles the
# engine-free sources with the .NET Framework csc (C# 5), as Test-GridFingerprint does.

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$env:TMP = $env:TEMP

$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $csc)) { throw "csc.exe not found at $csc" }
if (-not (Test-Path -LiteralPath $OutputRoot)) { New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null }
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path
$folder = Join-Path $resolved (Get-Date -Format 'yyyyMMdd-HHmmss')
New-Item -ItemType Directory -Path $folder -Force | Out-Null

$sources = @(
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Shared/PayloadCodec.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Shared/SpawnBudget.cs'),
    (Join-Path $projectRoot 'verification/HeimdallSharedPerfTests.cs')
)
$exe = Join-Path $folder 'HeimdallSharedPerfTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @(
    '/nologo', '/langversion:5', '/target:exe', '/optimize+', '/warnaserror+',
    ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll'
) + ($sources | ForEach-Object { '"' + $_ + '"' })
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) { Write-Output ("shared-perf-tests compilation=failed exit=" + $LASTEXITCODE); exit 1 }

$summary = Join-Path $folder 'shared-perf-tests.json'
& $exe $summary @Bench
$code = $LASTEXITCODE
Write-Output ("shared-perf-tests exit=" + $code + " summary=" + $summary)
exit $code
