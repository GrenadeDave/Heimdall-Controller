param(
    [Parameter(Mandatory)][string] $ProtocolAssembly,
    [string] $OutputPath = 'heimdall/rust/fixtures/legacy-wire-v1.json'
)

$ErrorActionPreference = 'Stop'
Add-Type -Path (Resolve-Path -LiteralPath $ProtocolAssembly).Path
$codec = [Heimdall.Protocol.ProtocolCodec]
$grid = [Heimdall.Protocol.GridDescriptor]@{
    EntityId = 0x0102030405060708; Name = 'Golden fixture'; Mass = 4500; Epoch = 23; Revision = 2
    OwnerSteamId = [uint64]::MaxValue; X = -17.5; Y = 0.125; Z = 9000.25; BlockCount = 1
    Payload = [Heimdall.Protocol.GridPayload]@{ Codec = 'fixture-opaque'; Bytes = [byte[]]@(0, 255, 42) }
}
$valid = [ordered]@{
    hello = [Heimdall.Protocol.HelloMessage]@{ NodeId = 7; ProtocolVersion = 1 }
    prepare = [Heimdall.Protocol.TransferPrepareMessage]@{
        TransferId = 9; FromNode = 7; ToNode = 17; Grid = $grid
    }
    accept = [Heimdall.Protocol.TransferAcceptMessage]@{
        TransferId = 0x0102030405060708; FromNode = 7; ToNode = 17; GrantedEpoch = 23
    }
    rejectUtf8 = [Heimdall.Protocol.TransferRejectMessage]@{
        TransferId = -109; FromNode = 17; ToNode = 7; Reason = ('Caf' + [char]0x00e9)
    }
    commit = [Heimdall.Protocol.TransferCommitMessage]@{
        TransferId = 9; FromNode = 7; ToNode = 17; Checksum = -13; Epoch = 23
    }
    ack = [Heimdall.Protocol.TransferAckMessage]@{
        TransferId = 9; FromNode = 17; ToNode = 7; Ok = $true; Reason = ''
    }
    abort = [Heimdall.Protocol.TransferAbortMessage]@{
        TransferId = 9; FromNode = 7; ToNode = 17; Reason = $null
    }
}
function Get-WireFields($Message) {
    $fields = [ordered]@{}
    foreach ($field in $Message.GetType().GetFields()) {
        $value = $field.GetValue($Message)
        # Preserve exact signed 64-bit decimals in tools that parse JSON as JS numbers.
        $fields[$field.Name] = if ($value -is [long] -or $value -is [uint64]) {
            $value.ToString([cultureinfo]::InvariantCulture)
        } elseif ($value -is [byte[]]) {
            [Convert]::ToHexString($value).ToLowerInvariant()
        } elseif ($value -is [Heimdall.Protocol.GridDescriptor] -or $value -is [Heimdall.Protocol.GridPayload]) {
            Get-WireFields $value
        } else {
            $value
        }
    }
    return $fields
}
$cases = foreach ($name in $valid.Keys) {
    $message = $valid[$name]
    $frame = $codec::Encode($message)
    $decoded = $codec::Decode($frame)
    $hex = [Convert]::ToHexString($frame).ToLowerInvariant()
    if ($decoded.Type -ne $message.Type -or [Convert]::ToHexString($codec::Encode($decoded)) -ine $hex) {
        throw "C# round trip failed for $name."
    }
    [ordered]@{ name = $name; type = $decoded.Type.ToString(); hex = $hex; fields = (Get-WireFields $decoded) }
}
$base = $codec::Encode($valid.hello)
$invalid = foreach ($scenario in 'truncated', 'magic', 'version', 'type', 'flags', 'oversize', 'trailing') {
    [byte[]] $frame = $base.Clone()
    switch ($scenario) {
        truncated { $frame = $frame[0..($frame.Length - 2)] }
        magic { $frame[0] = 0 }
        version { $frame[4] = 2 }
        type { $frame[5] = 255 }
        flags { $frame[6] = 1 }
        oversize { $frame[8] = 1; $frame[9] = 0; $frame[10] = 128 }
        trailing { $frame[8]++; $frame += [byte]0 }
    }
    $message = $null
    $reason = $null
    if ($codec::TryDecode($frame, 0, $frame.Length, [ref]$message, [ref]$reason)) {
        throw "C# unexpectedly accepted $scenario."
    }
    [ordered]@{ name = $scenario; hex = [Convert]::ToHexString($frame).ToLowerInvariant(); referenceError = $reason }
}

$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath)
$null = New-Item -ItemType Directory -Path (Split-Path -Parent $output) -Force
[ordered]@{ schema = 1; protocol = [int]$codec::Version; valid = @($cases); rejected = @($invalid) } |
    ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $output -Encoding utf8
