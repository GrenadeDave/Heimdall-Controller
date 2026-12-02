param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/destination-staging-tests')
)

# Offline proof for the destination's staging-file rules (L1 slice A):
# payload paths confined to the inbox, size caps, atomic replace and the
# exclusive activation claim. Compiles the shipped StagingFiles.cs and
# ActivationGrant.cs with the framework csc; no engine or Keen process.

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$env:TMP = $env:TEMP

$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $csc)) { throw "csc.exe not found at $csc" }

if (-not (Test-Path -LiteralPath $OutputRoot)) {
    New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
}
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$folder = Join-Path $resolved $stamp
New-Item -ItemType Directory -Path $folder -Force | Out-Null

$sources = @(
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Destination/StagingFiles.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Destination/ActivationGrant.cs'),
    (Join-Path $projectRoot 'verification/HeimdallDestinationStagingTests.cs')
)
foreach ($path in $sources) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
}

$exe = Join-Path $folder 'HeimdallDestinationStagingTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @(
    '/nologo',
    '/langversion:5',
    '/target:exe',
    '/optimize+',
    ('/out:"' + $exe + '"'),
    '/reference:System.dll',
    '/reference:System.Core.dll',
    '/reference:System.Web.Extensions.dll'
) + ($sources | ForEach-Object { '"' + $_ + '"' })
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) {
    Write-Output ("destination-staging-tests compilation=failed exit=" + $LASTEXITCODE)
    exit 1
}

$scratch = Join-Path $folder 'scratch'
New-Item -ItemType Directory -Path $scratch -Force | Out-Null
$summary = Join-Path $folder 'destination-staging-tests.json'
& $exe $scratch $summary
$code = $LASTEXITCODE
Write-Output ("destination-staging-tests exit=" + $code + " summary=" + $summary)
exit $code
