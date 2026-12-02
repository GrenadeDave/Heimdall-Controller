<#
Stops Heimdall cleanly: every server saves its world (proven on disk) and
shuts down, then the console and the Controller are closed.

  .\Stop-Heimdall.ps1
  .\Stop-Heimdall.ps1 -DataRoot <folder>   # if you used a custom one
#>
param([string] $DataRoot)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
if (-not $DataRoot) { $DataRoot = Join-Path $root 'data' }
$runningPath = Join-Path $DataRoot 'running.json'
if (-not (Test-Path -LiteralPath $runningPath)) { Write-Host 'Heimdall is not running.'; return }
function Read-JsonArray([string] $Path) {
    # Windows PowerShell's ConvertFrom-Json returns a JSON array as ONE
    # object; enumerate it so callers always get the elements.
    $value = Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
    foreach ($item in $value) { $item }
}
$entries = @(Read-JsonArray $runningPath)

function Get-Owned($Entry) {
    # Only the exact process Start-Heimdall started: same PID, path and start time.
    $process = Get-Process -Id $Entry.pid -ErrorAction SilentlyContinue
    if ($process -and $process.Path -ieq $Entry.path -and
        [math]::Abs(($process.StartTime - [datetime]$Entry.started).TotalSeconds) -lt 2) { $process }
}

Write-Host 'Stopping Heimdall'
$supervisorEntry = $entries | Where-Object name -EQ 'supervisor'
$supervisor = if ($supervisorEntry) { Get-Owned $supervisorEntry }
if ($supervisor) {
    Write-Host '  - asking every server to save and stop (this can take a few minutes)'
    & (Join-Path $root 'bin\heimdall-host.exe') ctl (Join-Path $DataRoot 'supervisor.toml') shutdown | Out-Null
    if (-not $supervisor.WaitForExit(600000)) {
        Write-Warning 'The supervisor did not finish within 10 minutes; it is left running. Check the Servers page.'
        return
    }
    $statusFile = Join-Path $DataRoot 'state\supervisor\status.json'
    if (Test-Path -LiteralPath $statusFile) {
        foreach ($node in @(Read-JsonArray $statusFile)) {
            Write-Host ("  - {0}: {1} ({2})" -f $node.node, $node.state, $node.last_exit)
        }
    }
}
foreach ($name in 'desktop', 'controller') {
    $entry = $entries | Where-Object name -EQ $name
    $process = if ($entry) { Get-Owned $entry }
    if ($process) {
        if ($name -eq 'desktop') { [void]$process.CloseMainWindow(); [void]$process.WaitForExit(5000) }
        if (-not $process.HasExited) { $process.Kill(); [void]$process.WaitForExit(10000) }
        Write-Host "  - $name closed"
    }
}
Remove-Item -LiteralPath $runningPath -Force
Write-Host 'Heimdall is stopped.'
