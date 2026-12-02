# Phase 0 network scope.
#
# The pinned dedicated server uses Steam as its transport: <NetworkType> only
# accepts steam or EOS, and an OFFLINE session still logs in to Steam. What the
# lab can prove from inside the process is therefore narrower than "no packets":
#
#   * the loaded session is OFFLINE, so it is not advertised and cannot be joined
#   * the game binds only loopback addresses
#   * every TCP listener owned by the engine is loopback
#   * no peer reached the Steam, game or Remote API port from outside loopback
#
# External Steam peers are recorded, not ignored. -RequireNoExternalPeers is the
# strict variant for a future run inside an OS/VM network boundary.

function Test-LoopbackAddress {
    param([string] $Address)
    if ([string]::IsNullOrWhiteSpace($Address)) { return $false }
    $value = $Address.Trim()
    if ($value.StartsWith('[')) {
        $end = $value.IndexOf(']')
        if ($end -gt 0) { $value = $value.Substring(1, $end - 1) }
    }
    $ip = $null
    if (-not [Net.IPAddress]::TryParse($value, [ref]$ip)) { return $false }
    return [Net.IPAddress]::IsLoopback($ip)
}

function Get-NetworkScope {
    param(
        [int] $ProcessId = 0,
        [string] $LogPath = '',
        [int[]] $LabPorts = @(),
        [int] $ApiPort = 0
    )
    $text = ''
    if ($LogPath -and (Test-Path -LiteralPath $LogPath)) {
        $text = Get-Content -LiteralPath $LogPath -Raw -ErrorAction SilentlyContinue
    }

    $onlineMode = ''
    $bindIp = ''
    $bindPort = 0
    $networkingService = ''
    $publicIp = ''
    if ($text) {
        $match = [regex]::Match($text, '\bOnlineMode\s*=\s*([A-Za-z]+)')
        if ($match.Success) { $onlineMode = $match.Groups[1].Value.ToUpperInvariant() }
        # "Bind IP : 127.0.0.1:29601" (IPv4) or "[::1]:29601" (IPv6).
        $match = [regex]::Match($text, 'Bind IP\s*:\s*(\[[^\]]+\]|[^\s:]+):(\d+)')
        if ($match.Success) {
            $bindIp = $match.Groups[1].Value
            $bindPort = [int]$match.Groups[2].Value
        }
        $match = [regex]::Match($text, 'Networking service:\s*([^\r\n]+)')
        if ($match.Success) { $networkingService = $match.Groups[1].Value.Trim() }
        $match = [regex]::Match($text, 'Public IP:\s*([^\r\n]+)')
        if ($match.Success) { $publicIp = $match.Groups[1].Value.Trim() }
    }

    $tcp = @()
    $udp = @()
    $socketTable = [bool](Get-Command Get-NetTCPConnection -ErrorAction SilentlyContinue)
    if ($socketTable -and $ProcessId -gt 0) {
        $tcp = @(Get-NetTCPConnection -OwningProcess $ProcessId -ErrorAction SilentlyContinue)
        if (Get-Command Get-NetUDPEndpoint -ErrorAction SilentlyContinue) {
            $udp = @(Get-NetUDPEndpoint -OwningProcess $ProcessId -ErrorAction SilentlyContinue)
        }
    }

    $listeners = @($tcp | Where-Object { $_.State -eq 'Listen' } | ForEach-Object {
            [pscustomobject]@{
                address  = [string]$_.LocalAddress
                port     = [int]$_.LocalPort
                loopback = (Test-LoopbackAddress ([string]$_.LocalAddress))
            }
        })
    $udpEndpoints = @($udp | ForEach-Object {
            [pscustomobject]@{
                address  = [string]$_.LocalAddress
                port     = [int]$_.LocalPort
                loopback = (Test-LoopbackAddress ([string]$_.LocalAddress))
            }
        })
    $connections = @($tcp | Where-Object { $_.State -ne 'Listen' -and $_.RemotePort -ne 0 } | ForEach-Object {
            [pscustomobject]@{
                localAddress  = [string]$_.LocalAddress
                localPort     = [int]$_.LocalPort
                remoteAddress = [string]$_.RemoteAddress
                remotePort    = [int]$_.RemotePort
                state         = [string]$_.State
                remoteLoopback = (Test-LoopbackAddress ([string]$_.RemoteAddress))
            }
        })
    $externalPeers = @($connections | Where-Object { -not $_.remoteLoopback -and $_.state -eq 'Established' })
    $inboundPeers = @($connections | Where-Object {
            ($LabPorts -contains $_.localPort) -and (-not $_.remoteLoopback) -and $_.state -eq 'Established'
        })
    # The Remote API is an HTTP.sys listener: its socket belongs to the kernel
    # driver, not to the engine PID, so it must be looked up by port rather than
    # by owner. Every other listener in this table is engine-owned.
    $apiEndpoints = @()
    if ($socketTable -and $ApiPort -gt 0) {
        $apiEndpoints = @(Get-NetTCPConnection -LocalPort $ApiPort -State Listen -ErrorAction SilentlyContinue | ForEach-Object {
                [pscustomobject]@{
                    address  = [string]$_.LocalAddress
                    port     = [int]$_.LocalPort
                    loopback = (Test-LoopbackAddress ([string]$_.LocalAddress))
                    owner    = [int]$_.OwningProcess
                }
            })
    }

    [pscustomobject]@{
        logPath           = $LogPath
        processId         = $ProcessId
        socketTable       = $socketTable
        onlineMode        = $onlineMode
        bindIp            = $bindIp
        bindPort          = $bindPort
        bindIpLoopback    = (Test-LoopbackAddress $bindIp)
        networkingService = $networkingService
        publicIp          = $publicIp
        steamConnected    = [bool]($text -and $text.Contains('Server connected to Steam'))
        tcpListeners      = $listeners
        udpEndpoints      = $udpEndpoints
        connections       = $connections
        externalPeers     = $externalPeers
        inboundPeers      = $inboundPeers
        apiEndpoints      = $apiEndpoints
    }
}

