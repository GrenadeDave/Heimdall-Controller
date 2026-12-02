param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/exemption-tests')
)

# Offline proof for Heimdall.Native.Backup's cleanup exemption check (L2-26): compiles the
# shipped engine-free Exemptions.cs with the .NET Framework csc (C# 5).

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $OutputRoot)) { New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null }
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path
$exe = Join-Path $resolved 'HeimdallExemptionTests.exe'
$sources = @(
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Backup/Exemptions.cs'),
    (Join-Path $projectRoot 'verification/HeimdallExemptionTests.cs')
)
& $csc /nologo /langversion:5 /target:exe /warnaserror+ ('/out:' + $exe) /reference:System.dll /reference:System.Core.dll $sources
if ($LASTEXITCODE -ne 0) { Write-Output 'exemption-tests compilation=failed'; exit 1 }
& $exe
exit $LASTEXITCODE
