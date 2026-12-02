param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/panel-prizes-tests')
)

# L7-12 (L8 A3) offline cross-check of the Games page prize line: L8's shipped
# arcade core (WalletCache, GamesList: the producer of heimdall.arcade.v1.wallet)
# compiled with L7's shipped PanelGames.cs (the consumer), with the framework
# csc. No Keen, no Controller, no network.

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$env:TMP = $env:TEMP
$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $csc)) { throw "csc.exe not found at $csc" }
New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path
$folder = Join-Path $resolved (Get-Date -Format 'yyyyMMdd-HHmmss')
New-Item -ItemType Directory -Path $folder -Force | Out-Null

$destination = Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Destination'
$arcade = Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Arcade'
$sources = @(
    (Join-Path $destination 'StagingFiles.cs'), (Join-Path $destination 'ActivationGrant.cs'), (Join-Path $destination 'BridgeCredential.cs'),
    (Join-Path $destination 'TransferWire.cs'), (Join-Path $destination 'BridgeClient.cs'),
    (Join-Path $arcade 'ArcadeCore.cs'), (Join-Path $arcade 'ArcadeGames.cs'), (Join-Path $arcade 'SnakeSim.cs'), (Join-Path $arcade 'ArcadeReplay.cs'),
    (Join-Path $arcade 'TowerDropSim.cs'), (Join-Path $arcade 'UraniumRushSim.cs'),
    (Join-Path $projectRoot 'heimdall/client-mod/HeimdallClient/Data/Scripts/HeimdallClient/HeimdallPanelMessage.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Panel/PanelCore.cs'), (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Panel/PanelGames.cs'),
    (Join-Path $PSScriptRoot 'HeimdallPanelPrizesTests.cs')
)
foreach ($path in $sources) { if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" } }

$exe = Join-Path $folder 'HeimdallPanelPrizesTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @('/nologo', '/langversion:5', '/target:exe', '/optimize+', ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll') + ($sources | ForEach-Object { '"' + $_ + '"' })
[IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) { Write-Output ('panel-prizes compilation=failed exit=' + $LASTEXITCODE); exit 1 }
& $exe
exit $LASTEXITCODE
