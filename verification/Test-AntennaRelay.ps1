[CmdletBinding()]
param(
    [string]$OutDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $root '.tmp/p15-antenna-relay'
}
$fixture = Join-Path $PSScriptRoot 'fixtures/antenna-relay-workload.json'
$simulator = Join-Path $PSScriptRoot 'Simulate-AntennaRelay.ps1'
$script:failures = 0
$script:checks = 0

function Assert-Equal([string]$Name, $Expected, $Actual) {
    $script:checks++
    if ([string]$Expected -ne [string]$Actual) {
        Write-Host "FAIL $Name expected='$Expected' actual='$Actual'"
        $script:failures++
    }
    else {
        Write-Host "ok   $Name = $Actual"
    }
}

function Assert-True([string]$Name, [bool]$Condition, [string]$Detail = '') {
    $script:checks++
    if (-not $Condition) {
        Write-Host "FAIL $Name $Detail"
        $script:failures++
    }
    else {
        Write-Host "ok   $Name"
    }
}

function Get-Message($Results, [string]$Id) {
    return @($Results.messages | Where-Object { $_.id -eq $Id })[0]
}

function Get-DropCount($Results, [string]$MessageId, [string]$Reason) {
    return @($Results.drops | Where-Object { $_.messageId -eq $MessageId -and $_.reason -eq $Reason }).Count
}

