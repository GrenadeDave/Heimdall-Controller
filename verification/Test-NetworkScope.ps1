param(
    # A real engine log from an earlier run. Parsing is checked; the live
    # socket checks are not applicable once that process is gone.
    [string] $LogPath = ''
)

# Self-test for verification/NetworkScope.ps1. The synthetic scopes exercise
# every failure branch; the optional real log proves the parser against the
# engine's own wording. No engine is started and no socket is opened.

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'NetworkScope.ps1')

$script:checks = 0
$script:failures = New-Object System.Collections.ArrayList
function Check([bool] $condition, [string] $message) {
    $script:checks++
    if (-not $condition) { [void]$script:failures.Add($message) }
    Write-Host (('  ' + $(if ($condition) { 'ok  ' } else { 'FAIL' }) + ' ' + $message))
}

function New-Scope {
    param(
        [string] $OnlineMode = 'OFFLINE',
        [string] $BindIp = '127.0.0.1',
        [bool] $SocketTable = $true,
        [object[]] $Listeners = @(),
        [object[]] $Udp = @(),
        [object[]] $External = @(),
        [object[]] $Inbound = @(),
        [object[]] $Api = @()
    )
    [pscustomobject]@{
        logPath           = ''
        processId         = 4242
        socketTable       = $SocketTable
        onlineMode        = $OnlineMode
        bindIp            = $BindIp
        bindPort          = 29601
        bindIpLoopback    = (Test-LoopbackAddress $BindIp)
        networkingService = 'Steam'
        publicIp          = '203.0.113.9'
        steamConnected    = $true
        tcpListeners      = $Listeners
        udpEndpoints      = $Udp
        connections       = @($External) + @($Inbound)
        externalPeers     = $External
        inboundPeers      = $Inbound
        apiEndpoints      = $Api
    }
}

function Endpoint([string] $Address, [int] $Port) {
    [pscustomobject]@{ address = $Address; port = $Port; loopback = (Test-LoopbackAddress $Address) }
}

function Peer([string] $RemoteAddress, [int] $RemotePort, [int] $LocalPort = 50000) {
    [pscustomobject]@{
        localAddress = '127.0.0.1'; localPort = $LocalPort
        remoteAddress = $RemoteAddress; remotePort = $RemotePort
        state = 'Established'; remoteLoopback = (Test-LoopbackAddress $RemoteAddress)
    }
}

$api = Endpoint '127.0.0.1' 29602
$loopbackListener = Endpoint '127.0.0.1' 29601
$steamPeer = Peer '203.0.113.5' 443

Write-Host '== baseline: OFFLINE, loopback listeners, one external Steam peer'
$baseline = New-Scope -Listeners @($loopbackListener, $api) -Api @($api) -External @($steamPeer)
$normal = Test-NetworkScope -Scope $baseline
Check $normal.passed 'non-strict gate accepts OFFLINE with a recorded Steam peer'
Check (@($normal.failures).Count -eq 0) 'non-strict gate reports no failure'
$strict = Test-NetworkScope -Scope $baseline -RequireNoExternalPeers
Check (-not $strict.passed) 'strict gate rejects the external Steam peer'
Check ((@($strict.failures) -join ' ') -match 'external peer') 'strict failure names the external peer'

Write-Host '== strict: OFFLINE, loopback only, no peers'
$isolated = New-Scope -Listeners @($api) -Api @($api) -Udp @($api)
$strictPass = Test-NetworkScope -Scope $isolated -RequireNoExternalPeers
Check $strictPass.passed 'strict gate accepts an isolated loopback-only session'

Write-Host '== negative branches'
$public = New-Scope -OnlineMode 'PUBLIC' -Listeners @($api) -Api @($api)
Check (-not (Test-NetworkScope -Scope $public).passed) 'PUBLIC session is refused'

$wildBind = New-Scope -BindIp '0.0.0.0' -Listeners @($api) -Api @($api)
Check (-not (Test-NetworkScope -Scope $wildBind).passed) 'non-loopback Bind IP is refused'

$badListener = New-Scope -Listeners @($api, (Endpoint '0.0.0.0' 29601)) -Api @($api)
Check (-not (Test-NetworkScope -Scope $badListener).passed) 'non-loopback TCP listener is refused'

$inbound = New-Scope -Listeners @($api) -Api @($api) -Inbound @((Peer '203.0.113.7' 51000 29601))
Check (-not (Test-NetworkScope -Scope $inbound).passed) 'inbound peer on the game port is refused'

$noApi = New-Scope -Listeners @($loopbackListener)
Check (-not (Test-NetworkScope -Scope $noApi).passed) 'missing Remote API listener fails closed'

$wildApi = New-Scope -Listeners @($loopbackListener) -Api @((Endpoint '0.0.0.0' 29602))
Check (-not (Test-NetworkScope -Scope $wildApi).passed) 'non-loopback Remote API listener is refused'

$noMode = New-Scope -OnlineMode '' -Listeners @($api) -Api @($api)
Check (-not (Test-NetworkScope -Scope $noMode).passed) 'missing OnlineMode fails closed'

$noTable = New-Scope -SocketTable $false -Listeners @($api) -Api @($api)
Check (-not (Test-NetworkScope -Scope $noTable).passed) 'unavailable socket table fails closed'

if ($LogPath) {
    Write-Host '== real log replay'
    if (-not (Test-Path -LiteralPath $LogPath)) { throw ('Log not found: ' + $LogPath) }
    $scope = Get-NetworkScope -LogPath $LogPath
    Write-Host ('  parsed: OnlineMode=' + $scope.onlineMode + ' Bind=' + $scope.bindIp + ':' + $scope.bindPort +
        ' Service=' + $scope.networkingService + ' Steam=' + $scope.steamConnected + ' PublicIP=' + $scope.publicIp)
    Check ($scope.onlineMode -eq 'OFFLINE') 'real log reports an OFFLINE session'
    Check ([bool]$scope.bindIpLoopback) 'real log bind address is loopback'
    Check ([bool]$scope.steamConnected) 'real log records the Steam transport connection'
    $replay = Test-NetworkScope -Scope $scope
    Check (-not $replay.passed) 'replay without a live process fails closed on missing socket evidence'
    Check ((@($replay.failures) -join ' ') -match 'Remote API listener') 'replay failure names the missing API listener'
}

Write-Host ''
if ($script:failures.Count -gt 0) {
    Write-Host ('NETWORK SCOPE SELF-TEST FAILED: ' + $script:failures.Count + ' of ' + $script:checks + ' checks')
    foreach ($failure in $script:failures) { Write-Host ('  - ' + $failure) }
    exit 1
}
Write-Host ('NETWORK SCOPE SELF-TEST PASSED: ' + $script:checks + ' checks')
exit 0
