<#
Starts Heimdall: the Controller, the supervisor (which runs your servers) and
the desktop console. Windows PowerShell 5.1 or later.

FIRST RUN - tell it where Space Engineers Dedicated Server is and which world
to copy. It makes two local servers, "alpha" and "beta", each with its own
copy of that world (your original save is never changed):

  .\Start-Heimdall.ps1 -DedicatedServer "C:\SteamLibrary\steamapps\common\SpaceEngineersDedicatedServer" `
                      -World "C:\MyWorlds\Saves\Green Station"

  Not sure where those are? Run .\Start-Heimdall.ps1 with nothing; it lists
  the ones it can find on this PC.

LATER RUNS - just:

  .\Start-Heimdall.ps1

Options: -DataRoot <folder> (default: .\data next to this script),
         -BasePort <n> (default 27300; servers use n..n+12, Heimdall n+80..n+91),
         -Servers <n> (first start only; default 2, at most 8: alpha, beta, gamma ...;
                       server k uses ports n+10k..n+10k+2),
         -NoDesktop (do not open the console window),
         -PublicHost <name or IP> (the address players type to join; saved in
                       data\supervisor.toml as public_host. Players who join the wrong
                       server are sent home to <PublicHost>:<that server's game port>.
                       Without it, this PC's LAN address is used, which only works
                       for players on your network),
         -RepairPermissions (make the Heimdall folders private to you again; Heimdall must be stopped),
         -Public (let players join from other PCs and the internet: every server
                       listens on all network cards (IP 0.0.0.0) and is listed as PUBLIC.
                       Works at the first start or any later start (Heimdall stopped).
                       It prints the UDP ports to forward on your router),
         -LocalOnly (undo -Public: servers listen on this PC only, OnlineMode PRIVATE),
         -OpenFirewall (with or after -Public: adds Windows Firewall rules for exactly
                       those UDP ports. Needs PowerShell "Run as administrator" and asks first),
         -MaxPlayers <n> (players per server, 1-64; default 16; first start or later).
WITHOUT -Public the servers are LOCAL ONLY: players on other PCs can't join.
#>
param(
    [string] $DedicatedServer,
    [string] $World,
    [string] $DataRoot,
    [ValidateRange(1024, 65000)][int] $BasePort = 27300,
    [ValidateRange(1, 8)][int] $Servers = 2,
    [switch] $NoDesktop,
    [switch] $RepairPermissions,
    [string] $PublicHost,
    [switch] $Public,
    [switch] $LocalOnly,
    [switch] $OpenFirewall,
    [ValidateRange(1, 64)][int] $MaxPlayers = 0
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
if (-not $DataRoot) { $DataRoot = Join-Path $root 'data' }
$settingsPath = Join-Path $DataRoot 'heimdall.json'
$runningPath = Join-Path $DataRoot 'running.json'
$bin = Join-Path $root 'bin'
$hostExe = Join-Path $bin 'heimdall-host.exe'

# A problem the owner can fix: say what is wrong and how to fix it, in plain
# words, and stop. Never a PowerShell stack trace.
function Stop-WithHelp([string[]] $Lines) {
    $help = [Exception]::new(($Lines -join "`n"))
    $help.Data['ownerHelp'] = $true
    throw $help
}

function Read-JsonArray([string] $Path) {
    # Windows PowerShell's ConvertFrom-Json returns a JSON array as ONE
    # object; enumerate it so callers always get the elements.
    $value = Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
    foreach ($item in $value) { $item }
}

function Write-Step([string] $Text) { Write-Host "  - $Text" }

