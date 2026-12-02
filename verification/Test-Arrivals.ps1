param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/arrivals-tests')
)

# L1-14a offline proof: the destination's arrivals book and poller, compiled
# from the shipped engine-free Destination sources with the framework csc
# (C# 5), against a scripted Controller. No Keen.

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

$destination = Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Destination'
$sources = @(
    (Join-Path $destination 'ArrivalBook.cs'),
    (Join-Path $destination 'StagingFiles.cs'),
    (Join-Path $destination 'ActivationGrant.cs'),
    (Join-Path $destination 'BridgeCredential.cs'),
    (Join-Path $destination 'TransferWire.cs'),
    (Join-Path $destination 'BridgeClient.cs'),
    (Join-Path $destination 'DestinationWorker.cs'),
    (Join-Path $destination 'HoldTracker.cs'),
    (Join-Path $destination 'TransferPayload.cs'),
    (Join-Path $destination 'SdkEvents.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Shared/Engine/SaveEvidence.cs'),
    (Join-Path $projectRoot 'verification/HeimdallArrivalsTests.cs')
)
foreach ($path in $sources) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
}

$exe = Join-Path $folder 'HeimdallArrivalsTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @(
    '/nologo', '/langversion:5', '/target:exe', '/optimize+',
    ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll'
) + ($sources | ForEach-Object { '"' + $_ + '"' })
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) {
    Write-Output ("arrivals-tests compilation=failed exit=" + $LASTEXITCODE)
    exit 1
}

& $exe $folder
$code = $LASTEXITCODE
Write-Output ("arrivals-tests exit=" + $code + " folder=" + $folder)
exit $code
