<#
Turns off Heimdall's start at logon (see Install-HeimdallAutostart.ps1).
It doesn't stop a Heimdall that is running now; use Stop-Heimdall.ps1 for that.

  .\Uninstall-HeimdallAutostart.ps1
#>
param(
    [string] $DataRoot,
    [string] $TaskName = 'Heimdall autostart'
)

$ErrorActionPreference = 'Stop'
if (-not $DataRoot) { $DataRoot = Join-Path $PSScriptRoot 'data' }
try {
    $task = Get-ScheduledTask -TaskName $TaskName -TaskPath '\' -ErrorAction SilentlyContinue
    if ($task) {
        Unregister-ScheduledTask -TaskName $TaskName -TaskPath '\' -Confirm:$false
        Write-Host "Heimdall will no longer start at logon (removed '$TaskName' from Task Scheduler)."
    } else {
        Write-Host 'Heimdall was not set to start at logon.'
    }
    $vbs = Join-Path $DataRoot 'autostart\Start-Heimdall-Hidden.vbs'
    if (Test-Path -LiteralPath $vbs) { Remove-Item -LiteralPath $vbs -Force }
} catch {
    Write-Host "Autostart could not be removed: $($_.Exception.Message)" -ForegroundColor Yellow
    exit 1
}
