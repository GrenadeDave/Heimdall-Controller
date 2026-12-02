param(
    # Where L5-19's Commands sources are read from: a commit or branch (git show), so an unmerged L5 build can be checked.
    [string] $Ref = 'HEAD',
    [string] $OutputRoot = (Join-Path $PSScriptRoot '../.tmp/panel-staff-l5')
)

# L7-13 offline cross-check of the staff tools: L5-19's shipped StaffForms and
# StaffBook (the caps snapshot and run's form check) compiled with the panel
# plugin's StaffWire and the client mod's staff logic, with the framework csc.
# No Keen, no Controller, no network.

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$env:TMP = $env:TEMP
$csc = Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if (-not (Test-Path -LiteralPath $csc)) { throw "csc.exe not found at $csc" }
New-Item -ItemType Directory -Path $OutputRoot -Force | Out-Null
$resolved = (Resolve-Path -LiteralPath $OutputRoot).Path
$folder = Join-Path $resolved (Get-Date -Format 'yyyyMMdd-HHmmss')
New-Item -ItemType Directory -Path $folder -Force | Out-Null

# L5's engine-free files, as they are at $Ref.
$commit = (& git -C $projectRoot rev-parse --verify ($Ref + '^{commit}')).Trim()
$l5 = Join-Path $folder 'l5'
New-Item -ItemType Directory -Path $l5 -Force | Out-Null
$l5Sources = @()
# StaffForms and StaffBook, and what they use: the command catalogue (CommandLine.cs), ExtensionCommand (SdkHost.cs) and its SdkWire.
foreach ($source in @('Heimdall.Native.Commands/StaffForms.cs', 'Heimdall.Native.Commands/StaffBook.cs', 'Heimdall.Native.Commands/CommandLine.cs',
                      'Heimdall.Native.Commands/SdkHost.cs', 'Heimdall.Sdk/SdkWire.cs')) {
    $text = & git -C $projectRoot show ($commit + ':heimdall/src/' + $source)
    if ($LASTEXITCODE -ne 0) { throw "missing at ${Ref}: $source" }
    $path = Join-Path $l5 (Split-Path $source -Leaf)
    [IO.File]::WriteAllText($path, (($text -join "`n") + "`n"), (New-Object Text.UTF8Encoding($false)))
    $l5Sources += $path
}
if ($l5Sources.Count -lt 2) { throw "StaffForms.cs and StaffBook.cs are not at $Ref ($commit)" }

$mod = Join-Path $projectRoot 'heimdall/client-mod/HeimdallClient/Data/Scripts/HeimdallClient'
$plugin = Join-Path $projectRoot 'heimdall/src/Heimdall.Native.Panel'
$sources = $l5Sources + @(
    (Join-Path $mod 'HeimdallPanelMessage.cs'), (Join-Path $mod 'HeimdallPanelStaff.cs'),
    (Join-Path $plugin 'PanelCore.cs'), (Join-Path $plugin 'PanelStaff.cs'),
    (Join-Path $PSScriptRoot 'HeimdallPanelStaffL5Tests.cs')
)
$exe = Join-Path $folder 'HeimdallPanelStaffL5Tests.exe'
$rsp = Join-Path $folder 'compile.rsp'
$rspText = @('/nologo', '/langversion:5', '/target:exe', '/optimize+', ('/out:"' + $exe + '"'),
    '/reference:System.dll', '/reference:System.Core.dll', '/reference:System.Web.Extensions.dll', '/reference:System.Drawing.dll') + ($sources | ForEach-Object { '"' + $_ + '"' })
[IO.File]::WriteAllText($rsp, ($rspText -join "`r`n"), [Text.Encoding]::ASCII)
Write-Output ('panel-staff-l5 l5=' + $commit + ' files=' + (($l5Sources | ForEach-Object { Split-Path $_ -Leaf }) -join ','))
& $csc ('@' + $rsp)
if ($LASTEXITCODE -ne 0) { Write-Output ('panel-staff-l5 compilation=failed exit=' + $LASTEXITCODE); exit 1 }
& $exe
exit $LASTEXITCODE
