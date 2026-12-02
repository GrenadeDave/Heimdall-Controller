param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/grid-fingerprint-tests')
)

# Offline proof for Heimdall.Native.Shared grid fingerprint v1. Compiles the
# engine-free core (no Engine/ readers) with the .NET Framework csc, so the
# same C# 5 source that ships in the plugin is what gets tested.

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$env:TMP = $env:TEMP

$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $csc)) { throw "csc.exe not found at $csc" }

if (-not (Test-Path -LiteralPath $OutputRoot)) {
    New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
}
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path

$folder = Join-Path $resolved (Get-Date -Format 'yyyyMMdd-HHmmss')
New-Item -ItemType Directory -Path $folder -Force | Out-Null

$shared = Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Shared'
$sources = @(
    (Join-Path $shared 'GridShape.cs'),
    (Join-Path $shared 'GridFingerprint.cs'),
    (Join-Path $shared 'LegacyRecipes.cs'),
    (Join-Path $projectRoot 'verification/HeimdallGridFingerprintTests.cs')
)
$fixture = Join-Path $projectRoot 'verification/fixtures/grid-fingerprint.v1.json'
foreach ($path in $sources + @($fixture)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
}

$exe = Join-Path $folder 'HeimdallGridFingerprintTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @(
    '/nologo', '/langversion:5', '/target:exe', '/optimize+', '/warnaserror+',
    ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll'
) + ($sources | ForEach-Object { '"' + $_ + '"' })
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) {
    Write-Output ("grid-fingerprint-tests compilation=failed exit=" + $LASTEXITCODE)
    exit 1
}

$summary = Join-Path $folder 'grid-fingerprint-tests.json'
& $exe $fixture $summary
$code = $LASTEXITCODE
Write-Output ("grid-fingerprint-tests exit=" + $code + " summary=" + $summary)
exit $code
