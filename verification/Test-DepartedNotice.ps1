param(
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/departed-notice-tests')
)

# L1-13 offline proof: the transfer source tells L2's backup plugin that grids
# left (heimdall.backup.v1.departed), and a player's restore on the source is then
# refused (original-departed). Compiles the shipped Fence DepartedNotice.cs with
# L2's shipped RestoreGuard.cs and Vault.cs (framework csc, C# 5). No Keen.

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

$sources = @(
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Fence/DepartedNotice.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Backup/RestoreGuard.cs'),
    (Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Backup/Vault.cs'),
    (Join-Path $projectRoot 'verification/HeimdallDepartedNoticeTests.cs')
)
foreach ($path in $sources) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "missing input: $path" }
}

$exe = Join-Path $folder 'HeimdallDepartedNoticeTests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @(
    '/nologo', '/langversion:5', '/target:exe', '/optimize+',
    ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll'
) + ($sources | ForEach-Object { '"' + $_ + '"' })
[System.IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [System.Text.Encoding]::ASCII)
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) {
    Write-Output ("departed-notice-tests compilation=failed exit=" + $LASTEXITCODE)
    exit 1
}

& $exe $folder
$code = $LASTEXITCODE
Write-Output ("departed-notice-tests exit=" + $code + " folder=" + $folder)
exit $code
