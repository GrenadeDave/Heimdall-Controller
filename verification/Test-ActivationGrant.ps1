param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/activation-grant-tests')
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

$source = Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Destination/ActivationGrant.cs'
$staging = Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Destination/StagingFiles.cs'
$driver = Join-Path $projectRoot 'verification/HeimdallActivationGrantTests.cs'
$fixture = Join-Path $projectRoot 'verification/fixtures/activation-grant.fixture.json'
foreach ($path in @($source, $staging, $driver, $fixture)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
}

$exe = Join-Path $folder 'HeimdallActivationGrantTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$references = @(
    '/reference:System.dll',
    '/reference:System.Core.dll',
    '/reference:System.Web.Extensions.dll'
)
$rspText = @(
    '/nologo',
    '/langversion:5',
    '/target:exe',
    '/optimize+',
    ('/out:"' + $exe + '"')
) + $references + @(
    ('"' + $source + '"'),
    ('"' + $staging + '"'),
    ('"' + $driver + '"')
)
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) {
    Write-Output ("activation-grant-tests compilation=failed exit=" + $LASTEXITCODE)
    exit 1
}

$summary = Join-Path $folder 'activation-grant-tests.json'
& $exe $fixture $summary
$code = $LASTEXITCODE
Write-Output ("activation-grant-tests exit=" + $code + " summary=" + $summary)
exit $code
