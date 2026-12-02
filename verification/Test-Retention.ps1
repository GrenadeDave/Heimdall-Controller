param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/retention-tests')
)

# Offline proof for Heimdall.Native.Backup's retention planner: compiles the
# shipped engine-free RetentionPlanner.cs with the .NET Framework csc (C# 5).

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $OutputRoot)) { New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null }
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path
$exe = Join-Path $resolved 'HeimdallRetentionTests.exe'
$sources = @(
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Backup/RetentionPlanner.cs'),
    (Join-Path $projectRoot 'verification/HeimdallRetentionTests.cs')
)
& $csc /nologo /langversion:5 /target:exe /warnaserror+ ('/out:' + $exe) /reference:System.dll /reference:System.Core.dll $sources
if ($LASTEXITCODE -ne 0) { Write-Output 'retention-tests compilation=failed'; exit 1 }
& $exe
exit $LASTEXITCODE
