[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$WorkloadPath,
    [Parameter(Mandatory = $true)][string]$OutDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-HasProperty($Object, [string]$Name) {
    return $null -ne $Object.PSObject.Properties[$Name]
}

function Get-Percentile($Values, [double]$Percentile) {
    $sorted = @($Values | Sort-Object)
    if ($sorted.Count -eq 0) { return $null }
    $rank = [int][Math]::Ceiling(($Percentile / 100.0) * $sorted.Count) - 1
    $rank = [Math]::Max(0, [Math]::Min($rank, $sorted.Count - 1))
    return [double]$sorted[$rank]
}

$resolvedWorkload = (Resolve-Path -LiteralPath $WorkloadPath).Path
$workload = Get-Content -Raw -LiteralPath $resolvedWorkload | ConvertFrom-Json

if ([string]$workload.schema -ne 'heimdall.antenna-workload.v1') {
    throw "unsupported workload schema: $($workload.schema)"
}
if (-not (Get-HasProperty $workload 'config')) { throw 'workload.config is required' }
if (-not (Get-HasProperty $workload 'hosts')) { throw 'workload.hosts is required' }
if (-not (Get-HasProperty $workload 'endpoints')) { throw 'workload.endpoints is required' }

$cfg = $workload.config
$requiredConfig = @('endpointTtlMs', 'queueCapacity', 'relayServiceMs', 'networkDelayMs', 'rateCapacity', 'rateRefillPerSec', 'maxPayloadBytes', 'maxEveryoneRecipients', 'everyoneEnabled', 'healthSampleAtMs', 'reportAtMs')
foreach ($name in $requiredConfig) {
    if (-not (Get-HasProperty $cfg $name)) { throw "workload.config.$name is required" }
}
if ([int]$cfg.queueCapacity -lt 1) { throw 'queueCapacity must be at least 1' }
if ([double]$cfg.endpointTtlMs -le 0) { throw 'endpointTtlMs must be positive' }

$hostMap = @{}
foreach ($hostRecord in @($workload.hosts)) {
    $id = [string]$hostRecord.id
    if ([string]::IsNullOrWhiteSpace($id)) { throw 'host id must not be empty' }
    if ($hostMap.ContainsKey($id)) { throw "duplicate host id: $id" }
    $hostMap[$id] = $hostRecord
}

$endpointMap = @{}
foreach ($endpoint in @($workload.endpoints)) {
    $id = [string]$endpoint.id
    if ([string]::IsNullOrWhiteSpace($id)) { throw 'endpoint id must not be empty' }
    if ($endpointMap.ContainsKey($id)) { throw "duplicate endpoint id: $id" }
    if (-not $hostMap.ContainsKey([string]$endpoint.hostId)) { throw "endpoint $id references unknown host $($endpoint.hostId)" }
    foreach ($required in @('syncGroup', 'ownerId', 'factionId', 'powered', 'working', 'lastSeenAtMs')) {
        if (-not (Get-HasProperty $endpoint $required)) { throw "endpoint $id is missing $required" }
    }
    $endpointMap[$id] = $endpoint
}

# Expand the compact burst generator into explicit messages so every event has a stable id.
$messages = [System.Collections.Generic.List[object]]::new()
if (Get-HasProperty $workload 'messages') {
    foreach ($message in @($workload.messages)) { $messages.Add($message) }
}
if (Get-HasProperty $workload 'generators') {
    foreach ($generator in @($workload.generators)) {
        if ([string]$generator.type -ne 'burst') { throw "unsupported generator type: $($generator.type)" }
        for ($i = 1; $i -le [int]$generator.count; $i++) {
            $expires = [double]$generator.expiresAtMs
            if ((Get-HasProperty $generator 'expireIndex') -and $i -eq [int]$generator.expireIndex) {
                $expires = [double]$generator.expireAtMs
            }
            $messages.Add([pscustomobject]@{
                id             = ("{0}-{1:D2}" -f ([string]$generator.prefix), $i)
                atMs           = [double]$generator.atMs
                sourceEndpoint = [string]$generator.sourceEndpoint
                senderId       = [string]$generator.senderId
                scope          = [string]$generator.scope
                payloadHash    = ("{0}-hash-{1}" -f ([string]$generator.prefix), $i)
                bytes          = [int]$generator.bytes
                expiresAtMs    = $expires
                trafficClass   = [string]$generator.trafficClass
            })
        }
    }
}

$messageOrder = @()
$order = 0
foreach ($message in $messages) {
    $messageOrder += [pscustomobject]@{ Message = $message; Order = $order }
    $order++
}
$orderedMessages = @($messageOrder | Sort-Object @{ Expression = { [double]$_.Message.atMs } }, @{ Expression = { $_.Order } })
$orderedEvents = @()
if (Get-HasProperty $workload 'events') {
    $orderedEvents = @($workload.events | Sort-Object @{ Expression = { [double]$_.atMs } })
}

$queues = @{}
$rateBuckets = @{}
$seenMessages = @{}
$deliveredKeys = @{}
$deliveries = [System.Collections.Generic.List[object]]::new()
$drops = [System.Collections.Generic.List[object]]::new()
$duplicates = [System.Collections.Generic.List[object]]::new()
$records = [System.Collections.Generic.List[object]]::new()
$recordMap = @{}
$reasonCounts = @{}
$maxQueueDepth = 0
$maxQueueWait = 0.0

$stats = [pscustomobject]@{
    messages            = 0
    admitted            = 0
    deliveredMessages   = 0
    deliveries          = 0
    duplicates          = 0
    duplicateDeliveries = 0
    drops               = 0
    expired             = 0
    rateLimited         = 0
    queueFull           = 0
    crossGroupDeliveries = 0
}

foreach ($wrapped in $orderedMessages) {
    $message = $wrapped.Message
    $id = [string]$message.id
    if ([string]::IsNullOrWhiteSpace($id)) { throw 'message id must not be empty' }
    if (-not (Get-HasProperty $message 'trafficClass') -or [string]::IsNullOrWhiteSpace([string]$message.trafficClass)) {
        throw "message $id is missing trafficClass"
    }
    if (-not $recordMap.ContainsKey($id)) {
        $record = [pscustomobject]@{
            id                  = $id
            scope               = [string]$message.scope
            trafficClass        = [string]$message.trafficClass
            atMs                = [double]$message.atMs
            status              = 'pending'
            expectedRecipients  = 0
            deliveries          = 0
            drops               = 0
            admitted            = $false
            expired             = $false
            rateLimited         = $false
            queueFull           = $false
        }
        $records.Add($record)
        $recordMap[$id] = $record
    }
}

function Add-Drop([string]$MessageId, [string]$Recipient, [string]$Reason, [double]$AtMs, [string]$TrafficClass) {
    $drops.Add([pscustomobject]@{
        messageId    = $MessageId
        recipient    = $Recipient
        reason       = $Reason
        atMs         = $AtMs
        trafficClass = $TrafficClass
    })
    $script:stats.drops++
    if ($script:reasonCounts.ContainsKey($Reason)) {
        $script:reasonCounts[$Reason]++
    }
    else {
        $script:reasonCounts[$Reason] = 1
    }
    if ($script:recordMap.ContainsKey($MessageId)) {
        $script:recordMap[$MessageId].drops++
    }
    if ($Reason -eq 'expired') {
        $script:stats.expired++
        if ($script:recordMap.ContainsKey($MessageId)) { $script:recordMap[$MessageId].expired = $true }
    }
    if ($Reason -eq 'rate-limited') {
        $script:stats.rateLimited++
        if ($script:recordMap.ContainsKey($MessageId)) { $script:recordMap[$MessageId].rateLimited = $true }
    }
    if ($Reason -eq 'queue-full') {
        $script:stats.queueFull++
        if ($script:recordMap.ContainsKey($MessageId)) { $script:recordMap[$MessageId].queueFull = $true }
    }
}

function Get-Refusal($Endpoint, [string]$Scope, $Source, [double]$NowMs) {
    if (-not $script:hostMap[[string]$Endpoint.hostId].online) { return 'host-offline' }
    if ([string]$Endpoint.syncGroup -ne [string]$Source.syncGroup) { return 'cross-group' }
    if ($Scope -eq 'faction' -and [string]$Endpoint.factionId -ne [string]$Source.factionId) { return 'faction-mismatch' }
    if (-not [bool]$Endpoint.powered) { return 'unpowered' }
    if (-not [bool]$Endpoint.working) { return 'not-working' }
    if (($NowMs - [double]$Endpoint.lastSeenAtMs) -gt [double]$script:cfg.endpointTtlMs) { return 'stale' }
    if ((Get-HasProperty $Endpoint 'accepts') -and -not (@($Endpoint.accepts) -contains $Scope)) { return 'scope-refused' }
    return $null
}

function Get-SourceRefusal($Message, $Source, [double]$NowMs) {
    if ($null -eq $Source) { return 'unknown-source' }
    if (-not $script:hostMap[[string]$Source.hostId].online) { return 'host-offline' }
    if (-not [bool]$Source.powered) { return 'unpowered' }
    if (-not [bool]$Source.working) { return 'not-working' }
    if (($NowMs - [double]$Source.lastSeenAtMs) -gt [double]$script:cfg.endpointTtlMs) { return 'stale' }
    if (-not (Get-HasProperty $Source 'access')) { return 'no-access' }
    $sender = [string]$Message.senderId
    if ([string]$Source.ownerId -ne $sender -and -not (@($Source.access) -contains $sender)) { return 'no-access' }
    if ([string]$Message.scope -notin @('targeted', 'faction', 'everyone')) { return 'invalid-scope' }
    if ([string]$Message.scope -eq 'everyone' -and -not [bool]$script:cfg.everyoneEnabled) { return 'everyone-disabled' }
    if ([int]$Message.bytes -gt [int]$script:cfg.maxPayloadBytes) { return 'payload-too-large' }
    if ([double]$Message.expiresAtMs -le $NowMs) { return 'expired' }
    return $null
}

function Take-Token([string]$Key, [double]$NowMs) {
    if (-not $script:rateBuckets.ContainsKey($Key)) {
        $script:rateBuckets[$Key] = [pscustomobject]@{
            tokens = [double]$script:cfg.rateCapacity
            lastMs = 0.0
        }
    }
    $bucket = $script:rateBuckets[$Key]
    $elapsed = [Math]::Max(0.0, $NowMs - [double]$bucket.lastMs)
    $bucket.tokens = [Math]::Min([double]$script:cfg.rateCapacity, [double]$bucket.tokens + ($elapsed * [double]$script:cfg.rateRefillPerSec / 1000.0))
    $bucket.lastMs = $NowMs
    if ([double]$bucket.tokens -lt 1.0) { return $false }
    $bucket.tokens -= 1.0
    return $true
}

function Expand-Recipients($Message, $Source, [double]$NowMs) {
    $recipients = [System.Collections.Generic.List[object]]::new()
    $scope = [string]$Message.scope
    $id = [string]$Message.id
    $class = [string]$Message.trafficClass

    if ($scope -eq 'targeted') {
        $targetId = [string]$Message.targetEndpoint
        if (-not $script:endpointMap.ContainsKey($targetId)) {
            Add-Drop $id 'target' 'unknown-target' $NowMs $class
            return $recipients
        }
        $target = $script:endpointMap[$targetId]
        $refusal = Get-Refusal $target $scope $Source $NowMs
        if ($null -ne $refusal) {
            Add-Drop $id $targetId $refusal $NowMs $class
            return $recipients
        }
        $recipients.Add($target)
        return $recipients
    }

    foreach ($endpoint in @($script:endpointMap.Values)) {
        if ([string]$endpoint.id -eq [string]$Source.id) { continue }
        if ([string]$endpoint.ownerId -eq [string]$Message.senderId) { continue }
        if ([string]$endpoint.syncGroup -ne [string]$Source.syncGroup) { continue }
        $refusal = Get-Refusal $endpoint $scope $Source $NowMs
        if ($null -ne $refusal) {
            Add-Drop $id ([string]$endpoint.id) $refusal $NowMs $class
            continue
        }
        $recipients.Add($endpoint)
    }

    if ($scope -eq 'everyone') {
        $cap = [int]$script:cfg.maxEveryoneRecipients
        if ($recipients.Count -gt $cap) {
            for ($i = $cap; $i -lt $recipients.Count; $i++) {
                Add-Drop $id ([string]$recipients[$i].id) 'everyone-cap' $NowMs $class
            }
            $capped = [System.Collections.Generic.List[object]]::new()
            for ($i = 0; $i -lt $cap; $i++) { $capped.Add($recipients[$i]) }
            return $capped
        }
    }
    return $recipients
}

function Get-Queue([string]$HostId) {
    if (-not $script:queues.ContainsKey($HostId)) {
        $script:queues[$HostId] = [pscustomobject]@{
            items       = [System.Collections.Generic.Queue[object]]::new()
            nextDrainMs = 0.0
        }
    }
    return $script:queues[$HostId]
}

function Complete-QueuedItem($Item, [double]$DequeueMs) {
    $deliveredAt = $DequeueMs + [double]$script:cfg.networkDelayMs
    if ($deliveredAt -gt [double]$Item.expiresAtMs) {
        Add-Drop ([string]$Item.messageId) 'message' 'expired' $DeliveredAt ([string]$Item.trafficClass)
        return
    }
    foreach ($endpoint in $Item.recipients) {
        $refusal = Get-Refusal $endpoint ([string]$Item.scope) $Item.source $deliveredAt
        if ($null -ne $refusal) {
            Add-Drop ([string]$Item.messageId) ([string]$endpoint.id) $refusal $deliveredAt ([string]$Item.trafficClass)
            continue
        }
        $deliveryKey = "{0}|{1}" -f [string]$Item.messageId, [string]$endpoint.id
        if ($script:deliveredKeys.ContainsKey($deliveryKey)) {
            $script:stats.duplicateDeliveries++
            continue
        }
        $script:deliveredKeys[$deliveryKey] = $true
        if ([string]$endpoint.syncGroup -ne [string]$Item.source.syncGroup) {
            $script:stats.crossGroupDeliveries++
        }
        $latency = $deliveredAt - [double]$Item.sentAtMs
        $script:deliveries.Add([pscustomobject]@{
            messageId    = [string]$Item.messageId
            recipient    = [string]$endpoint.id
            hostId       = [string]$endpoint.hostId
            scope        = [string]$Item.scope
            trafficClass = [string]$Item.trafficClass
            sentAtMs     = [double]$Item.sentAtMs
            deliveredAtMs = $deliveredAt
            latencyMs    = $latency
            queueWaitMs  = $DequeueMs - [double]$Item.enqueuedAtMs
        })
        $script:stats.deliveries++
        if ($script:recordMap.ContainsKey([string]$Item.messageId)) {
            $script:recordMap[[string]$Item.messageId].deliveries++
        }
    }
}

function Drain-To([double]$UntilMs) {
    foreach ($queue in @($script:queues.Values)) {
        while ($queue.items.Count -gt 0 -and [double]$queue.nextDrainMs -le $UntilMs) {
            $item = $queue.items.Dequeue()
            $wait = [double]$queue.nextDrainMs - [double]$item.enqueuedAtMs
            if ($wait -gt $script:maxQueueWait) { $script:maxQueueWait = $wait }
            Complete-QueuedItem $item ([double]$queue.nextDrainMs)
            $queue.nextDrainMs += [double]$script:cfg.relayServiceMs
        }
    }
}

function Advance-To([double]$TargetMs) {
    while ($true) {
        $nextEventMs = [double]::PositiveInfinity
        if ($script:eventIndex -lt $script:orderedEvents.Count) {
            $nextEventMs = [double]$script:orderedEvents[$script:eventIndex].atMs
        }
        $nextDrainMs = [double]::PositiveInfinity
        foreach ($queue in @($script:queues.Values)) {
            if ($queue.items.Count -gt 0 -and [double]$queue.nextDrainMs -lt $nextDrainMs) {
                $nextDrainMs = [double]$queue.nextDrainMs
            }
        }
        $nextMs = [Math]::Min($nextEventMs, $nextDrainMs)
        if ($nextMs -gt $TargetMs) { break }
        if ($nextMs -eq [double]::PositiveInfinity) { break }

        # Apply state changes at the same instant before a queued delivery is revalidated.
        while ($script:eventIndex -lt $script:orderedEvents.Count -and [double]$script:orderedEvents[$script:eventIndex].atMs -le $nextMs) {
            Apply-Event $script:orderedEvents[$script:eventIndex]
            $script:eventIndex++
        }
        Drain-To $nextMs
    }
}

function Apply-Event($Event) {
    $type = [string]$Event.type
    switch ($type) {
        'ownership' {
            $endpoint = $script:endpointMap[[string]$Event.endpointId]
            if ($null -eq $endpoint) { throw "ownership event references unknown endpoint $($Event.endpointId)" }
            $endpoint.ownerId = [string]$Event.ownerId
            $endpoint.factionId = [string]$Event.factionId
            if (Get-HasProperty $Event 'access') { $endpoint.access = @($Event.access) }
        }
        'power' {
            $endpoint = $script:endpointMap[[string]$Event.endpointId]
            if ($null -eq $endpoint) { throw "power event references unknown endpoint $($Event.endpointId)" }
            $endpoint.powered = [bool]$Event.powered
        }
        'heartbeat' {
            $endpoint = $script:endpointMap[[string]$Event.endpointId]
            if ($null -eq $endpoint) { throw "heartbeat event references unknown endpoint $($Event.endpointId)" }
            $endpoint.lastSeenAtMs = [double]$Event.atMs
        }
        'working' {
            $endpoint = $script:endpointMap[[string]$Event.endpointId]
            if ($null -eq $endpoint) { throw "working event references unknown endpoint $($Event.endpointId)" }
            $endpoint.working = [bool]$Event.working
        }
        'host' {
            $hostRecord = $script:hostMap[[string]$Event.hostId]
            if ($null -eq $hostRecord) { throw "host event references unknown host $($Event.hostId)" }
            $hostRecord.online = [bool]$Event.online
            if ($hostRecord.online) {
                foreach ($endpoint in @($script:endpointMap.Values)) {
                    if ([string]$endpoint.hostId -eq [string]$Event.hostId) {
                        $endpoint.lastSeenAtMs = [double]$Event.atMs
                    }
                }
            }
        }
        default { throw "unsupported event type: $type" }
    }
}

$eventIndex = 0
$lastAdvanceTime = -1.0

foreach ($wrapped in $orderedMessages) {
    $message = $wrapped.Message
    $now = [double]$message.atMs
    $id = [string]$message.id
    $class = [string]$message.trafficClass
    $stats.messages++

    if ($now -gt $lastAdvanceTime) {
        Advance-To $now
        $lastAdvanceTime = $now
    }

    if ($seenMessages.ContainsKey($id)) {
        if ([string]$seenMessages[$id] -ne [string]$message.payloadHash) {
            Add-Drop $id 'message' 'message-id-conflict' $now $class
        }
        else {
            $stats.duplicates++
            $duplicates.Add([pscustomobject]@{
                messageId    = $id
                trafficClass = $class
                atMs         = $now
            })
        }
        continue
    }
    $seenMessages[$id] = [string]$message.payloadHash

    $source = $null
    if ($endpointMap.ContainsKey([string]$message.sourceEndpoint)) {
        $source = $endpointMap[[string]$message.sourceEndpoint]
    }
    $sourceRefusal = Get-SourceRefusal $message $source $now
    if ($null -ne $sourceRefusal) {
        $recordMap[$id].drops++
        $stats.drops++
        if ($reasonCounts.ContainsKey($sourceRefusal)) { $reasonCounts[$sourceRefusal]++ } else { $reasonCounts[$sourceRefusal] = 1 }
        if ($sourceRefusal -eq 'expired') {
            $stats.expired++
            $recordMap[$id].expired = $true
        }
        $drops.Add([pscustomobject]@{ messageId = $id; recipient = 'message'; reason = $sourceRefusal; atMs = $now; trafficClass = $class })
        continue
    }

    if (-not (Take-Token ([string]$message.senderId) $now)) {
        Add-Drop $id 'message' 'rate-limited' $now $class
        continue
    }

    $recordMap[$id].admitted = $true
    $stats.admitted++
    $recipients = @(Expand-Recipients $message $source $now)
    $recordMap[$id].expectedRecipients = $recipients.Count
    if ($recipients.Count -eq 0) { continue }

    $queue = Get-Queue ([string]$source.hostId)
    if ($queue.items.Count -ge [int]$cfg.queueCapacity) {
        Add-Drop $id 'message' 'queue-full' $now $class
        continue
    }
    if ($queue.items.Count -eq 0) { $queue.nextDrainMs = $now }
    $queue.items.Enqueue([pscustomobject]@{
        messageId    = $id
        source       = $source
        scope        = [string]$message.scope
        trafficClass = $class
        sentAtMs     = $now
        expiresAtMs  = [double]$message.expiresAtMs
        enqueuedAtMs = $now
        recipients   = $recipients
    })
    if ($queue.items.Count -gt $maxQueueDepth) { $maxQueueDepth = $queue.items.Count }
}

Advance-To ([double]$cfg.reportAtMs)

foreach ($record in $records) {
    if (-not $record.admitted) { $record.status = 'rejected'; continue }
    if ($record.deliveries -gt 0 -and $record.drops -gt 0) { $record.status = 'partial'; continue }
    if ($record.deliveries -gt 0) { $record.status = 'delivered'; continue }
    if ($record.drops -gt 0) { $record.status = 'dropped'; continue }
    $record.status = 'no-recipient'
}

$stats.deliveredMessages = @($records | Where-Object { $_.deliveries -gt 0 }).Count

if ($stats.crossGroupDeliveries -ne 0) { throw "contract violation: $($stats.crossGroupDeliveries) cross-group deliveries" }
if ($stats.duplicateDeliveries -ne 0) { throw "contract violation: $($stats.duplicateDeliveries) duplicate deliveries" }
if ($maxQueueDepth -gt [int]$cfg.queueCapacity) { throw "contract violation: queue depth $maxQueueDepth exceeds capacity $($cfg.queueCapacity)" }

$classSummary = [ordered]@{}
foreach ($class in @('normal', 'burst')) {
    $classRecords = @($records | Where-Object { $_.trafficClass -eq $class })
    $classDeliveries = @($deliveries | Where-Object { $_.trafficClass -eq $class })
    $classDrops = @($drops | Where-Object { $_.trafficClass -eq $class })
    $latencies = @($classDeliveries | ForEach-Object { [double]$_.latencyMs })
    $classSummary[$class] = [pscustomobject]@{
        messages           = $classRecords.Count
        deliveredMessages  = @($classRecords | Where-Object { $_.deliveries -gt 0 }).Count
        deliveries         = $classDeliveries.Count
        duplicates         = @($duplicates | Where-Object { $_.trafficClass -eq $class }).Count
        drops              = $classDrops.Count
        expired            = @($classDrops | Where-Object { $_.reason -eq 'expired' }).Count
        rateLimited        = @($classDrops | Where-Object { $_.reason -eq 'rate-limited' }).Count
        queueFull          = @($classDrops | Where-Object { $_.reason -eq 'queue-full' }).Count
        latencyMs          = [pscustomobject]@{
            p50 = Get-Percentile $latencies 50
            p95 = Get-Percentile $latencies 95
            max = if ($latencies.Count -gt 0) { [double]($latencies | Measure-Object -Maximum).Maximum } else { $null }
        }
    }
}

$allLatencies = @($deliveries | ForEach-Object { [double]$_.latencyMs })

$atlasEndpoints = @()
foreach ($endpoint in @($endpointMap.Values | Where-Object { $_.syncGroup -eq [string]$workload.syncGroup } | Sort-Object id)) {
    $age = [double]$cfg.reportAtMs - [double]$endpoint.lastSeenAtMs
    $state = 'online'
    if (-not [bool]$hostMap[[string]$endpoint.hostId].online) { $state = 'offline' }
    elseif (-not [bool]$endpoint.powered) { $state = 'unpowered' }
    elseif (-not [bool]$endpoint.working) { $state = 'not-working' }
    elseif ($age -gt [double]$cfg.endpointTtlMs) { $state = 'stale' }
    $endpointDeliveries = @($deliveries | Where-Object { $_.recipient -eq [string]$endpoint.id }).Count
    $endpointDrops = @($drops | Where-Object { $_.recipient -eq [string]$endpoint.id }).Count
    $atlasEndpoints += [pscustomobject]@{
        endpointId     = [string]$endpoint.id
        hostId         = [string]$endpoint.hostId
        scope          = [string]$endpoint.syncGroup
        state          = $state
        lastSeenAgeMs  = $age
        powered        = [bool]$endpoint.powered
        working        = [bool]$endpoint.working
        ownerId        = [string]$endpoint.ownerId
        factionId      = [string]$endpoint.factionId
        deliveries     = $endpointDeliveries
        drops          = $endpointDrops
    }
}

$atlasHealth = [pscustomobject]@{
    schema         = 'heimdall.atlas.antenna-health.v1'
    generatedAtMs  = [double]$cfg.reportAtMs
    lastSampleAtMs = [double]$cfg.healthSampleAtMs
    sampleAgeMs    = [double]$cfg.reportAtMs - [double]$cfg.healthSampleAtMs
    scope          = [pscustomobject]@{
        clusterId      = [string]$workload.clusterId
        syncGroup      = [string]$workload.syncGroup
        hosts          = @($atlasEndpoints | ForEach-Object { $_.hostId } | Sort-Object -Unique)
        endpointCount  = $atlasEndpoints.Count
        onlineCount    = @($atlasEndpoints | Where-Object { $_.state -eq 'online' }).Count
        staleCount     = @($atlasEndpoints | Where-Object { $_.state -eq 'stale' }).Count
        offlineCount   = @($atlasEndpoints | Where-Object { $_.state -eq 'offline' }).Count
        unpoweredCount = @($atlasEndpoints | Where-Object { $_.state -eq 'unpowered' }).Count
    }
    relay          = [pscustomobject]@{
        queueDepth       = (@($queues.Values | ForEach-Object { $_.items.Count }) | Measure-Object -Sum).Sum
        backlogMax       = $maxQueueDepth
        backlogMaxMs     = $maxQueueWait
        deliveries       = $stats.deliveries
        duplicates       = $stats.duplicates
        drops            = $stats.drops
        rateLimited      = $stats.rateLimited
        expired          = $stats.expired
        crossGroupDeliveries = $stats.crossGroupDeliveries
    }
    endpoints      = $atlasEndpoints
}

$result = [pscustomobject]@{
    schema          = 'heimdall.antenna-relay-results.v1'
    workload        = [string]$workload.clusterId
    generatedAtMs   = [double]$cfg.reportAtMs
    config          = $cfg
    summary         = [pscustomobject]@{
        messages             = $stats.messages
        admitted             = $stats.admitted
        deliveredMessages    = $stats.deliveredMessages
        deliveries           = $stats.deliveries
        duplicates           = $stats.duplicates
        duplicateDeliveries  = $stats.duplicateDeliveries
        drops                = $stats.drops
        expired              = $stats.expired
        rateLimited          = $stats.rateLimited
        queueFull            = $stats.queueFull
        crossGroupDeliveries = $stats.crossGroupDeliveries
        backlogMax           = $maxQueueDepth
        backlogMaxMs         = $maxQueueWait
        latencyMs            = [pscustomobject]@{
            p50 = Get-Percentile $allLatencies 50
            p95 = Get-Percentile $allLatencies 95
            max = if ($allLatencies.Count -gt 0) { [double]($allLatencies | Measure-Object -Maximum).Maximum } else { $null }
        }
        dropsByReason        = [pscustomobject]$reasonCounts
    }
    perClass        = [pscustomobject]$classSummary
    messages        = @($records)
    duplicateAttempts = @($duplicates)
    deliveries      = @($deliveries)
    drops           = @($drops)
    atlasHealth     = $atlasHealth
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$jsonPath = Join-Path $OutDir 'results.json'
$markdownPath = Join-Path $OutDir 'results.md'
$result | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $jsonPath -Encoding UTF8

$lines = [System.Collections.Generic.List[string]]::new()
$lines.Add('# Antenna relay offline simulation')
$lines.Add('')
$lines.Add("Workload: ``$($workload.clusterId)``  ")
$lines.Add("Report time: $($cfg.reportAtMs) ms  ")
$lines.Add("Endpoint TTL: $($cfg.endpointTtlMs) ms; queue capacity: $($cfg.queueCapacity); relay service: $($cfg.relayServiceMs) ms; network delay: $($cfg.networkDelayMs) ms")
$lines.Add('')
$lines.Add('| Class | Messages | Delivered msgs | Deliveries | Duplicates | Drops | Rate-limited | Queue-full | Expired | p95 ms |')
$lines.Add('|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|')
foreach ($class in @('normal', 'burst')) {
    $row = $classSummary[$class]
    $p95 = if ($null -eq $row.latencyMs.p95) { 'n/a' } else { [string]$row.latencyMs.p95 }
    $lines.Add("| $class | $($row.messages) | $($row.deliveredMessages) | $($row.deliveries) | $($row.duplicates) | $($row.drops) | $($row.rateLimited) | $($row.queueFull) | $($row.expired) | $p95 |")
}
$lines.Add('')
$lines.Add("Cross-group deliveries: **$($stats.crossGroupDeliveries)**; duplicate deliveries: **$($stats.duplicateDeliveries)**; max backlog: **$maxQueueDepth** messages / **$([Math]::Round($maxQueueWait, 1))** ms.")
$lines.Add('')
$lines.Add('## Case outcomes')
$lines.Add('')
$lines.Add('| Message | Scope | Status | Deliveries | Drops |')
$lines.Add('|---|---|---|---:|---:|')
foreach ($record in $records) {
    if ($record.id -like 'burst-*') { continue }
    $lines.Add("| $($record.id) | $($record.scope) | $($record.status) | $($record.deliveries) | $($record.drops) |")
}
$lines.Add('')
$lines.Add('## Atlas health projection')
$lines.Add('')
$lines.Add("Sample age: **$($atlasHealth.sampleAgeMs) ms**; scope: **$($atlasHealth.scope.syncGroup)**; endpoints: $($atlasHealth.scope.endpointCount); online: $($atlasHealth.scope.onlineCount); stale: $($atlasHealth.scope.staleCount); unpowered: $($atlasHealth.scope.unpoweredCount).")
$lines.Add('')
$lines.Add('| Endpoint | Host | State | Last seen age ms | Deliveries | Drops |')
$lines.Add('|---|---|---|---:|---:|---:|')
foreach ($endpoint in $atlasEndpoints) {
    $lines.Add("| $($endpoint.endpointId) | $($endpoint.hostId) | $($endpoint.state) | $([Math]::Round($endpoint.lastSeenAgeMs, 0)) | $($endpoint.deliveries) | $($endpoint.drops) |")
}
Set-Content -LiteralPath $markdownPath -Value $lines -Encoding UTF8

Write-Host "Antenna relay simulation: $($stats.messages) messages, $($stats.deliveries) deliveries, $($stats.drops) drops, $($stats.duplicates) duplicates."
Write-Host "Results: $jsonPath"
Write-Host "Summary: $markdownPath"
