<#
L4-20: when the supervisor refuses to start, Start-Heimdall prints what it said
and closes the Controller that this start opened. Nothing else is touched.

Offline, no game server can run: it copies a release bundle, puts this repo's
Start-Heimdall.ps1 in it, and uses a FAKE Dedicated Server folder (its
SpaceEngineersDedicated.exe is a text file) and a one-file world. Two refusals:
  1. first start, with the copy's server-template.cfg set to OnlineMode OFFLINE:
     the supervisor refuses the OFFLINE worlds;
  2. a later start with a bad supervisor.toml (a server spec that doesn't exist).
Each time: Start-Heimdall exits 1, prints the supervisor's own words, says it
closed the Controller, nothing from the copy's bin\ still runs, and
running.json is gone. Uses ports -BasePort .. +91 (default 27300, L4's range).

(A supervisor that starts and then has every server fault is different: it
stays up, and Start-Heimdall leaves it for .\Stop-Heimdall.ps1. Not tested here.)

  powershell -NoProfile -File verification\Test-StartHeimdallFailedStart.ps1 -Bundle dist\Heimdall-0.1.0
#>
param(
    [Parameter(Mandatory)][string] $Bundle,
    [string] $WorkDir = (Join-Path (Join-Path $PSScriptRoot '..\.tmp') "l4-failstart-$PID"),
    [int] $BasePort = 27300
)
$ErrorActionPreference = 'Stop'
$repoScript = (Resolve-Path (Join-Path $PSScriptRoot '..\heimdall\dist\bundle\Start-Heimdall.ps1')).Path
$Bundle = (Resolve-Path $Bundle).Path
if (Test-Path -LiteralPath $WorkDir) { throw "$WorkDir already exists." }
$WorkDir = (New-Item -ItemType Directory -Path $WorkDir).FullName
$copy = Join-Path $WorkDir 'Heimdall'
Copy-Item -LiteralPath $Bundle -Destination $copy -Recurse
Copy-Item -LiteralPath $repoScript -Destination (Join-Path $copy 'Start-Heimdall.ps1') -Force
$fakeDs = New-Item -ItemType Directory -Path (Join-Path $WorkDir 'Fake DS\DedicatedServer64') -Force
New-Item -ItemType Directory -Path (Join-Path $WorkDir 'Fake DS\Content') -Force | Out-Null
Set-Content -LiteralPath (Join-Path $fakeDs.FullName 'SpaceEngineersDedicated.exe') -Value 'not a program (L4-20 test)' -Encoding ASCII
$world = New-Item -ItemType Directory -Path (Join-Path $WorkDir 'Saves\Test World') -Force
Set-Content -LiteralPath (Join-Path $world.FullName 'Sandbox.sbc') -Value '<?xml version="1.0"?><MyObjectBuilder_Checkpoint />' -Encoding UTF8
$bin = (Join-Path $copy 'bin').TrimEnd('\') + '\'

function Set-OnlineMode([string] $Cfg, [string] $Mode) {
    [xml]$xml = Get-Content -LiteralPath $Cfg -Raw
    $node = $xml.DocumentElement.SelectSingleNode('//OnlineMode')
    if (-not $node) { throw "$Cfg has no OnlineMode" }
    $node.InnerText = $Mode; $xml.Save($Cfg)
}
function Get-Leftovers {
    @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($bin, [StringComparison]::OrdinalIgnoreCase) })
}
function Invoke-Start([string[]] $Arguments, [string] $Log) {
    # Start-Process joins the arguments with spaces, so quote the paths (this repo's has one).
    $p = Start-Process powershell -ArgumentList (@('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$(Join-Path $copy 'Start-Heimdall.ps1')`"") + $Arguments) `
        -PassThru -WindowStyle Hidden -RedirectStandardOutput $Log -RedirectStandardError "$Log.err"
    $null = $p.Handle
    if (-not $p.WaitForExit(240000)) { throw "Start-Heimdall did not finish within 4 minutes (pid $($p.Id)); see $Log" }
    $p.ExitCode
}
$failures = 0
function Assert([bool] $Condition, [string] $What) {
    if ($Condition) { "  ok   $What" } else { "  FAIL $What"; $script:failures++ }
}
function Assert-Refused([int] $Code, [string] $Log, [string] $Expect, [string] $ExpectWhat) {
    $out = Get-Content -LiteralPath $Log -Raw
    Assert ($Code -eq 1) "Start-Heimdall exits 1 (got $Code)"
    Assert ($out -match 'Controller ready') 'the Controller was started before the supervisor'
    Assert ($out -match 'The supervisor refused to start\. It said:') 'it says the supervisor refused'
    Assert ($out -match $Expect) "it prints the supervisor's reason ($ExpectWhat)"
    Assert ($out -match 'closed the controller this start had opened') 'it says it closed the Controller'
    $left = Get-Leftovers
    Assert ($left.Count -eq 0) "nothing from the copy's bin\ is running ($(@($left | ForEach-Object { "$($_.Name) $($_.ProcessId)" }) -join ', '))"
    Assert (-not (Test-Path -LiteralPath (Join-Path $copy 'data\running.json'))) 'running.json is gone'
    '   printed:'
    ($out -split "`r?`n" | Where-Object { $_ -match '^\s{4}\S|closed the' } | Select-Object -First 4) |
        ForEach-Object { '     ' + $_.Trim().Substring(0, [Math]::Min(150, $_.Trim().Length)) }
}

try {
    '1. First start: every server is OnlineMode OFFLINE'
    Set-OnlineMode (Join-Path $copy 'config\server-template.cfg') 'OFFLINE'
    $log = Join-Path $WorkDir 'start1.txt'
    $code = Invoke-Start @('-DedicatedServer', "`"$(Split-Path $fakeDs.FullName)`"", '-World', "`"$($world.FullName)`"", '-NoDesktop', '-BasePort', $BasePort) $log
    Assert-Refused $code $log 'OnlineMode' 'the OFFLINE refusal'

    '2. Later start: supervisor.toml names a server spec that does not exist'
    foreach ($cfg in Get-ChildItem -LiteralPath (Join-Path $copy 'data\servers') -Recurse -Filter 'SpaceEngineers-Dedicated.cfg') { Set-OnlineMode $cfg.FullName 'PRIVATE' }
    $toml = Join-Path $copy 'data\supervisor.toml'
    $text = [IO.File]::ReadAllText($toml)
    if ($text -notmatch 'spec = "servers/beta\.toml"') { throw "$toml has no beta spec line" }
    [IO.File]::WriteAllText($toml, $text.Replace('spec = "servers/beta.toml"', 'spec = "servers/missing.toml"'))
    $log = Join-Path $WorkDir 'start2.txt'
    $code = Invoke-Start @('-NoDesktop') $log
    Assert-Refused $code $log 'missing\.toml' 'the missing spec'
} finally {
    # Anything this test's copy still runs is ours (its own folder): stop it.
    foreach ($process in Get-Leftovers) { Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue }
}
if ($failures) { "FAILED: $failures (work folder kept: $WorkDir)"; exit 1 }
cmd /c rmdir /s /q "$WorkDir" | Out-Null
'PASSED'
