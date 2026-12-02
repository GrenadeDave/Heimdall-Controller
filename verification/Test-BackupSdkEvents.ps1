param([string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/backup-sdk-events-tests'))

# Offline proof for the Backup plugin's SDK events (backup.archived, cleanup.run):
# compiles Backup's SdkEvents.cs with Commands' real SdkHost and the SDK's
# HeimdallEvents (C# 5, no engine) and checks the publish -> deliver -> subscribe path.

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $csc)) { throw "csc.exe not found at $csc" }
if (-not (Test-Path -LiteralPath $OutputRoot)) { New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null }
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path
$folder = Join-Path $resolved (Get-Date -Format 'yyyyMMdd-HHmmss')
New-Item -ItemType Directory -Path $folder -Force | Out-Null

$sources = @(
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Backup/SdkEvents.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Commands/CommandLine.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Commands/SdkHost.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Sdk/SdkWire.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Sdk/HeimdallEvents.cs'),
    (Join-Path $projectRoot 'verification/BackupSdkEventsTests.cs')
)
$exe = Join-Path $folder 'BackupSdkEventsTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @('/nologo', '/langversion:5', '/target:exe', '/optimize+', ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll') + ($sources | ForEach-Object { '"' + $_ + '"' })
[IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) { Write-Output ("backup-sdk-events compilation=failed exit=" + $LASTEXITCODE); exit 1 }
& $exe (Join-Path $folder 'backup-sdk-events.txt')
$code = $LASTEXITCODE
Write-Output ("backup-sdk-events exit=" + $code)
exit $code
