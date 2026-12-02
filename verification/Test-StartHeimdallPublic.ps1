<#
L4-23: Start-Heimdall's -Public, -LocalOnly, -MaxPlayers and -OpenFirewall write
the right server settings and say plainly who can join. Offline, no game server:
a copy of a release bundle with this repo's Start-Heimdall.ps1 and server
template, a FAKE Dedicated Server folder (its exe is a text file) and a one-file
world. The copy's supervisor template names an unknown plugin, so every start
ends with the supervisor's refusal and nothing keeps running.
  1. first start, no options: IP 127.0.0.1, OnlineMode PRIVATE, MaxPlayers 16
     (the template), "LOCAL ONLY" in the summary;
  2. a later -Public -MaxPlayers 24: IP 0.0.0.0, OnlineMode PUBLIC, MaxPlayers 24,
     RemoteApiIP still 127.0.0.1, and the UDP ports to forward per server;
  3. -OpenFirewall without admin: prints the exact commands, changes nothing;
  4. -LocalOnly: back to 127.0.0.1 and PRIVATE, "LOCAL ONLY";
  5. -Public -LocalOnly together: refused;
  6. a FIRST start with -Public -MaxPlayers 32 (a second copy): written at creation.
Uses ports -BasePort .. +91 (default 27300, L4's range).

  powershell -NoProfile -File verification\Test-StartHeimdallPublic.ps1 -Bundle dist\Heimdall-0.1.0
#>
param(
    [Parameter(Mandatory)][string] $Bundle,
    [string] $WorkDir = (Join-Path (Join-Path $PSScriptRoot '..\.tmp') "l4-public-$PID"),
    [int] $BasePort = 27300
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$Bundle = (Resolve-Path $Bundle).Path
if (Test-Path -LiteralPath $WorkDir) { throw "$WorkDir already exists." }
$WorkDir = (New-Item -ItemType Directory -Path $WorkDir).FullName
$fakeDs = New-Item -ItemType Directory -Path (Join-Path $WorkDir 'Fake DS\DedicatedServer64') -Force
New-Item -ItemType Directory -Path (Join-Path $WorkDir 'Fake DS\Content') -Force | Out-Null
Set-Content -LiteralPath (Join-Path $fakeDs.FullName 'SpaceEngineersDedicated.exe') -Value 'not a program (L4-23 test)' -Encoding ASCII
$world = New-Item -ItemType Directory -Path (Join-Path $WorkDir 'Saves\Test World') -Force
Set-Content -LiteralPath (Join-Path $world.FullName 'Sandbox.sbc') -Value '<?xml version="1.0"?><MyObjectBuilder_Checkpoint />' -Encoding UTF8

function New-Copy([string] $Name) {
    $copy = Join-Path $WorkDir $Name
    Copy-Item -LiteralPath $Bundle -Destination $copy -Recurse
    Copy-Item -LiteralPath (Join-Path $repo 'heimdall\dist\bundle\Start-Heimdall.ps1') -Destination $copy -Force
    Copy-Item -LiteralPath (Join-Path $repo 'heimdall\dist\bundle\config\server-template.cfg') -Destination (Join-Path $copy 'config') -Force
    # Every start must end in a refusal: an unknown plugin for alpha.
    $template = Join-Path $copy 'config\supervisor.example.toml'
    $text = [IO.File]::ReadAllText($template)
    $line = 'plugins = ["fence", "destination", "backup", "commands", "panel", "registry"]'
    $at = $text.IndexOf($line)
    if ($at -lt 0) { throw "$template has no plugins line to break" }
    [IO.File]::WriteAllText($template, $text.Substring(0, $at) + 'plugins = ["l4-23-no-such-plugin"]' + $text.Substring($at + $line.Length))
    $copy
}
function Get-Leftovers([string] $Copy) {
    $bin = (Join-Path $Copy 'bin').TrimEnd('\') + '\'
    @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($bin, [StringComparison]::OrdinalIgnoreCase) })
}
function Invoke-Start([string] $Copy, [string[]] $Arguments, [string] $Log) {
    $p = Start-Process powershell -ArgumentList (@('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$(Join-Path $Copy 'Start-Heimdall.ps1')`"", '-NoDesktop') + $Arguments) `
        -PassThru -WindowStyle Hidden -RedirectStandardOutput $Log -RedirectStandardError "$Log.err"
    $null = $p.Handle
    if (-not $p.WaitForExit(240000)) { throw "Start-Heimdall did not finish within 4 minutes (pid $($p.Id)); see $Log" }
    [pscustomobject]@{ Code = $p.ExitCode; Out = (Get-Content -LiteralPath $Log -Raw) }
}
function Get-Cfg([string] $Copy, [string] $Node) {
    [xml]$xml = Get-Content -LiteralPath (Join-Path $Copy "data\servers\$Node\instance\SpaceEngineers-Dedicated.cfg") -Raw
    $r = $xml.DocumentElement
    [pscustomobject]@{ IP = $r.IP; ApiIP = $r.RemoteApiIP; Mode = $r.SessionSettings.OnlineMode; Max = $r.SessionSettings.MaxPlayers
        Steam = $r.SteamPort; Game = $r.ServerPort }
}
$failures = 0
function Assert([bool] $Condition, [string] $What) {
    if ($Condition) { "  ok   $What" } else { "  FAIL $What"; $script:failures++ }
}
function Assert-Cfgs([string] $Copy, [string] $Ip, [string] $Mode, [string] $Max) {
    foreach ($node in 'alpha', 'beta') {
        $c = Get-Cfg $Copy $node
        Assert ($c.IP -eq $Ip -and $c.Mode -eq $Mode -and $c.Max -eq $Max -and $c.ApiIP -eq '127.0.0.1') `
            "$node cfg: IP $($c.IP), OnlineMode $($c.Mode), MaxPlayers $($c.Max), RemoteApiIP $($c.ApiIP) (want $Ip, $Mode, $Max, 127.0.0.1)"
    }
}

$copies = @()
try {
    $a = New-Copy 'A'; $copies += $a
    $dsArg = "`"$(Split-Path $fakeDs.FullName)`""; $worldArg = "`"$($world.FullName)`""
    '1. First start, no options'
    $r = Invoke-Start $a @('-DedicatedServer', $dsArg, '-World', $worldArg, '-BasePort', $BasePort) (Join-Path $WorkDir 'a1.txt')
    Assert ($r.Code -eq 1 -and $r.Out -match 'unknown plugin') 'the start ends with the supervisor refusal (as set up)'
    Assert-Cfgs $a '127.0.0.1' 'PRIVATE' '16'
    Assert ($r.Out -match 'LOCAL ONLY: players on other PCs cannot join\. To let them join, run \.\\Start-Heimdall\.ps1 -Public') 'the summary says LOCAL ONLY and how to change it'

    '2. Later start with -Public -MaxPlayers 24'
    $r = Invoke-Start $a @('-Public', '-MaxPlayers', '24') (Join-Path $WorkDir 'a2.txt')
    Assert-Cfgs $a '0.0.0.0' 'PUBLIC' '24'
    $alpha = Get-Cfg $a 'alpha'; $beta = Get-Cfg $a 'beta'
    Assert ($r.Out -match [regex]::Escape("alpha: UDP $($alpha.Game) (game) and UDP $($alpha.Steam) (Steam), up to 24 players")) "it lists alpha's ports (UDP $($alpha.Game) and $($alpha.Steam))"
    Assert ($r.Out -match [regex]::Escape("beta: UDP $($beta.Game) (game) and UDP $($beta.Steam) (Steam)")) "it lists beta's ports (UDP $($beta.Game) and $($beta.Steam))"
    Assert ($r.Out -match 'Never forward the other Heimdall ports') 'it warns not to forward the other ports'
    Assert ($r.Out -notmatch 'LOCAL ONLY') 'it no longer says LOCAL ONLY'

    '3. -OpenFirewall without admin'
    $before = @(Get-NetFirewallRule -Group 'Heimdall (Space Engineers servers)' -ErrorAction SilentlyContinue).Count
    $r = Invoke-Start $a @('-OpenFirewall') (Join-Path $WorkDir 'a3.txt')
    $after = @(Get-NetFirewallRule -Group 'Heimdall (Space Engineers servers)' -ErrorAction SilentlyContinue).Count
    Assert ($r.Out -match 'need an administrator' -and $r.Out -match "New-NetFirewallRule .*-Protocol UDP -LocalPort $($alpha.Game),$($alpha.Steam)") 'it prints the exact admin commands'
    Assert ($r.Out -match 'Nothing was changed' -and $before -eq $after) "no firewall rule was added ($before before, $after after)"

    '4. -LocalOnly'
    $r = Invoke-Start $a @('-LocalOnly') (Join-Path $WorkDir 'a4.txt')
    Assert-Cfgs $a '127.0.0.1' 'PRIVATE' '24'
    Assert ($r.Out -match 'LOCAL ONLY') 'it says LOCAL ONLY again'
    # L4-24: -LocalOnly offers to remove -OpenFirewall's rules only when there are some.
    Assert ($r.Out -notmatch 'Windows Firewall rule') 'with no Heimdall firewall rules it says nothing about the firewall'

    '5. -Public -LocalOnly together'
    $r = Invoke-Start $a @('-Public', '-LocalOnly') (Join-Path $WorkDir 'a5.txt')
    Assert ($r.Code -eq 1 -and $r.Out -match 'Use -Public or -LocalOnly, not both') 'refused with a plain message'
    Assert-Cfgs $a '127.0.0.1' 'PRIVATE' '24'

    # L4-24 (L9-11 note 6): a hand-edited RemoteApiIP never opens the Remote API.
    function Set-ApiIp([string] $Copy, [string] $Node, [string] $Value) {
        $path = Join-Path $Copy "data\servers\$Node\instance\SpaceEngineers-Dedicated.cfg"
        [xml]$xml = Get-Content -LiteralPath $path -Raw
        $xml.DocumentElement.SelectSingleNode('RemoteApiIP').InnerText = $Value
        $xml.Save($path)
    }
    '7. A plain start after RemoteApiIP was hand-edited (0.0.0.0 on alpha, empty on beta)'
    Set-ApiIp $a 'alpha' '0.0.0.0'; Set-ApiIp $a 'beta' ''
    $r = Invoke-Start $a @() (Join-Path $WorkDir 'a7.txt')
    Assert-Cfgs $a '127.0.0.1' 'PRIVATE' '24'
    Assert ($r.Out -match 'alpha: RemoteApiIP was not 127\.0\.0\.1; set it back' -and $r.Out -match 'beta: RemoteApiIP was not 127\.0\.0\.1; set it back') 'every start puts it back, and says so'

    '8. -Public after RemoteApiIP was hand-edited to 0.0.0.0'
    Set-ApiIp $a 'alpha' '0.0.0.0'
    $r = Invoke-Start $a @('-Public') (Join-Path $WorkDir 'a8.txt')
    Assert-Cfgs $a '0.0.0.0' 'PUBLIC' '24'

    '6. First start with -Public -MaxPlayers 32'
    $b = New-Copy 'B'; $copies += $b
    $r = Invoke-Start $b @('-DedicatedServer', $dsArg, '-World', $worldArg, '-BasePort', $BasePort, '-Public', '-MaxPlayers', '32') (Join-Path $WorkDir 'b1.txt')
    Assert-Cfgs $b '0.0.0.0' 'PUBLIC' '32'
    Assert ($r.Out -match 'forward these UDP ports' -and $r.Out -notmatch 'LOCAL ONLY') 'the first-run summary lists the ports to forward'

    foreach ($copy in $copies) {
        $left = Get-Leftovers $copy
        Assert ($left.Count -eq 0) "nothing from $(Split-Path $copy -Leaf)\bin is running"
    }
} finally {
    foreach ($copy in $copies) { foreach ($process in Get-Leftovers $copy) { Stop-Process -Id $process.ProcessId -Force -ErrorAction SilentlyContinue } }
}
if ($failures) { "FAILED: $failures (work folder kept: $WorkDir)"; exit 1 }
cmd /c rmdir /s /q "$WorkDir" | Out-Null
'PASSED'
