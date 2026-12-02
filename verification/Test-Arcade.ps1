param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/arcade-tests'),
    # The Rust Controller binary. When it exists, the suite also runs the
    # node's banking lane against it on a loopback port.
    [string] $Controller = '',
    [int] $Port = 27880
)

# Offline proof for L8 A1 (the arcade wallet): compiles the shipped engine-free
# Heimdall.Native.Arcade core and L1's bridge client with the framework csc and
# runs them against a fake world (credits + bank_seq). No Keen.

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$env:TMP = $env:TEMP

$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $csc)) { throw "csc.exe not found at $csc" }
if (-not (Test-Path -LiteralPath $OutputRoot)) {
    New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
}
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path
$folder = Join-Path $resolved (Get-Date -Format 'yyyyMMdd-HHmmss')
New-Item -ItemType Directory -Path $folder -Force | Out-Null

$destination = Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Destination'
$sources = @(
    (Join-Path $destination 'StagingFiles.cs'),
    (Join-Path $destination 'ActivationGrant.cs'),
    (Join-Path $destination 'BridgeCredential.cs'),
    (Join-Path $destination 'TransferWire.cs'),
    (Join-Path $destination 'BridgeClient.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Arcade/ArcadeCore.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Arcade/ArcadeGames.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Arcade/SnakeSim.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Arcade/ArcadeReplay.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Arcade/TowerDropSim.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Arcade/UraniumRushSim.cs'),
    (Join-Path $projectRoot 'verification/HeimdallArcadeTests.cs')
)
foreach ($path in $sources) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
}

# The SDK refuses a command whose usage is over 128 characters or whose summary is over 256
# (HeimdallCommands.Register throws, and Keen crashes at plugin Init), so check every
# registration here: the suite below never registers through the SDK.
$plugin = Get-Content -LiteralPath (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Arcade/ArcadePlugin.cs') -Raw
$registrations = [regex]::Matches($plugin, 'Register\(\s*"(\w+)",\s*"((?:[^"\\]|\\.)*)",\s*"((?:[^"\\]|\\.)*)"')
$tooLong = @($registrations | Where-Object { $_.Groups[2].Value.Length -gt 128 -or $_.Groups[3].Value.Length -gt 256 } | ForEach-Object { $_.Groups[1].Value + ' usage=' + $_.Groups[2].Value.Length + ' summary=' + $_.Groups[3].Value.Length })
if ($registrations.Count -lt 20 -or $tooLong.Count -gt 0) {
    Write-Output ("arcade-tests registrations=" + $registrations.Count + " too-long=" + ($tooLong -join ', '))
    exit 1
}
Write-Output ("arcade-tests registrations=" + $registrations.Count + " all within the SDK limits")

$exe = Join-Path $folder 'HeimdallArcadeTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @(
    '/nologo', '/langversion:5', '/target:exe', '/optimize+',
    ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll'
) + ($sources | ForEach-Object { '"' + $_ + '"' })
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) {
    Write-Output ("arcade-tests compilation=failed exit=" + $LASTEXITCODE)
    exit 1
}

$summary = Join-Path $folder 'arcade-tests.json'
$arguments = @($summary)
$process = $null
try {
    if ($Controller -and (Test-Path -LiteralPath $Controller -PathType Leaf)) {
        $database = Join-Path $folder 'authority.db'
        $token = Join-Path $folder 'operator.token'   # absent: the Controller creates it
        $stdout = Join-Path $folder 'controller.stdout.txt'
        $stderr = Join-Path $folder 'controller.stderr.txt'
        $process = Start-Process -FilePath $Controller -PassThru -NoNewWindow `
            -RedirectStandardOutput $stdout -RedirectStandardError $stderr `
            -ArgumentList @('serve', "127.0.0.1:$Port", ('"' + $database + '"'), '00000000000000000000000000000001',
                            '--operator-token-file', ('"' + $token + '"'))
        $started = $process.StartTime
        $deadline = (Get-Date).AddSeconds(90)
        while (-not ((Test-Path $stdout) -and (Get-Content $stdout -Raw) -match 'listening=')) {
            if ($process.HasExited -or (Get-Date) -gt $deadline) {
                throw ("controller did not start: " + (Get-Content $stderr -Raw))
            }
            Start-Sleep -Milliseconds 100
        }
        $arguments += @('--controller', "http://127.0.0.1:$Port", '--operator-token-file', $token)
        Write-Output ("controller pid=" + $process.Id + " started=" + $started.ToString('o') + " port=" + $Port)
    }
    else {
        Write-Output "controller=not-run (pass -Controller <heimdall-controller.exe>)"
    }

    & $exe @arguments
    $code = $LASTEXITCODE
}
finally {
    # Stop only the process this script started, identified by PID and start time.
    if ($process -ne $null -and -not $process.HasExited) {
        $live = Get-Process -Id $process.Id -ErrorAction SilentlyContinue
        if ($live -ne $null -and $live.StartTime -eq $started) {
            Stop-Process -Id $process.Id -Force
        }
    }
}
Write-Output ("arcade-tests exit=" + $code + " summary=" + $summary)
exit $code