# A TOML basic string ("...") for any path or name: \ and " are escaped, and
# anything outside printable ASCII is written as \uXXXX, so the ASCII-encoded
# spec files keep paths like C:\Bob's Games or C:\Spiele\Jörg exactly.
function ConvertTo-TomlString([string] $Value) {
    $out = New-Object Text.StringBuilder '"'
    for ($i = 0; $i -lt $Value.Length; $i++) {
        $ch = $Value[$i]
        if ($ch -eq [char]'\') { [void]$out.Append('\\') }
        elseif ($ch -eq [char]'"') { [void]$out.Append('\"') }
        elseif ([int]$ch -ge 0x20 -and [int]$ch -lt 0x7f) { [void]$out.Append($ch) }
        elseif ([char]::IsHighSurrogate($ch) -and $i + 1 -lt $Value.Length -and [char]::IsLowSurrogate($Value[$i + 1])) {
            # Outside the BMP (an emoji in a folder name): one \UXXXXXXXX for the pair.
            [void]$out.Append(('\U{0:X8}' -f [char]::ConvertToUtf32($ch, $Value[$i + 1]))); $i++
        }
        elseif ([char]::IsSurrogate($ch)) { throw "The path '$Value' has an unpaired UTF-16 surrogate and can't be written to a settings file." }
        else { [void]$out.Append(('\u{0:X4}' -f [int]$ch)) }
    }
    [void]$out.Append('"')
    $out.ToString()
}

function New-RandomHex([int] $Bytes) {
    $buffer = New-Object byte[] $Bytes
    [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($buffer)
    -join ($buffer | ForEach-Object { $_.ToString('x2') })
}

# ---- Folder security ------------------------------------------------------
# Heimdall runs its programs, scripts and plugins as you, at every start and at
# logon. So only you, SYSTEM and Administrators may change its folders:
# otherwise any account on this PC could plant code that runs as you.
$script:ownerSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$script:trustedSids = @($ownerSid, 'S-1-5-18', 'S-1-5-32-544',
    'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')  # you, SYSTEM, Administrators, TrustedInstaller
# Write, append, attributes, delete, delete children, permissions, owner, GENERIC_ALL, GENERIC_WRITE.
$script:writeMask = [int64](0x2 -bor 0x4 -bor 0x10 -bor 0x100 -bor 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x10000000 -bor 0x40000000)

function Protect-File([string] $Path) {
    # Only this Windows account (by SID, so it works for any account type) and SYSTEM.
    $out = & icacls $Path /inheritance:r /grant:r "*$($ownerSid):F" '*S-1-5-18:F' 2>&1
    if ($LASTEXITCODE -ne 0) { Stop-WithHelp "Could not make $Path private to you: $out" }
}

function Get-OtherWriters([string] $Path, [int64] $Mask = $writeMask) {
    if (-not (Test-PathQuietly $Path)) { return }
    foreach ($rule in (Get-Acl -LiteralPath $Path).Access) {
        if ("$($rule.AccessControlType)" -ne 'Allow') { continue }
        if (([int64]$rule.FileSystemRights -band $Mask) -eq 0) { continue }
        try { $sid = $rule.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value } catch { $sid = "$($rule.IdentityReference)" }
        if ($trustedSids -contains $sid -or $sid -eq 'S-1-3-0') { continue }  # S-1-3-0: CREATOR OWNER
        "$($rule.IdentityReference)"
    }
}

# Each server's runtime_root (its runtime_root = "..." line, relative to the
# servers folder): the copies of the game's code that Keen actually runs.
function Get-RuntimeRoots {
    $servers = Join-Path $DataRoot 'servers'
    foreach ($spec in @(Get-ChildItem -LiteralPath $servers -File -Filter '*.toml' -ErrorAction SilentlyContinue)) {
        $line = Select-String -LiteralPath $spec.FullName -Pattern '^\s*runtime_root\s*=\s*["'']([^"'']+)["'']' -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($line) {
            $value = $line.Matches[0].Groups[1].Value
            $full = if ([IO.Path]::IsPathRooted($value)) { $value } else { Join-Path $servers $value }
            [IO.Path]::GetFullPath($full)
        }
    }
}

# Everything Heimdall runs or reads its instructions from.
function Get-GuardedPaths {
    $paths = @($root, $bin, (Join-Path $root 'plugins'), (Join-Path $root 'config'), $DataRoot)
    $paths += @(Get-ChildItem -LiteralPath $root -File -Filter '*.ps1' -ErrorAction SilentlyContinue | ForEach-Object FullName)
    foreach ($folder in $bin, (Join-Path $root 'plugins'), (Join-Path $root 'config')) {
        $paths += @(Get-ChildItem -LiteralPath $folder -File -ErrorAction SilentlyContinue | ForEach-Object FullName)
    }
    foreach ($name in 'supervisor.toml', 'update.toml', 'heimdall.json', 'sector-plan.json', 'operator.token', 'servers', 'autostart', 'installs') {
        $paths += Join-Path $DataRoot $name
    }
    $paths += @(Get-ChildItem -LiteralPath (Join-Path $DataRoot 'servers') -File -Filter '*.toml' -ErrorAction SilentlyContinue | ForEach-Object FullName)
    $paths += @(Get-ChildItem -LiteralPath (Join-Path $DataRoot 'autostart') -File -ErrorAction SilentlyContinue | ForEach-Object FullName)
    # L9-01 #12: the runtimes hold the game DLLs Keen loads.
    foreach ($runtimeRoot in @(Get-RuntimeRoots)) {
        $paths += $runtimeRoot
        foreach ($runtime in @(Get-ChildItem -LiteralPath $runtimeRoot -Directory -ErrorAction SilentlyContinue)) {
            $paths += @($runtime.FullName, (Join-Path $runtime.FullName 'DedicatedServer64'))
        }
    }
    $paths | Where-Object { Test-PathQuietly $_ } | Select-Object -Unique
}

function Assert-Private {
    $open = @(foreach ($path in Get-GuardedPaths) {
        $who = @(Get-OtherWriters $path)
        if ($who.Count) { "$path  ($(($who | Select-Object -Unique) -join ', '))" }
    })
    if ($open.Count) {
        Stop-WithHelp (@('Other accounts on this PC can change Heimdall''s files, so they could make it run their code as you:') +
            @($open | Select-Object -First 8 | ForEach-Object { "  $_" }) +
            @('', 'Stop Heimdall if it is running, then run:  .\Start-Heimdall.ps1 -RepairPermissions'))
    }
    # Renaming a parent folder would swap Heimdall for another folder: warn.
    $parent = Split-Path $root -Parent
    while ($parent -and (Split-Path $parent -Parent)) {
        if (@(Get-OtherWriters $parent ([int64](0x10000 -bor 0x10000000))).Count -or
            @(Get-OtherWriters (Split-Path $parent -Parent) ([int64](0x40 -bor 0x10000000))).Count) {
            Write-Host "Note: other accounts can rename $parent, which contains Heimdall. For the best protection, keep Heimdall in a folder only you can change (for example under your user folder)." -ForegroundColor Yellow
            break
        }
        $parent = Split-Path $parent -Parent
    }
}

# Make a folder tree private: this folder stops inheriting and grants only you,
# SYSTEM and Administrators; everything under it inherits that. A junction
# (a server's link into the game folder) gets its own entry reset but is
# never entered, so the game folder is left as it is.
function Reset-Inherited([IO.DirectoryInfo] $Folder) {
    foreach ($entry in $Folder.EnumerateFileSystemInfos()) {
        $isLink = [bool]($entry.Attributes -band [IO.FileAttributes]::ReparsePoint)
        $arguments = [Collections.Generic.List[string]]::new()
        $arguments.Add($entry.FullName); $arguments.Add('/reset')
        if ($isLink) { $arguments.Add('/L') }  # the link itself, never its target
        $arguments.Add('/C'); $arguments.Add('/Q')
        $out = & icacls $arguments.ToArray() 2>&1
        if ($LASTEXITCODE -ne 0) { Stop-WithHelp "Could not reset the permissions of $($entry.FullName): $out" }
        if (-not $isLink -and $entry -is [IO.DirectoryInfo]) { Reset-Inherited $entry }
    }
}

function Protect-Tree([string] $Path) {
    $out = & icacls $Path /inheritance:r /grant:r "*$($ownerSid):(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' /C /Q 2>&1
    if ($LASTEXITCODE -ne 0) { Stop-WithHelp "Could not make $Path private to you: $out" }
    Reset-Inherited ([IO.DirectoryInfo]::new($Path))
}

function Protect-Heimdall {
    Protect-Tree $root
    $inside = [IO.Path]::GetFullPath($DataRoot).TrimEnd('\') + '\'
    if (-not $inside.StartsWith($root.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase) -and (Test-PathQuietly $DataRoot)) {
        Protect-Tree $DataRoot
    }
    # A runtime_root outside both folders gets the same protection.
    foreach ($runtimeRoot in @(Get-RuntimeRoots)) {
        $full = $runtimeRoot.TrimEnd('\') + '\'
        $covered = @($root, $DataRoot) | Where-Object { $full.StartsWith(([IO.Path]::GetFullPath($_).TrimEnd('\') + '\'), [StringComparison]::OrdinalIgnoreCase) }
        if (-not $covered -and (Test-PathQuietly $runtimeRoot)) { Protect-Tree $runtimeRoot }
    }
    # Secrets keep their own, stricter ACL (no Administrators).
    $token = Join-Path $DataRoot 'operator.token'
    if (Test-PathQuietly $token) { Protect-File $token }
    foreach ($cfg in @(Get-ChildItem -Path (Join-Path $DataRoot 'servers\*\instance\SpaceEngineers-Dedicated.cfg') -File -ErrorAction SilentlyContinue)) {
        Protect-File $cfg.FullName
    }
}

function Get-Running {
    if (-not (Test-Path -LiteralPath $runningPath)) { return @() }
    $entries = @(Read-JsonArray $runningPath)
    foreach ($entry in $entries) {
        $process = Get-Process -Id $entry.pid -ErrorAction SilentlyContinue
        if ($process -and $process.Path -ieq $entry.path -and
            [math]::Abs(($process.StartTime - [datetime]$entry.started).TotalSeconds) -lt 2) { $entry }
    }
}

function Test-PathQuietly([string] $Path) {
    # Never throws: Steam may list a library on a drive that isn't plugged in.
    try { [IO.File]::Exists($Path) -or [IO.Directory]::Exists($Path) } catch { $false }
}

function Find-DedicatedServers {
    # Steam libraries from Steam's own list; each may hold the dedicated server.
    # Best effort only: any problem here just means nothing is suggested.
    try { Find-DedicatedServersUnsafe } catch { }
}

function Find-DedicatedServersUnsafe {
    $libraries = [Collections.Generic.List[string]]::new()
    foreach ($key in 'HKCU:\Software\Valve\Steam', 'HKLM:\SOFTWARE\WOW6432Node\Valve\Steam') {
        $steam = (Get-ItemProperty -Path $key -ErrorAction SilentlyContinue)
        foreach ($value in $steam.SteamPath, $steam.InstallPath) { if ($value) { $libraries.Add(($value -replace '/', '\')) } }
    }
    foreach ($steam in @($libraries)) {
        $vdf = [IO.Path]::Combine($steam, 'steamapps\libraryfolders.vdf')
        if (Test-PathQuietly $vdf) {
            foreach ($match in [regex]::Matches((Get-Content -LiteralPath $vdf -Raw), '"path"\s+"([^"]+)"')) {
                $libraries.Add(($match.Groups[1].Value -replace '\\\\', '\'))
            }
        }
    }
    $libraries | Sort-Object -Unique | ForEach-Object {
        $candidate = [IO.Path]::Combine($_, 'steamapps\common\SpaceEngineersDedicatedServer')
        if (Test-PathQuietly ([IO.Path]::Combine($candidate, 'DedicatedServer64\SpaceEngineersDedicated.exe'))) { $candidate }
    } | Select-Object -Unique
}

function Find-Worlds {
    # Worlds saved by the game and by the dedicated server's own tool.
    try { Find-WorldsUnsafe } catch { }
}

function Find-WorldsUnsafe {
    foreach ($saves in (Join-Path $env:APPDATA 'SpaceEngineers\Saves'), (Join-Path $env:APPDATA 'SpaceEngineersDedicated\Saves')) {
        if (Test-Path -LiteralPath $saves) {
            Get-ChildItem -LiteralPath $saves -Recurse -Depth 2 -Filter 'Sandbox.sbc' -File -ErrorAction SilentlyContinue |
                ForEach-Object { $_.DirectoryName }
        }
    }
}

function Get-FirstRunHelp {
    $lines = @(
        'Heimdall needs two things the first time:',
        '  -DedicatedServer  the Space Engineers Dedicated Server folder (it contains DedicatedServer64).',
        '                    In Steam: Library > Tools > Space Engineers Dedicated Server > right-click >',
        '                    Manage > Browse local files.',
        '  -World            a world save folder (it contains Sandbox.sbc). Heimdall copies it; your',
        '                    original is never changed. Your single-player worlds are under',
        "                    $env:APPDATA\SpaceEngineers\Saves\<number>\<world name>.")
    $found = @(Find-DedicatedServers)
    if ($found.Count) { $lines += '', 'Dedicated Server folders found on this PC:'; $lines += ($found | ForEach-Object { "  $_" }) }
    else { $lines += '', 'No Dedicated Server install was found in your Steam libraries. Install "Space Engineers Dedicated Server" from Steam > Library > Tools.' }
    $worlds = @(Find-Worlds | Select-Object -First 10)
    if ($worlds.Count) { $lines += '', 'Worlds found on this PC (first 10):'; $lines += ($worlds | ForEach-Object { "  $_" }) }
    $example = if ($found.Count) { $found[0] } else { 'C:\SteamLibrary\steamapps\common\SpaceEngineersDedicatedServer' }
    $exampleWorld = if ($worlds.Count) { $worlds[0] } else { 'C:\MyWorlds\Saves\Green Station' }
    $lines + @('', 'Then run, for example:', "  .\Start-Heimdall.ps1 -DedicatedServer `"$example`" -World `"$exampleWorld`"")
}

function Resolve-DedicatedServer([string] $Path) {
    if (-not (Test-PathQuietly $Path) -or -not (Test-Path -LiteralPath $Path -PathType Container)) {
        Stop-WithHelp (@("The Dedicated Server folder '$Path' doesn't exist.", '') + (Get-FirstRunHelp))
    }
    $full = (Get-Item -LiteralPath $Path).FullName.TrimEnd('\')
    if (Test-Path -LiteralPath (Join-Path $full 'DedicatedServer64\SpaceEngineersDedicated.exe')) {
        if (-not (Test-Path -LiteralPath (Join-Path $full 'Content'))) {
            Stop-WithHelp @("'$full' has DedicatedServer64 but no Content folder, so the install is incomplete.",
                'In Steam, right-click Space Engineers Dedicated Server > Properties > Installed Files > Verify integrity, then try again.')
        }
        return $full
    }
    if (Test-Path -LiteralPath (Join-Path $full 'SpaceEngineersDedicated.exe')) {
        Stop-WithHelp @("'$full' is the DedicatedServer64 folder. Give the folder above it instead:",
            "  -DedicatedServer `"$(Split-Path $full -Parent)`"")
    }
    if ((Test-Path -LiteralPath (Join-Path $full 'Bin64\SpaceEngineers.exe')) -or (Test-Path -LiteralPath (Join-Path $full 'SpaceEngineers.exe'))) {
        Stop-WithHelp (@("'$full' is the Space Engineers game, not the Dedicated Server. They are separate installs.", '') + (Get-FirstRunHelp))
    }
    Stop-WithHelp (@("'$full' isn't a Space Engineers Dedicated Server folder (there is no DedicatedServer64\SpaceEngineersDedicated.exe in it).", '') + (Get-FirstRunHelp))
}

function Resolve-World([string] $Path) {
    if (-not (Test-PathQuietly $Path) -or -not (Test-Path -LiteralPath $Path -PathType Container)) {
        Stop-WithHelp (@("The world folder '$Path' doesn't exist.", '') + (Get-FirstRunHelp))
    }
    $full = (Get-Item -LiteralPath $Path).FullName.TrimEnd('\')
    if (Test-Path -LiteralPath (Join-Path $full 'Sandbox.sbc')) { return $full }
    $inside = @(Get-ChildItem -LiteralPath $full -Recurse -Depth 2 -Filter 'Sandbox.sbc' -File -ErrorAction SilentlyContinue |
        Select-Object -First 10 | ForEach-Object { $_.DirectoryName })
    if ($inside.Count) {
        Stop-WithHelp (@("'$full' holds worlds, but isn't one itself. Pick one of these for -World:") + ($inside | ForEach-Object { "  $_" }))
    }
    Stop-WithHelp (@("'$full' isn't a world save: a world folder contains Sandbox.sbc.", '') + (Get-FirstRunHelp))
}

function Invoke-FirstRun {
    Write-Host 'Heimdall first-time setup'
    if (-not $DedicatedServer -or -not $World) { Stop-WithHelp (Get-FirstRunHelp) }
    if (-not (Test-Path -LiteralPath $hostExe)) {
        Stop-WithHelp "bin\heimdall-host.exe is missing. Unpack the whole Heimdall zip again, keeping its folders."
    }
    $ds = Resolve-DedicatedServer $DedicatedServer
    $source = Resolve-World $World
    $worldName = Split-Path $source -Leaf
    $worldBytes = (Get-ChildItem -LiteralPath $source -Recurse -File | Measure-Object Length -Sum).Sum
    $runtimeBytes = (Get-ChildItem -LiteralPath (Join-Path $ds 'DedicatedServer64') -Recurse -File | Measure-Object Length -Sum).Sum
    $needed = $Servers * ($worldBytes * 3 + $runtimeBytes) + 512MB
    New-Item -ItemType Directory -Force $DataRoot | Out-Null
    $drive = (Get-Item -LiteralPath $DataRoot).PSDrive
    if ($drive.Free -lt $needed) {
        Stop-WithHelp ("Not enough free space on {0}: {1:N1} GB free, {2:N1} GB needed. Free some space, or unpack Heimdall on another drive." -f
            $drive.Name, ($drive.Free / 1GB), ($needed / 1GB))
    }
    $ports = @($BasePort..($BasePort + 12)) + @(($BasePort + 80), ($BasePort + 90), ($BasePort + 91))
    $taken = [Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties()
    $listening = @($taken.GetActiveTcpListeners()) + @($taken.GetActiveUdpListeners())
    foreach ($port in $ports) {
        if (@($listening | Where-Object Port -EQ $port).Count) {
            Stop-WithHelp "Port $port is already used by another program. Pick another range, for example: .\Start-Heimdall.ps1 ... -BasePort 28300"
        }
    }
    # Private to you before anything secret is written.
    Protect-Heimdall
    Write-Step 'made the Heimdall folders private to you (only you, SYSTEM and Administrators can change them)'
    $null = New-Item -ItemType Directory -Force (Join-Path $DataRoot 'state')
    New-Item -ItemType Directory -Force (Join-Path $DataRoot 'logs') | Out-Null
    $tokenFile = Join-Path $DataRoot 'operator.token'
    [IO.File]::WriteAllText($tokenFile, (New-RandomHex 32))
    Protect-File $tokenFile
    Write-Step 'created the operator token (data\operator.token, readable only by you)'
    $cluster = New-RandomHex 16
    # Game updates: the servers follow an update channel whose first entry
    # is your own server folder (Heimdall never writes into it). A later game
    # build is staged next to it, tested on a copy, then rolled out server
    # by server. If the channel can't be made, the servers use the folder
    # directly and updates stay off.
    $updateToml = Join-Path $DataRoot 'update.toml'
    @"
schema = 1
steamcmd = 'steamcmd\steamcmd.exe'
installs = 'installs'
channel = 'installs\channel.toml'
baseline = $(ConvertTo-TomlString $ds)
min_free_gb = 25
steamcmd_timeout_minutes = 120
"@ | Set-Content -LiteralPath $updateToml -Encoding ASCII
    $initLog = Join-Path $DataRoot 'logs\update-init.log'
    $init = Start-Process $hostExe -ArgumentList @('update', 'init', ('"' + $updateToml + '"')) `
        -PassThru -WindowStyle Hidden -RedirectStandardOutput $initLog -RedirectStandardError "$initLog.err"
    $null = $init.Handle
    $init.WaitForExit()
    $updates = $init.ExitCode -eq 0
    if ($updates) {
        Write-Step 'made the update channel (data\installs\channel.toml); its current install is your server folder'
    } else {
        Remove-Item -LiteralPath $updateToml -Force
        Write-Warning "Game updates are off: the update channel could not be made. See $initLog.err"
    }
    $serverRoot = New-Item -ItemType Directory -Force (Join-Path $DataRoot 'servers')
    [xml]$template = Get-Content -LiteralPath (Join-Path $root 'config\server-template.cfg') -Raw
    $nodes = @('alpha', 'beta', 'gamma', 'delta', 'epsilon', 'zeta', 'eta', 'theta')[0..($Servers - 1)]
    for ($index = 0; $index -lt $nodes.Count; $index++) {
        $node = $nodes[$index]
        $port = $BasePort + 10 * $index
        $instance = Join-Path $serverRoot.FullName "$node\instance"
        $saves = New-Item -ItemType Directory -Force (Join-Path $instance 'Saves')
        $copy = Join-Path $saves.FullName $worldName
        # Left over from an interrupted first run (setup is not saved yet): start that copy afresh.
        if (Test-Path -LiteralPath $copy) { Remove-Item -LiteralPath $copy -Recurse -Force }
        Copy-Item -LiteralPath $source -Destination $copy -Recurse
        $config = $template.Clone()
        $key = New-Object byte[] 20
        [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($key)
        # Each server gets its own DedicatedId; the template's value is only a placeholder.
        $idBytes = New-Object byte[] 8
        do {
            [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($idBytes)
            $dedicatedId = [BitConverter]::ToInt64($idBytes, 0)
        } while ($dedicatedId -eq 0)
        $values = [ordered]@{
            DedicatedId = [string]$dedicatedId
            LoadWorld = $copy; WorldName = $worldName; ServerName = "Heimdall $node"; IP = $(if ($Public) { '0.0.0.0' } else { '127.0.0.1' })
            SteamPort = [string]$port; ServerPort = [string]($port + 1); IgnoreLastSession = 'true'
            AutoRestartEnabled = 'false'; RemoteApiEnabled = 'true'; RemoteApiIP = '127.0.0.1'
            RemoteApiPort = [string]($port + 2); RemoteSecurityKey = [Convert]::ToBase64String($key)
        }
        foreach ($entry in $values.GetEnumerator()) {
            $element = $config.DocumentElement.SelectSingleNode($entry.Key)
            if ($null -eq $element) { $element = $config.CreateElement($entry.Key); [void]$config.DocumentElement.AppendChild($element) }
            $element.InnerText = $entry.Value
        }
        # Who may join (-Public) and how many (-MaxPlayers) live in SessionSettings.
        if ($Public) { Set-SessionValue $config 'OnlineMode' 'PUBLIC' }
        if ($MaxPlayers) { Set-SessionValue $config 'MaxPlayers' ([string]$MaxPlayers) }
        $config.Save((Join-Path $instance 'SpaceEngineers-Dedicated.cfg'))
        Protect-File (Join-Path $instance 'SpaceEngineers-Dedicated.cfg')
        $installLine = if ($updates) { "install_channel = '..\installs\channel.toml'" } else { "install = $(ConvertTo-TomlString $ds)" }
        @"
schema = 1
node_id = "$node"
$installLine
runtime_root = "$node/runtimes"
instance = "$node/instance"
world = $(ConvertTo-TomlString "Saves/$worldName")
"@ | Set-Content -LiteralPath (Join-Path $serverRoot.FullName "$node.toml") -Encoding ASCII
        Write-Step "made server '$node' with its own copy of '$worldName' (ports $port-$($port + 2))"
    }
    $supervisor = (Get-Content -LiteralPath (Join-Path $root 'config\supervisor.example.toml') -Raw)
    # The template lists alpha and beta; drop beta for one server, add the rest after beta.
    $betaBlock = '(?ms)^\[\[instance\]\]\r?\nspec = "servers/beta\.toml"\r?\n(plugins = [^\r\n]*)\r?\n'
    if ($supervisor -notmatch $betaBlock) { Stop-WithHelp 'config\supervisor.example.toml has no beta server block to copy.' }
    $betaPlugins = $Matches[1]
    $extra = ($nodes | Select-Object -Skip 2 | ForEach-Object { "`r`n[[instance]]`r`nspec = `"servers/$_.toml`"`r`n$betaPlugins`r`n" }) -join ''
    $supervisor = [regex]::Replace($supervisor, $betaBlock, { param($m) if ($nodes.Count -ge 2) { $m.Value + $extra } else { '' } }, 'Multiline')
    $supervisor = $supervisor.Replace('{CONTROL_PORT}', [string]($BasePort + 90)).
        Replace('{API_PORT}', [string]($BasePort + 91)).Replace('{CONTROLLER_PORT}', [string]($BasePort + 80)).
        Replace('{PLUGIN_DIR}', (Join-Path $root 'plugins')).Replace('{MANIFEST}', (Join-Path $root 'manifest.json'))
    if ($updates) { $supervisor = $supervisor.Replace('# update_config = "update.toml"', 'update_config = "update.toml"  ') }
    Set-Content -LiteralPath (Join-Path $DataRoot 'supervisor.toml') -Value $supervisor -Encoding ASCII
    $plan = (Get-Content -LiteralPath (Join-Path $root 'config\sector-plan.example.json') -Raw)
    Set-Content -LiteralPath (Join-Path $DataRoot 'sector-plan.json') -Value $plan -Encoding ASCII
    [ordered]@{ schema = 'heimdall.install.v1'; cluster = $cluster; controllerPort = $BasePort + 80
        apiPort = $BasePort + 91; controlPort = $BasePort + 90; dedicatedServer = $ds; world = $source
        created = (Get-Date).ToString('o') } | ConvertTo-Json | Set-Content -LiteralPath $settingsPath -Encoding ASCII
    Write-Step "setup saved in $DataRoot"
    Write-Access
}

# ---- Who can join: -Public, -LocalOnly, -MaxPlayers, -OpenFirewall (L4-23) ----

function Set-SessionValue([xml] $Config, [string] $Name, [string] $Value) {
    $session = $Config.DocumentElement.SelectSingleNode('SessionSettings')
    if ($null -eq $session) { $session = $Config.CreateElement('SessionSettings'); [void]$Config.DocumentElement.AppendChild($session) }
    $element = $session.SelectSingleNode($Name)
    if ($null -eq $element) { $element = $Config.CreateElement($Name); [void]$session.AppendChild($element) }
    $element.InnerText = $Value
}

function Get-ServerConfigs {
    # One entry per server: its name, cfg path and the values that decide who can join.
    foreach ($spec in @(Get-ChildItem -LiteralPath (Join-Path $DataRoot 'servers') -File -Filter '*.toml' -ErrorAction SilentlyContinue | Sort-Object Name)) {
        $cfg = Join-Path $DataRoot "servers\$($spec.BaseName)\instance\SpaceEngineers-Dedicated.cfg"
        if (-not (Test-Path -LiteralPath $cfg)) { continue }
        [xml]$xml = Get-Content -LiteralPath $cfg -Raw
        $root = $xml.DocumentElement
        [pscustomobject]@{ Node = $spec.BaseName; Path = $cfg; Xml = $xml
            IP = [string]$root.SelectSingleNode('IP').InnerText
            OnlineMode = [string]$root.SelectSingleNode('SessionSettings/OnlineMode').InnerText
            MaxPlayers = [string]$root.SelectSingleNode('SessionSettings/MaxPlayers').InnerText
            SteamPort = [int]$root.SelectSingleNode('SteamPort').InnerText
            GamePort = [int]$root.SelectSingleNode('ServerPort').InnerText }
    }
}

function Set-RemoteApiLoopback([xml] $Config) {
    # Keen binds its Remote API to RemoteApiIP, and to every network card when
    # that is empty or 0.0.0.0. Returns $true when it had to be put back.
    $root = $Config.DocumentElement
    $api = $root.SelectSingleNode('RemoteApiIP')
    if ($null -ne $api -and $api.InnerText.Trim() -eq '127.0.0.1') { return $false }
    if ($null -eq $api) { $api = $Config.CreateElement('RemoteApiIP'); [void]$root.AppendChild($api) }
    $api.InnerText = '127.0.0.1'
    $true
}

function Repair-RemoteApiBind {
    # At every start (Heimdall stopped): a hand-edited cfg can't open the Remote
    # API to the network. The supervisor refuses such a cfg anyway; this fixes it.
    foreach ($server in @(Get-ServerConfigs)) {
        if (Set-RemoteApiLoopback $server.Xml) {
            $server.Xml.Save($server.Path)
            Protect-File $server.Path
            Write-Step "$($server.Node): RemoteApiIP was not 127.0.0.1; set it back (the Remote API stays on this PC)"
        }
    }
}

function Close-Firewall {
    # -LocalOnly: remove the rules -OpenFirewall made, if there are any. Needs
    # admin and a typed yes; without admin it prints the one command to run.
    $group = 'Heimdall (Space Engineers servers)'
    $rules = @(Get-NetFirewallRule -Group $group -ErrorAction SilentlyContinue)
    if (-not $rules.Count) { return }
    $command = "Remove-NetFirewallRule -Group '$group'"
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) {
        Write-Host "The servers are local only now, but $($rules.Count) Windows Firewall rule(s) from -OpenFirewall still allow their UDP ports. Removing them needs an administrator: open PowerShell with ""Run as administrator"" and run:" -ForegroundColor Yellow
        Write-Host "  $command"
        Write-Host 'Nothing was changed in the firewall.'
        return
    }
    Write-Host "This removes the $($rules.Count) Windows Firewall rule(s) in the group '$group' that -OpenFirewall added."
    $answer = $null
    try { $answer = Read-Host 'Remove them? Type yes to continue' } catch { }
    if ("$answer".Trim() -ne 'yes') { Write-Host "No firewall rules were removed. To remove them later, as administrator: $command"; return }
    Remove-NetFirewallRule -Group $group
    Write-Step "removed $($rules.Count) firewall rule(s) in the group '$group'"
}

function Set-ServerAccess {
    # -Public / -LocalOnly / -MaxPlayers on an existing setup: rewrite each
    # server's cfg (Heimdall must be stopped: the servers read it at start).
    if (@(Get-Running).Count) { Stop-WithHelp 'Heimdall is running. Run .\Stop-Heimdall.ps1 first, then .\Start-Heimdall.ps1 again with the same options.' }
    foreach ($server in @(Get-ServerConfigs)) {
        $root = $server.Xml.DocumentElement
        if ($Public -or $LocalOnly) {
            $ip = $root.SelectSingleNode('IP')
            if ($null -eq $ip) { $ip = $server.Xml.CreateElement('IP'); [void]$root.AppendChild($ip) }
            $ip.InnerText = if ($Public) { '0.0.0.0' } else { '127.0.0.1' }
            Set-SessionValue $server.Xml 'OnlineMode' $(if ($Public) { 'PUBLIC' } else { 'PRIVATE' })
        }
        if ($MaxPlayers) { Set-SessionValue $server.Xml 'MaxPlayers' ([string]$MaxPlayers) }
        # The Remote API runs admin commands: always back on this PC only (L9-11 note 6).
        Set-RemoteApiLoopback $server.Xml | Out-Null
        $server.Xml.Save($server.Path)
        Protect-File $server.Path
    }
    if ($Public) { Write-Step 'every server now lets players join from other PCs (IP 0.0.0.0, OnlineMode PUBLIC)' }
    if ($LocalOnly) { Write-Step 'every server is now local only (IP 127.0.0.1, OnlineMode PRIVATE)' }
    if ($MaxPlayers) { Write-Step "every server now allows $MaxPlayers players" }
}

function Write-Access {
    # Say plainly who can join, and for public servers which ports to forward.
    $servers = @(Get-ServerConfigs)
    $open = @($servers | Where-Object { $_.IP -and $_.IP -ne '127.0.0.1' })
    if (-not $open.Count) {
        Write-Step 'LOCAL ONLY: players on other PCs cannot join. To let them join, run .\Start-Heimdall.ps1 -Public (with Heimdall stopped).'
        return
    }
    Write-Step 'players can join from other PCs. On your router, forward these UDP ports to this PC:'
    foreach ($server in $open) {
        Write-Step ("  {0}: UDP {1} (game) and UDP {2} (Steam){3}" -f $server.Node, $server.GamePort, $server.SteamPort,
            $(if ($server.MaxPlayers) { ", up to $($server.MaxPlayers) players" } else { '' }))
    }
    Write-Step '  Players join with <your public address>:<game port>. Never forward the other Heimdall ports (Remote API, Controller, console): they stay on this PC.'
    $local = @($servers | Where-Object { -not $_.IP -or $_.IP -eq '127.0.0.1' })
    foreach ($server in $local) { Write-Step "  $($server.Node) is still local only (IP 127.0.0.1)." }
}

function Open-Firewall {
    # Inbound Windows Firewall rules for exactly the public servers' UDP ports,
    # in one rule group so they are easy to find and remove. Needs admin; asks first.
    $open = @(Get-ServerConfigs | Where-Object { $_.IP -and $_.IP -ne '127.0.0.1' })
    if (-not $open.Count) { Stop-WithHelp 'No server is public, so there is nothing to open. Use -Public first (or together with -OpenFirewall).' }
    $group = 'Heimdall (Space Engineers servers)'
    $commands = @("Remove-NetFirewallRule -Group '$group' -ErrorAction SilentlyContinue") + @($open | ForEach-Object {
        "New-NetFirewallRule -Group '$group' -DisplayName 'Heimdall $($_.Node) (UDP $($_.GamePort), $($_.SteamPort))' -Direction Inbound -Action Allow -Protocol UDP -LocalPort $($_.GamePort),$($_.SteamPort)" })
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) {
        Write-Host 'Windows Firewall rules need an administrator. Open PowerShell with "Run as administrator" and run:' -ForegroundColor Yellow
        $commands | ForEach-Object { Write-Host "  $_" }
        Write-Host 'Nothing was changed. (To remove the rules later: Remove-NetFirewallRule -Group ''Heimdall (Space Engineers servers)'')'
        return
    }
    Write-Host 'This adds Windows Firewall rules that let other PCs reach these UDP ports:'
    $open | ForEach-Object { Write-Host "  $($_.Node): UDP $($_.GamePort) and $($_.SteamPort)" }
    $answer = $null
    try { $answer = Read-Host 'Add them? Type yes to continue' } catch { }
    if ("$answer".Trim() -ne 'yes') { Write-Host 'No firewall rules were added.'; return }
    Remove-NetFirewallRule -Group $group -ErrorAction SilentlyContinue
    foreach ($server in $open) {
        $null = New-NetFirewallRule -Group $group -DisplayName "Heimdall $($server.Node) (UDP $($server.GamePort), $($server.SteamPort))" `
            -Direction Inbound -Action Allow -Protocol UDP -LocalPort $server.GamePort, $server.SteamPort
    }
    Write-Step "added $($open.Count) firewall rule(s) in the group '$group'"
}

function Start-Part([string] $Name, [string] $Exe, [string[]] $Arguments) {
    # `heimdall-host launch` starts the program with no console window and its
    # output appended to data\logs\<name>-<time>.log, which the supervisor
    # caps in size ([logs] in supervisor.toml).
    $log = Join-Path $logs "$Name-$stamp.log"
    $reply = & $hostExe launch $log $Exe @Arguments
    if ($LASTEXITCODE -ne 0 -or "$reply" -notmatch 'pid=(\d+)') { Stop-WithHelp "Could not start the $Name ($Exe): $reply" }
    $process = Get-Process -Id ([int]$Matches[1]) -ErrorAction SilentlyContinue
    if (-not $process) { Stop-WithHelp "The $Name stopped as soon as it started. See $log" }
    # The path we launched, not $process.Path: on a busy PC a just-started
    # process can report no path yet, and Stop-Heimdall would then not
    # recognise it and leave it running.
    $entry = [ordered]@{ name = $Name; pid = $process.Id; path = (Resolve-Path -LiteralPath $Exe).Path
        started = $process.StartTime.ToString('o') }
    $started.Add($entry)
    $launched.Add($entry)
    $started | ConvertTo-Json | Set-Content -LiteralPath $runningPath -Encoding ASCII
    $process
}

function Get-Owned($Entry) {
    # Only the exact process this script started: same PID, path and start time.
    $process = Get-Process -Id $Entry.pid -ErrorAction SilentlyContinue
    if ($process -and $process.Path -ieq $Entry.path -and
        [math]::Abs(($process.StartTime - [datetime]$Entry.started).TotalSeconds) -lt 2) { $process }
}

function Get-Refusal([string] $Log) {
    # The supervisor prints why it stopped as its last lines (for example an
    # OFFLINE world or a bad setting); show those, not just the log's name.
    $lines = @(Get-Content -LiteralPath $Log -ErrorAction SilentlyContinue | Where-Object { $_.Trim() })
    if (-not $lines.Count) { return "    (its log is empty: $Log)" }
    (@($lines | Select-Object -Last 6) | ForEach-Object { "    $_" }) -join "`r`n"
}

function Stop-FailedStart {
    # A start that fails leaves nothing running that THIS run launched. A live
    # supervisor is left alone: it owns the game servers, and .\Stop-Heimdall.ps1
    # saves them before stopping. Parts from an earlier start are never touched.
    if (-not $script:launched -or -not $launched.Count) { return }
    # (The entries are ordered dictionaries: filter with a script block, since
    # Where-Object's property form doesn't see dictionary keys.)
    if (@($launched | Where-Object { $_.name -eq 'supervisor' -and (Get-Owned $_) }).Count) {
        Write-Host 'The supervisor is still running. Stop everything with .\Stop-Heimdall.ps1.' -ForegroundColor Yellow
        return
    }
    foreach ($name in 'desktop', 'controller') {
        foreach ($entry in @($launched | Where-Object { $_.name -eq $name })) {
            $process = Get-Owned $entry
            if (-not $process) { continue }
            if ($name -eq 'desktop') { [void]$process.CloseMainWindow(); [void]$process.WaitForExit(5000) }
            if (-not $process.HasExited) { $process.Kill(); [void]$process.WaitForExit(10000) }
            Write-Host "  - closed the $name this start had opened (pid $($entry.pid))" -ForegroundColor Yellow
        }
    }
    $left = @($started | Where-Object { Get-Owned $_ })
    if ($left.Count) { $left | ConvertTo-Json | Set-Content -LiteralPath $runningPath -Encoding ASCII }
    else { Remove-Item -LiteralPath $runningPath -Force -ErrorAction SilentlyContinue }
}

function Remove-OldLogs {
    # Keep the logs of the last five starts of each part.
    foreach ($part in 'controller', 'supervisor', 'desktop') {
        Get-ChildItem -LiteralPath $logs -File -Filter "$part-*.log" -ErrorAction SilentlyContinue |
            Group-Object { $_.Name -replace '^[a-z]+-(\d{8}-\d{6}).*$', '$1' } |
            Sort-Object Name -Descending | Select-Object -Skip 5 |
            ForEach-Object { $_.Group | Remove-Item -Force -ErrorAction SilentlyContinue }
    }
}

function Sync-SunSettings([string] $Cluster, [string] $WorldName, [string[]] $Servers) {
    # The Atlas view shows one sun for the cluster: each server's Backup plugin
    # writes its sun direction (instance\heimdall\sun.json) stamped with the
    # world ID of sector-plan.json, and the Controller reads the first server's
    # (--atlas-sun). Done at every start, so installs made before this get it too.
    # Returns the Controller arguments to add.
    $tomlPath = Join-Path $DataRoot 'supervisor.toml'
    $toml = [IO.File]::ReadAllText($tomlPath)
    $before = $toml
    if ($toml -notmatch '(?m)^sun_world\s*=') {
        $toml = ([regex]'(?m)^(schema = 1\r?\n)').Replace($toml,
            "`$1sun_world = '$Cluster'   # the Atlas sun: the world ID in sector-plan.json`r`n", 1)
    }
    $planPath = Join-Path $DataRoot 'sector-plan.json'
    # A plan world needs schemaVersion 2, and schema 2 needs each root sector's
    # role. A schema-1 plan has only root sectors, which it compiles as space, so
    # the upgrade (version 2, role "space", the world) means the same plan.
    $plan = $null
    try { $plan = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($planPath)) } catch { }
    if (-not $plan) {
        Write-Warning 'data\sector-plan.json is not valid JSON; the Atlas sun is left out.'
    } elseif (-not $plan.world) {
        $sectors = @($plan.universe.sectors)
        $flat = -not @($sectors | Where-Object { $_.parent -or $_.world }).Count -and -not $plan.universe.generalSector
        if ($plan.schemaVersion -ne 1 -or -not $flat) {
            Write-Warning 'data\sector-plan.json has no world; add "world": {"id": "<cluster ID>", "name": "<world>"} for the Atlas sun.'
        } else {
            foreach ($sector in $sectors) {
                if (-not $sector.role) { $sector | Add-Member -NotePropertyName role -NotePropertyValue 'space' }
            }
            $plan.schemaVersion = 2
            $upgraded = [ordered]@{ world = [ordered]@{ id = $Cluster; name = [string]$WorldName } }
            foreach ($property in $plan.PSObject.Properties) { $upgraded[$property.Name] = $property.Value }
            $json = ConvertTo-Json -InputObject $upgraded -Depth 30
            [IO.File]::WriteAllText($planPath, $json, (New-Object Text.UTF8Encoding $false))
        }
    }
    $added = @()
    if ($Servers.Count -gt 1) {
        $added += @('--atlas-sun', (Join-Path $DataRoot "servers\$($Servers[0])\instance\heimdall\sun.json"))
    }
    # Optional: data\atlas-lobby.json describes an Atlas lobby world one of the
    # servers runs ({"worldId","name","host":"<server>",...}). Its sun is that server's.
    $lobbyPath = Join-Path $DataRoot 'atlas-lobby.json'
    if (Test-Path -LiteralPath $lobbyPath) {
        $lobby = $null
        try { $lobby = [IO.File]::ReadAllText($lobbyPath) | ConvertFrom-Json } catch { }
        if (-not $lobby -or "$($lobby.worldId)" -notmatch '^[A-Za-z0-9_-]{1,64}$' -or $Servers -notcontains "$($lobby.host)") {
            Write-Warning "data\atlas-lobby.json needs a worldId of [A-Za-z0-9_-] and a host that is one of: $($Servers -join ', '). The lobby is left out."
        } else {
            $spec = [regex]::Escape("spec = `"servers/$($lobby.host).toml`"")
            if ($toml -notmatch "(?m)^$spec\r?\nsun_world = '$([regex]::Escape($lobby.worldId))'") {
                $toml = [regex]::Replace($toml, "(?m)^($spec\r?\n)(sun_world = '[^']*'\r?\n)?", "`$1sun_world = '$($lobby.worldId)'`r`n")
            }
            $added += @('--atlas-lobby', $lobbyPath, '--lobby-sun', (Join-Path $DataRoot "servers\$($lobby.host)\instance\heimdall\sun.json"))
        }
    }
    if ($toml -ne $before) { [IO.File]::WriteAllText($tomlPath, $toml, [Text.Encoding]::ASCII) }
    $added
}

function Invoke-Start {
    Assert-Private
    $settings = Get-Content -LiteralPath $settingsPath -Raw | ConvertFrom-Json
    $alive = @(Get-Running)
    $script:logs = Join-Path $DataRoot 'logs'
    New-Item -ItemType Directory -Force $logs | Out-Null
    $script:stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $script:started = [Collections.Generic.List[object]]::new()
    $script:launched = [Collections.Generic.List[object]]::new()   # started by this run only
    $tokenFile = Join-Path $DataRoot 'operator.token'
    $desktopArgs = @([string]$settings.controllerPort, '--operator-token-file', $tokenFile,
        '--supervisor-state', (Join-Path $DataRoot 'state\supervisor'), '--supervisor-api', [string]$settings.apiPort, '--page', 'servers')
    if ($alive.Count) {
        $names = @($alive | ForEach-Object name)
        if (-not $NoDesktop -and $names -notcontains 'desktop' -and $names -contains 'supervisor') {
            # Started without the console (for example at logon): just open it.
            foreach ($entry in $alive) { $started.Add($entry) }
            $null = Start-Part 'desktop' (Join-Path $bin 'heimdall-desktop.exe') $desktopArgs
            Write-Host 'Heimdall is already running; opened the console (Servers page).'
            return
        }
        Write-Host "Heimdall is already running ($($names -join ', ')). Use .\Stop-Heimdall.ps1 first to restart it."
        return
    }
    Remove-OldLogs

    Write-Host 'Starting Heimdall'
    Repair-RemoteApiBind
    # One backup vault per server (the Backup plugin's heimdall\backups\vault),
    # so the Controller indexes archives for `!backup list` and restores.
    $vaults = @(Get-ChildItem -LiteralPath (Join-Path $DataRoot 'servers') -Filter '*.toml' -File -ErrorAction SilentlyContinue |
        Sort-Object Name | ForEach-Object {
            "$($_.BaseName)=$(Join-Path $DataRoot "servers\$($_.BaseName)\instance\heimdall\backups\vault")" })
    if ($vaults.Count) { $env:HEIMDALL_BACKUP_VAULTS = $vaults -join ';' }
    $controllerArgs = @('serve', "127.0.0.1:$($settings.controllerPort)",
        (Join-Path $DataRoot 'state\authority.db'), $settings.cluster, '--operator-token-file', $tokenFile,
        '--sector-plan', (Join-Path $DataRoot 'sector-plan.json'), '--sector-revision', '1')
    # Cleanup preview (read-only): the Backup plugin keeps the first server's
    # observation current; the policy is data\cleanup-policy.json.
    $policy = Join-Path $DataRoot 'cleanup-policy.json'
    if (-not (Test-Path -LiteralPath $policy)) {
        Copy-Item -LiteralPath (Join-Path $root 'config\cleanup-policy.example.json') -Destination $policy
        Protect-File $policy
    }
    $firstServer = Get-ChildItem -LiteralPath (Join-Path $DataRoot 'servers') -Filter '*.toml' -File -ErrorAction SilentlyContinue |
        Sort-Object Name | Select-Object -First 1
    if ($firstServer) {
        $controllerArgs += @('--cleanup-observation',
            (Join-Path $DataRoot "servers\$($firstServer.BaseName)\instance\heimdall\cleanup-observation.json"),
            '--cleanup-policy', $policy)
    }
    # Player transfer (off by default): one switch in supervisor.toml. The
    # supervisor stages the client-mod plugin and the crossing settings; the
    # Controller needs the matching flag.
    # -PublicHost: saved as the top-level public_host in supervisor.toml (it
    # must come before the first [section]); later starts keep it.
    if ($PublicHost) {
        $isName = $PublicHost -match '^(?=.{1,253}$)[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$'
        $parsed = $null
        $isAddress = [Net.IPAddress]::TryParse($PublicHost, [ref]$parsed)
        if (-not ($isName -or $isAddress)) {
            Stop-WithHelp "-PublicHost '$PublicHost' must be a host name or an IP address, without a port (each server's game port is added)."
        }
        $tomlPath = Join-Path $DataRoot 'supervisor.toml'
        $lines = [Collections.Generic.List[string]]::new([string[]](Get-Content -LiteralPath $tomlPath))
        $line = 'public_host = "' + $PublicHost + '"'
        $at = -1
        for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i] -match '^\s*#?\s*public_host\s*=') { $at = $i; break } }
        $firstSection = -1
        for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i] -match '^\s*\[') { $firstSection = $i; break } }
        if ($at -ge 0 -and ($firstSection -lt 0 -or $at -lt $firstSection)) { $lines[$at] = $line }
        elseif ($firstSection -ge 0) { $lines.Insert($firstSection, $line); $lines.Insert($firstSection + 1, '') }
        else { $lines.Add($line) }
        Set-Content -LiteralPath $tomlPath -Value $lines -Encoding ASCII
        Write-Step "players join at $PublicHost (public_host in supervisor.toml)"
    } elseif ((Select-String -LiteralPath (Join-Path $DataRoot 'supervisor.toml') -Pattern '^\s*player_transfer\s*=\s*true\b' -ErrorAction SilentlyContinue) -and -not (Select-String -LiteralPath (Join-Path $DataRoot 'supervisor.toml') -Pattern '^\s*public_host\s*=' -ErrorAction SilentlyContinue)) {
        Write-Step 'public_host is not set: players are sent between servers at this PC''s LAN address only. Remote players need .\Start-Heimdall.ps1 -PublicHost <your address>.'
    }
    $transferOn = Select-String -LiteralPath (Join-Path $DataRoot 'supervisor.toml') -Pattern '^\s*player_transfer\s*=\s*true\b' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($transferOn) {
        $controllerArgs += '--player-transfer'
        Write-Step 'player transfer is on (supervisor.toml)'
    }
    $serverNames = @(Get-ChildItem -LiteralPath (Join-Path $DataRoot 'servers') -Filter '*.toml' -File -ErrorAction SilentlyContinue |
        Sort-Object Name | ForEach-Object BaseName)
    $controllerArgs += @(Sync-SunSettings $settings.cluster (Split-Path ([string]$settings.world) -Leaf) $serverNames)
    $controller = Start-Part 'controller' (Join-Path $bin 'heimdall-controller.exe') $controllerArgs
    $deadline = (Get-Date).AddSeconds(30)
    do {
        Start-Sleep -Milliseconds 500
        if ($controller.HasExited) { Stop-WithHelp "The Controller stopped. See $logs\controller-$stamp.log" }
        $healthy = $false
        try {
            $request = [Net.HttpWebRequest]::Create("http://127.0.0.1:$($settings.controllerPort)/health")
            $request.Timeout = 2000; $request.Proxy = $null
            $response = $request.GetResponse(); $healthy = [int]$response.StatusCode -eq 200; $response.Close()
        } catch { }
    } until ($healthy -or (Get-Date) -gt $deadline)
    if (-not $healthy) { Stop-WithHelp "The Controller did not answer within 30 s. See $logs\controller-$stamp.log" }
    Write-Step "Controller ready on 127.0.0.1:$($settings.controllerPort)"

    $supervisorLog = Join-Path $logs "supervisor-$stamp.log"
    $supervisor = Start-Part 'supervisor' $hostExe @('supervise', (Join-Path $DataRoot 'supervisor.toml'))
    # The supervisor checks every setting before it starts a server, and refuses
    # within a second or two if one is wrong: catch that before opening the console.
    $settle = (Get-Date).AddSeconds(5)
    while (-not $supervisor.HasExited -and (Get-Date) -lt $settle) { Start-Sleep -Milliseconds 250 }
    if ($supervisor.HasExited) {
        Stop-WithHelp @('The supervisor refused to start. It said:', (Get-Refusal $supervisorLog), "Fix that, then run .\Start-Heimdall.ps1 again. Full log: $supervisorLog")
    }
    Write-Step 'supervisor started; your servers are starting (this takes a minute or two)'

    if (-not $NoDesktop) {
        $null = Start-Part 'desktop' (Join-Path $bin 'heimdall-desktop.exe') $desktopArgs
        Write-Step 'desktop console opened (Servers page)'
    }

    # Report when both servers are ready: wait at least as long as the
    # supervisor gives a world to load ([timeouts] ready_seconds), plus a minute.
    $readySeconds = 300
    $match = Select-String -LiteralPath (Join-Path $DataRoot 'supervisor.toml') -Pattern '^\s*ready_seconds\s*=\s*(\d+)' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($match) { $readySeconds = [int]$match.Matches[0].Groups[1].Value }
    $deadline = (Get-Date).AddSeconds([math]::Max(360, $readySeconds + 60))
    $statusFile = Join-Path $DataRoot 'state\supervisor\status.json'
    do {
        Start-Sleep -Seconds 3
        if ($supervisor.HasExited) {
            Stop-WithHelp @('The supervisor stopped. It said:', (Get-Refusal $supervisorLog), "Full log: $supervisorLog")
        }
        $nodes = @()
        if (Test-Path -LiteralPath $statusFile) { try { $nodes = @(Read-JsonArray $statusFile) } catch { } }
        $ready = @($nodes | Where-Object state -EQ 'ready')
    } until (($nodes.Count -and $ready.Count -eq $nodes.Count) -or (Get-Date) -gt $deadline)
    foreach ($node in $nodes) {
        Write-Step ("{0}: {1}" -f $node.node, $node.state)
        if ($node.incident) { Write-Step "  what happened and what to do: $($node.incident)" }
    }
    if ($nodes.Count -and $ready.Count -eq $nodes.Count) {
        Write-Host "Heimdall is running: all $($nodes.Count) servers are ready."
    } else {
        Write-Host "Not every server is ready yet. Check the Servers page, or $logs."
    }
}

try {
    if ($RepairPermissions) {
        if (@(Get-Running).Count) { Stop-WithHelp 'Heimdall is running. Run .\Stop-Heimdall.ps1 first, then .\Start-Heimdall.ps1 -RepairPermissions.' }
        Write-Host 'Making the Heimdall folders private to you (this can take a minute)'
        Protect-Heimdall
        Write-Host 'Done: only you, SYSTEM and Administrators can change Heimdall now. Start it with .\Start-Heimdall.ps1'
        exit 0
    }
    if ($Public -and $LocalOnly) { Stop-WithHelp 'Use -Public or -LocalOnly, not both.' }
    if (-not (Test-Path -LiteralPath $settingsPath)) {
        Invoke-FirstRun
    } elseif ($Public -or $LocalOnly -or $MaxPlayers) {
        Write-Host 'Changing who can join'
        Set-ServerAccess
        Write-Access
        if ($LocalOnly) { Close-Firewall }
    }
    if ($OpenFirewall) { Open-Firewall }
    Invoke-Start
} catch {
    Write-Host ''
    if ($_.Exception.Data['ownerHelp']) {
        Write-Host $_.Exception.Message -ForegroundColor Yellow
    } else {
        Write-Host "Heimdall could not start: $($_.Exception.Message)" -ForegroundColor Yellow
        Write-Host 'If this keeps happening, send this message and the newest files in data\logs.' -ForegroundColor Yellow
    }
    try { Stop-FailedStart } catch { Write-Warning "Could not close what this start opened: $($_.Exception.Message). Run .\Stop-Heimdall.ps1." }
    exit 1
}