function Get-RecipientText($Results, [string]$MessageId) {
    return ((@($Results.deliveries | Where-Object { $_.messageId -eq $MessageId } | ForEach-Object { $_.recipient } | Sort-Object)) -join ',')
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Write-Host '== baseline workload =='
try {
    & $simulator -WorkloadPath $fixture -OutDir $OutDir | Out-Host
}
catch {
    Write-Host "FAIL simulator threw: $_"
    exit 1
}
$resultsPath = Join-Path $OutDir 'results.json'
if (-not (Test-Path -LiteralPath $resultsPath)) {
    Write-Host "FAIL missing $resultsPath"
    exit 1
}
$r = Get-Content -Raw -LiteralPath $resultsPath | ConvertFrom-Json

Assert-Equal 'summary.messages' 54 $r.summary.messages
Assert-Equal 'summary.admitted' 30 $r.summary.admitted
Assert-Equal 'summary.deliveries' 21 $r.summary.deliveries
Assert-Equal 'summary.deliveredMessages' 13 $r.summary.deliveredMessages
Assert-Equal 'summary.duplicates' 1 $r.summary.duplicates
Assert-Equal 'summary.duplicateDeliveries' 0 $r.summary.duplicateDeliveries
Assert-Equal 'summary.crossGroupDeliveries' 0 $r.summary.crossGroupDeliveries
Assert-Equal 'summary.expired' 2 $r.summary.expired
Assert-Equal 'summary.rateLimited' 20 $r.summary.rateLimited
Assert-Equal 'summary.queueFull' 12 $r.summary.queueFull
Assert-Equal 'summary.backlogMax' 8 $r.summary.backlogMax
Assert-Equal 'summary.backlogMaxMs' 35 $r.summary.backlogMaxMs

Assert-Equal 'normal.messages' 13 $r.perClass.normal.messages
Assert-Equal 'normal.deliveredMessages' 6 $r.perClass.normal.deliveredMessages
Assert-Equal 'normal.deliveries' 7 $r.perClass.normal.deliveries
Assert-Equal 'normal.duplicates' 1 $r.perClass.normal.duplicates
Assert-Equal 'normal.drops' 12 $r.perClass.normal.drops
Assert-Equal 'normal.p95Ms' 2 $r.perClass.normal.latencyMs.p95

Assert-Equal 'burst.messages' 40 $r.perClass.burst.messages
Assert-Equal 'burst.deliveredMessages' 7 $r.perClass.burst.deliveredMessages
Assert-Equal 'burst.deliveries' 14 $r.perClass.burst.deliveries
Assert-Equal 'burst.rateLimited' 20 $r.perClass.burst.rateLimited
Assert-Equal 'burst.queueFull' 12 $r.perClass.burst.queueFull
Assert-Equal 'burst.expired' 1 $r.perClass.burst.expired
Assert-True 'burst p95 bounded' ([double]$r.perClass.burst.latencyMs.p95 -ge 30 -and [double]$r.perClass.burst.latencyMs.p95 -le 40) "p95=$($r.perClass.burst.latencyMs.p95)"

Write-Host ''
Write-Host '== delivery and lifecycle cases =='
Assert-Equal 'm1 targeted delivery' 'b1' (Get-RecipientText $r 'm1')
Assert-Equal 'm1 deliveries' 1 (Get-Message $r 'm1').deliveries
Assert-Equal 'm1 status' 'delivered' (Get-Message $r 'm1').status

Assert-Equal 'm2 faction delivery' 'b1' (Get-RecipientText $r 'm2')
Assert-Equal 'm2 faction mismatch drops' 2 (Get-DropCount $r 'm2' 'faction-mismatch')
Assert-Equal 'm2 status' 'partial' (Get-Message $r 'm2').status

Assert-Equal 'm3 everyone delivery' 'b1,b2' (Get-RecipientText $r 'm3')
Assert-Equal 'm3 unpowered drop' 1 (Get-DropCount $r 'm3' 'unpowered')

Assert-Equal 'm4 cross-group drop' 1 (Get-DropCount $r 'm4' 'cross-group')
Assert-Equal 'm4 no delivery' 0 (Get-Message $r 'm4').deliveries
Assert-Equal 'm4 status' 'dropped' (Get-Message $r 'm4').status

Assert-Equal 'm5 unpowered sender' 1 (Get-DropCount $r 'm5' 'unpowered')
Assert-Equal 'm5 status' 'rejected' (Get-Message $r 'm5').status

Assert-Equal 'm6 stale recipient' 1 (Get-DropCount $r 'm6' 'stale')
Assert-Equal 'm6 no delivery' 0 (Get-Message $r 'm6').deliveries

Assert-Equal 'm7 post-ownership faction delivery' 'b1' (Get-RecipientText $r 'm7')
Assert-Equal 'm7 status' 'partial' (Get-Message $r 'm7').status
Assert-Equal 'a2 owner after change' 'p1' (@($r.atlasHealth.endpoints | Where-Object { $_.endpointId -eq 'a2' })[0]).ownerId
Assert-Equal 'a2 faction after change' 'RED' (@($r.atlasHealth.endpoints | Where-Object { $_.endpointId -eq 'a2' })[0]).factionId

Assert-Equal 'm8 power-loss delivery' 'b2' (Get-RecipientText $r 'm8')
Assert-Equal 'm8 unpowered recipient' 1 (Get-DropCount $r 'm8' 'unpowered')

Assert-Equal 'm9 host-offline drop' 1 (Get-DropCount $r 'm9' 'host-offline')
Assert-Equal 'm9 no delivery' 0 (Get-Message $r 'm9').deliveries
Assert-Equal 'm10 reconnect delivery' 'b1' (Get-RecipientText $r 'm10')
Assert-Equal 'm10 status' 'delivered' (Get-Message $r 'm10').status

Assert-Equal 'retransmit suppressed' 1 $r.summary.duplicates
Assert-Equal 'retransmit id' 'm1' $r.duplicateAttempts[0].messageId
Assert-Equal 'retransmit did not redeliver' 1 (Get-Message $r 'm1').deliveries
Assert-Equal 'm11 expired drop' 1 (Get-DropCount $r 'm11' 'expired')
Assert-Equal 'm11 status' 'rejected' (Get-Message $r 'm11').status

Assert-Equal 'm12 no-access drop' 1 (Get-DropCount $r 'm12' 'no-access')
Assert-Equal 'm12 status' 'rejected' (Get-Message $r 'm12').status
Assert-Equal 'm13 not-working drop' 1 (Get-DropCount $r 'm13' 'not-working')
Assert-Equal 'm13 status' 'dropped' (Get-Message $r 'm13').status

$deliveryKeys = @($r.deliveries | ForEach-Object { "$($_.messageId)|$($_.recipient)" })
Assert-Equal 'unique delivery keys' $deliveryKeys.Count (@($deliveryKeys | Sort-Object -Unique).Count)
Assert-True 'no delivery to sender-owned endpoint' (@($r.deliveries | Where-Object { $_.recipient -in @('a1', 'a2') }).Count -eq 0)
Assert-True 'all deliveries same scope group' (@($r.deliveries | Where-Object { $_.recipient -eq 'c1' }).Count -eq 0)

Write-Host ''
Write-Host '== Atlas health projection =='
Assert-Equal 'atlas.sampleAgeMs' 40 $r.atlasHealth.sampleAgeMs
Assert-Equal 'atlas.scope.syncGroup' 'sg-alpha' $r.atlasHealth.scope.syncGroup
Assert-Equal 'atlas.scope.hosts' 'A,B' (($r.atlasHealth.scope.hosts) -join ',')
Assert-Equal 'atlas.scope.endpointCount' 4 $r.atlasHealth.scope.endpointCount
Assert-Equal 'atlas.scope.onlineCount' 4 $r.atlasHealth.scope.onlineCount
Assert-Equal 'atlas.scope.staleCount' 0 $r.atlasHealth.scope.staleCount
Assert-Equal 'atlas.relay.backlogMax' 8 $r.atlasHealth.relay.backlogMax
Assert-Equal 'atlas.relay.duplicates' 1 $r.atlasHealth.relay.duplicates
Assert-Equal 'atlas.relay.crossGroupDeliveries' 0 $r.atlasHealth.relay.crossGroupDeliveries
Assert-True 'atlas endpoint b1 present' (@($r.atlasHealth.endpoints | Where-Object { $_.endpointId -eq 'b1' }).Count -eq 1)

Write-Host ''
Write-Host '== Everyone disabled (opt-in gate) =='
$variantWorkload = Get-Content -Raw -LiteralPath $fixture | ConvertFrom-Json
$variantWorkload.config.everyoneEnabled = $false
$variantPath = Join-Path $OutDir 'everyone-disabled.json'
$variantWorkload | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $variantPath -Encoding UTF8
$variantOut = Join-Path $OutDir 'everyone-disabled'
try {
    & $simulator -WorkloadPath $variantPath -OutDir $variantOut | Out-Host
}
catch {
    Write-Host "FAIL disabled simulator threw: $_"
    exit 1
}
$disabled = Get-Content -Raw -LiteralPath (Join-Path $variantOut 'results.json') | ConvertFrom-Json
Assert-Equal 'disabled summary.deliveries' 4 $disabled.summary.deliveries
Assert-Equal 'disabled m3 status' 'rejected' (Get-Message $disabled 'm3').status
Assert-Equal 'disabled m8 status' 'rejected' (Get-Message $disabled 'm8').status
Assert-Equal 'disabled m3 reason' 1 (Get-DropCount $disabled 'm3' 'everyone-disabled')
Assert-Equal 'disabled m8 reason' 1 (Get-DropCount $disabled 'm8' 'everyone-disabled')
Assert-Equal 'disabled burst deliveries' 0 $disabled.perClass.burst.deliveries
Assert-Equal 'disabled m1 still delivered' 'b1' (Get-RecipientText $disabled 'm1')
Assert-Equal 'disabled m2 still delivered' 'b1' (Get-RecipientText $disabled 'm2')
Assert-Equal 'disabled m7 still delivered' 'b1' (Get-RecipientText $disabled 'm7')
Assert-Equal 'disabled m10 still delivered' 'b1' (Get-RecipientText $disabled 'm10')
Assert-Equal 'disabled everyone reason count' 42 ([int]$disabled.summary.dropsByReason.'everyone-disabled')

Write-Host ''
if ($script:failures -gt 0) {
    Write-Host "$($script:failures) of $($script:checks) checks failed."
    exit 1
}
Write-Host "$($script:checks) checks passed."
exit 0
