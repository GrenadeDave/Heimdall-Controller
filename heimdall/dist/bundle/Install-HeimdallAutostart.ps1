<#
Makes Heimdall start by itself when you log on to Windows (optional; off
until you run this). Windows PowerShell 5.1 or later; no admin rights needed.

  .\Install-HeimdallAutostart.ps1
  .\Uninstall-HeimdallAutostart.ps1      # to turn it off again

It adds a task to YOUR Task Scheduler (Task Scheduler Library, named
"Heimdall autostart") that runs at your logon, after a 1-minute delay:
Start-Heimdall.ps1 -NoDesktop, with no window at all. Nothing flashes over a
game. Open the console yourself when you want it. What Start-Heimdall printed
is in data\logs\autostart.log.

Run Start-Heimdall.ps1 once by hand first (the first run asks for your
server and world).

Options: -DataRoot <folder> (if you used a custom one),
         -DelaySeconds <n> (default 60; wait after logon before starting).
#>
param(
    [string] $DataRoot,
    [ValidateRange(0, 3600)][int] $DelaySeconds = 60,
    [string] $TaskName = 'Heimdall autostart'
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
if (-not $DataRoot) { $DataRoot = Join-Path $root 'data' }
try {
    if (-not (Test-Path -LiteralPath (Join-Path $DataRoot 'heimdall.json'))) {
        Write-Host 'Run .\Start-Heimdall.ps1 once by hand first: the first run asks for your server and world.' -ForegroundColor Yellow
        exit 1
    }
    $DataRoot = (Resolve-Path -LiteralPath $DataRoot).Path
    $start = Join-Path $root 'Start-Heimdall.ps1'
    # The task runs Heimdall as you at every logon: refuse while other accounts
    # can change what it runs (Start-Heimdall checks the rest at each start).
    $me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $trusted = @($me, 'S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464', 'S-1-3-0')
    $mask = [int64](0x2 -bor 0x4 -bor 0x10 -bor 0x100 -bor 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x10000000 -bor 0x40000000)
    $open = @(foreach ($path in $root, (Join-Path $root 'bin'), $start, $DataRoot) {
        foreach ($rule in (Get-Acl -LiteralPath $path).Access) {
            if ("$($rule.AccessControlType)" -ne 'Allow' -or ([int64]$rule.FileSystemRights -band $mask) -eq 0) { continue }
            try { $sid = $rule.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value } catch { $sid = "$($rule.IdentityReference)" }
            if ($trusted -notcontains $sid) { "$path ($($rule.IdentityReference))" }
        }
    })
    if ($open.Count) {
        Write-Host 'Other accounts on this PC can change Heimdall''s files, so autostart would run their changes as you:' -ForegroundColor Yellow
        $open | Select-Object -Unique -First 6 | ForEach-Object { Write-Host "  $_" -ForegroundColor Yellow }
        Write-Host 'Run .\Start-Heimdall.ps1 -RepairPermissions first (with Heimdall stopped).' -ForegroundColor Yellow
        exit 1
    }
    $folder = New-Item -ItemType Directory -Force (Join-Path $DataRoot 'autostart')
    $logs = New-Item -ItemType Directory -Force (Join-Path $DataRoot 'logs')
    $transcript = Join-Path $logs.FullName 'autostart.log'

    # wscript runs PowerShell with window style 0 (hidden): its console is
    # created hidden, so nothing ever appears. Start-Heimdall then starts every
    # part through `heimdall-host launch`, which uses no window either.
    function Quote-Single([string] $Text) { "'" + $Text.Replace("'", "''") + "'" }
    $command = "& { Start-Transcript -LiteralPath $(Quote-Single $transcript) -Force | Out-Null; " +
        "& $(Quote-Single $start) -DataRoot $(Quote-Single $DataRoot) -NoDesktop; Stop-Transcript | Out-Null }"
    $line = "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -Command `"$command`""
    $vbs = Join-Path $folder.FullName 'Start-Heimdall-Hidden.vbs'
    @(
        "' Heimdall autostart: runs Start-Heimdall.ps1 with no window (made by Install-HeimdallAutostart.ps1).",
        # Parenthesised: ',' binds tighter than '+', which would split this
        # into several lines (and wscript //B hides the syntax error).
        ('CreateObject("WScript.Shell").Run "' + $line.Replace('"', '""') + '", 0, False')
    ) | Set-Content -LiteralPath $vbs -Encoding ASCII

    $user = "$env:USERDOMAIN\$env:USERNAME"
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
    if ($DelaySeconds -gt 0) { $trigger.Delay = [Xml.XmlConvert]::ToString([TimeSpan]::FromSeconds($DelaySeconds)) }
    $action = New-ScheduledTaskAction -Execute (Join-Path $env:SystemRoot 'System32\wscript.exe') -Argument "//B //Nologo `"$vbs`""
    $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries `
        -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew
    $null = Register-ScheduledTask -TaskName $TaskName -TaskPath '\' -Action $action -Trigger $trigger -Principal $principal `
        -Settings $settings -Description "Starts Heimdall ($root) at logon, hidden. Remove with Uninstall-HeimdallAutostart.ps1." -Force
    Write-Host "Heimdall will start by itself $DelaySeconds s after you log on, with no window."
    Write-Host "  - Task Scheduler: '$TaskName' (Task Scheduler Library)"
    Write-Host "  - what it printed each time: $transcript"
    Write-Host '  - to turn it off: .\Uninstall-HeimdallAutostart.ps1'
} catch {
    Write-Host "Autostart could not be set up: $($_.Exception.Message)" -ForegroundColor Yellow
    exit 1
}
