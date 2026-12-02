param([string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/terrain-planner-tests'))

# Offline proof for slice J (L2-11), the terrain reset rules: compiles the Backup
# plugin's real TerrainPlanner.cs and Vault.cs (C# 5, no engine) with
# TerrainPlannerTests.cs and decides cells against a simulated world.

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $csc)) { throw "csc.exe not found at $csc" }
if (-not (Test-Path -LiteralPath $OutputRoot)) { New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null }
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path
$folder = Join-Path $resolved (Get-Date -Format 'yyyyMMdd-HHmmss')
New-Item -ItemType Directory -Path $folder -Force | Out-Null

$sources = @(
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Backup/TerrainPlanner.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Backup/Vault.cs'),
    (Join-Path $projectRoot 'verification/TerrainPlannerTests.cs')
)
$exe = Join-Path $folder 'TerrainPlannerTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @('/nologo', '/langversion:5', '/target:exe', '/optimize+', ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll') + ($sources | ForEach-Object { '"' + $_ + '"' })
[IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) { Write-Output ("terrain-planner compilation=failed exit=" + $LASTEXITCODE); exit 1 }
& $exe (Join-Path $folder 'terrain-planner.txt') $folder
$code = $LASTEXITCODE
Write-Output ("terrain-planner exit=" + $code)
exit $code
