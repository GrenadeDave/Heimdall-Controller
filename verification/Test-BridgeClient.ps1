param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/bridge-client-tests'),
    # The Rust Controller binary. When it exists, the suite also runs the
    # destination worker against it on a loopback port in L1's range.
    [string] $Controller = '',
    [int] $Port = 27150
)

# Offline proof for the L1 slice B destination bridge client. Compiles the
# shipped engine-free Destination sources with the framework csc. No Keen.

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
    (Join-Path $destination 'DestinationWorker.cs'),
    (Join-Path $destination 'HoldTracker.cs'),
    (Join-Path $destination 'ParkedBook.cs'),
    (Join-Path $destination 'ConcealLeases.cs'),
    (Join-Path $destination 'TransferPayload.cs'),
    (Join-Path $destination 'SdkEvents.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Shared/Engine/SaveEvidence.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Fence/SourceWorker.cs'),
    (Join-Path $projectRoot 'verification/HeimdallBridgeClientTests.cs')
)
foreach ($path in $sources) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
}

$exe = Join-Path $folder 'HeimdallBridgeClientTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @(
    '/nologo', '/langversion:5', '/target:exe', '/optimize+',
    ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll'
) + ($sources | ForEach-Object { '"' + $_ + '"' })
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) {
    Write-Output ("bridge-client-tests compilation=failed exit=" + $LASTEXITCODE)
    exit 1
}

$scratch = Join-Path $folder 'scratch'
New-Item -ItemType Directory -Path $scratch -Force | Out-Null
$summary = Join-Path $folder 'bridge-client-tests.json'
$fixtures = Join-Path $projectRoot 'verification/fixtures'
$arguments = @($fixtures, $scratch, $summary)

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
        $deadline = (Get-Date).AddSeconds(20)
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
Write-Output ("bridge-client-tests exit=" + $code + " summary=" + $summary)
exit $code
