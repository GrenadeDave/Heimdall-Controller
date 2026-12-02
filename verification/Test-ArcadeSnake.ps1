param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/arcade-snake-tests')
)

# Offline proof for the shared replayed games (ARCADE-DESIGN.md 4.3, 8.1 #14-16):
# compiles the files the client mod and the node plugin both build
# (heimdall/src/Heimdall.Native.Arcade/SnakeSim.cs, ArcadeReplay.cs, TowerDropSim.cs,
# UraniumRushSim.cs) with the framework csc in the C# 5 subset, with
# verification/HeimdallArcadeSnakeTests.cs (A2) and HeimdallArcadeReplayTests.cs (A3:
# Tower Drop, Uranium Rush and the bot flags), and runs both. No Keen, no network.

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$env:TMP = $env:TEMP

$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $csc)) { throw "csc.exe not found at $csc" }
if (-not (Test-Path -LiteralPath $OutputRoot)) {
    New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
}
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path
$folder = Join-Path $resolved ('arcade-snake-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Path $folder -Force | Out-Null

$shared = @('SnakeSim.cs', 'ArcadeReplay.cs', 'TowerDropSim.cs', 'UraniumRushSim.cs') |
    ForEach-Object { Join-Path $projectRoot ('heimdall/src/Heimdall.Native.Arcade/' + $_) }
$exit = 0
foreach ($suite in @('HeimdallArcadeSnakeTests', 'HeimdallArcadeReplayTests')) {
    $sources = $shared + @(Join-Path $projectRoot ('verification/' + $suite + '.cs'))
    foreach ($path in $sources) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
    }
    $exe = Join-Path $folder ($suite + '.exe')
    $rsp = Join-Path $folder ($suite + '.rsp')
    $rspText = @(
        '/nologo', '/langversion:5', '/target:exe', '/optimize+',
        ('/out:"' + $exe + '"'),
        '/reference:System.dll', '/reference:System.Core.dll'
    ) + ($sources | ForEach-Object { '"' + $_ + '"' })
    [System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
    & $csc ('@' + $rsp)
    if ($LASTEXITCODE -ne 0) {
        Write-Output ($suite + " compilation=failed exit=" + $LASTEXITCODE)
        exit 1
    }
    & $exe
    if ($LASTEXITCODE -ne 0) { $exit = $LASTEXITCODE }
}
Write-Output ("snake-tests exit=" + $exit + " folder=" + $folder)
exit $exit