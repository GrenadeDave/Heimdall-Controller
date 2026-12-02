param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/lobby-book-tests')
)

# L1-11 offline proof: the restart lobby's plugin-side book (order parsing,
# send-once, notice pacing, ack body), compiled from the shipped Destination
# sources with the framework csc. No Keen, no Controller.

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
    (Join-Path $destination 'LobbyBook.cs'),
    (Join-Path $destination 'TransferWire.cs'),
    (Join-Path $destination 'ActivationGrant.cs'),
    (Join-Path $destination 'StagingFiles.cs'),
    (Join-Path $projectRoot 'heimdall/client-mod/HeimdallClient/Data/Scripts/HeimdallClient/HeimdallMoveMessage.cs'),
    (Join-Path $projectRoot 'verification/HeimdallLobbyBookTests.cs')
)
foreach ($path in $sources) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
}

$exe = Join-Path $folder 'HeimdallLobbyBookTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @(
    '/nologo', '/langversion:5', '/target:exe', '/optimize+',
    ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll'
) + ($sources | ForEach-Object { '"' + $_ + '"' })
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) {
    Write-Output ("lobby-book-tests compilation=failed exit=" + $LASTEXITCODE)
    exit 1
}

& $exe
$code = $LASTEXITCODE
Write-Output ("lobby-book-tests exit=" + $code + " folder=" + $folder)
exit $code
