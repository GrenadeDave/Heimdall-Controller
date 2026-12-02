param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/cleanup-observation-f19-tests')
)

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

$source = Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Probe/CleanupObservationContract.cs'
$driver = Join-Path $projectRoot 'verification/HeimdallCleanupObservationF19Tests.cs'
$fixture = Join-Path $projectRoot 'verification/fixtures/cleanup-observation.f19.v1.json'
$truncated = Join-Path $projectRoot 'verification/fixtures/cleanup-observation.f19-truncated.v1.json'
foreach ($path in @($source, $driver, $fixture, $truncated)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
}

$exe = Join-Path $folder 'HeimdallCleanupObservationF19Tests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @(
    '/nologo',
    '/langversion:5',
    '/target:exe',
    '/optimize+',
    ('/out:"' + $exe + '"'),
    '/reference:System.dll',
    '/reference:System.Core.dll',
    '/reference:System.Web.Extensions.dll',
    ('"' + $source + '"'),
    ('"' + $driver + '"')
)
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) {
    Write-Output ("cleanup-observation-f19-tests compilation=failed exit=" + $LASTEXITCODE)
    exit 1
}

$summary = Join-Path $folder 'cleanup-observation-f19-tests.json'
& $exe $fixture $truncated $summary
$code = $LASTEXITCODE
Write-Output ("cleanup-observation-f19-tests exit=" + $code + " summary=" + $summary)
exit $code