function Test-NetworkScope {
    param(
        $Scope,
        [switch] $RequireNoExternalPeers
    )
    $failures = New-Object System.Collections.ArrayList
    $notes = New-Object System.Collections.ArrayList

    if ($Scope.onlineMode -ne 'OFFLINE') {
        [void]$failures.Add('the loaded session is OnlineMode=' + $(if ($Scope.onlineMode) { $Scope.onlineMode } else { '<not logged>' }) + ', not OFFLINE; it may be advertised or joinable')
    }
    if (-not $Scope.bindIp) {
        [void]$failures.Add('the engine log has no Bind IP line, so a loopback bind cannot be proven')
    }
    elseif (-not $Scope.bindIpLoopback) {
        [void]$failures.Add('the game bound ' + $Scope.bindIp + ', not a loopback address')
    }
    if (-not $Scope.socketTable) {
        [void]$failures.Add('the socket table is unavailable; listener scope cannot be proven')
    }
    else {
        if (@($Scope.apiEndpoints).Count -eq 0) {
            [void]$failures.Add('no Remote API listener was observed on the expected port; the socket view is incomplete')
        }
        elseif (@($Scope.apiEndpoints | Where-Object { -not $_.loopback }).Count -gt 0) {
            [void]$failures.Add('the Remote API listener is not loopback: ' + (($Scope.apiEndpoints | Where-Object { -not $_.loopback } | ForEach-Object { $_.address + ':' + $_.port }) -join ', '))
        }
        $badListeners = @($Scope.tcpListeners | Where-Object { -not $_.loopback })
        if ($badListeners.Count -gt 0) {
            [void]$failures.Add('TCP listener(s) outside loopback: ' + (($badListeners | ForEach-Object { $_.address + ':' + $_.port }) -join ', '))
        }
        if (@($Scope.inboundPeers).Count -gt 0) {
            [void]$failures.Add('inbound peer(s) reached a lab port: ' + (($Scope.inboundPeers | ForEach-Object {
                        $_.remoteAddress + ':' + $_.remotePort + ' -> ' + $_.localAddress + ':' + $_.localPort
                    }) -join ', '))
        }
        if ($RequireNoExternalPeers) {
            if (@($Scope.externalPeers).Count -gt 0) {
                [void]$failures.Add('strict mode: the engine holds external peer(s): ' + (($Scope.externalPeers | ForEach-Object {
                            $_.remoteAddress + ':' + $_.remotePort
                        }) -join ', '))
            }
            $wildcard = @($Scope.udpEndpoints | Where-Object { -not $_.loopback })
            if ($wildcard.Count -gt 0) {
                [void]$failures.Add('strict mode: UDP endpoint(s) outside loopback: ' + (($wildcard | ForEach-Object { $_.address + ':' + $_.port }) -join ', '))
            }
        }
    }

    if ($Scope.steamConnected) {
        [void]$notes.Add('Steam transport is connected; this is recorded, not treated as a join path when the session is OFFLINE')
    }
    if ($Scope.publicIp) { [void]$notes.Add('engine resolved public IP ' + $Scope.publicIp + ' through Steam') }
    if (@($Scope.externalPeers).Count -gt 0 -and -not $RequireNoExternalPeers) {
        [void]$notes.Add([string](@($Scope.externalPeers).Count) + ' external peer(s) recorded')
    }

    [pscustomobject]@{
        passed    = ($failures.Count -eq 0)
        strict    = [bool]$RequireNoExternalPeers
        failures  = @($failures)
        notes     = @($notes)
    }
}
