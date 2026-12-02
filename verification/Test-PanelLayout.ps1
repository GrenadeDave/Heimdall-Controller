#requires -Version 5.1
<#
L7-07: the panel's layout, offline. Compiles the real client screen
(HeimdallPanelScreen.cs, HeimdallPanelMessage.cs, HeimdallPanelPreview.cs and
HeimdallPanelText.cs) against recording stand-ins for the ModAPI draw calls
(PanelLayout\Stubs.cs), draws every page, view, question, empty answer and
error with the preview answers, and checks every text against the White font's
real widths: inside its box, its column and the window, no overlaps.

Writes panel-layout.txt; exit 0 when there are no problems.
#>
param(
    [string] $EngineRoot = 'C:\Program Files (x86)\Steam\steamapps\common\SpaceEngineersDedicatedServer\DedicatedServer64',
    [string] $Out = ''
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$mod = Join-Path $root 'heimdall\client-mod\HeimdallClient\Data\Scripts\HeimdallClient'
if (-not $Out) { $Out = Join-Path $root '.tmp\panel-layout' }
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$project = Join-Path $Out 'layout.csproj'
$files = @('HeimdallPanelScreen.cs', 'HeimdallPanelScreen.Staff.cs', 'HeimdallPanelStaff.cs', 'HeimdallPanelScreen.Games.cs', 'HeimdallPanelArcade.cs', 'HeimdallPanelScreen.Play.cs', 'HeimdallPanelRun.cs', 'Arcade\SnakeSim.cs', 'Arcade\TowerDropSim.cs', 'Arcade\UraniumRushSim.cs', 'Arcade\ArcadeReplay.cs', 'HeimdallPanelMessage.cs', 'HeimdallPanelPreview.cs', 'HeimdallPanelText.cs') | ForEach-Object { "    <Compile Include=`"$(Join-Path $mod $_)`" />" }
@"
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net48</TargetFramework>
    <LangVersion>7.3</LangVersion>
    <EnableDefaultCompileItems>false</EnableDefaultCompileItems>
    <AssemblyName>panel-layout</AssemblyName>
    <NoWarn>CS0649;CS0169;CS0414</NoWarn>
  </PropertyGroup>
  <ItemGroup>
$($files -join "`n")
    <Compile Include="$(Join-Path $PSScriptRoot 'PanelLayout\Stubs.cs')" />
    <Compile Include="$(Join-Path $PSScriptRoot 'PanelLayout\LayoutHarness.cs')" />
    <Reference Include="System.Drawing" />
    <Reference Include="VRage.Math"><HintPath>$EngineRoot\VRage.Math.dll</HintPath></Reference>
  </ItemGroup>
</Project>
"@ | Set-Content -LiteralPath $project -Encoding UTF8
& dotnet build $project -c Release -m:2 -nologo -v:q -o (Join-Path $Out 'bin') | Out-Host
if ($LASTEXITCODE -ne 0) { Write-Output 'FAIL layout-harness-builds'; exit 2 }
& (Join-Path $Out 'bin\panel-layout.exe') $Out
exit $LASTEXITCODE
