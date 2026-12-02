<#
Builds a Heimdall release bundle (Windows PowerShell 5.1).

  & heimdall\dist\Build-Release.ps1                  # version = <host crate version>-<yyyyMMdd>
  & heimdall\dist\Build-Release.ps1 -Version 0.2.0        # the release: Heimdall-0.2.0.zip
  & heimdall\dist\Build-Release.ps1 -Version 0.2.0-test   # -Version must be the crate version, or it plus a suffix

Output: <repo>\dist\Heimdall-<version>\ and <repo>\dist\Heimdall-<version>.zip
  bin\       heimdall-controller.exe, heimdall-host.exe, heimdall-desktop.exe (Slint console),
             heimdall-migrate.exe (world migration command line, docs\MIGRATION.md)
  plugins\   Heimdall.Native.{Commands,Backup,Fence,Destination,Registry,Panel,Redirect,Arcade,Shared}.dll, Heimdall.Sdk.dll, 0Harmony.dll
  client-mod\HeimdallClient\   the players' client mod (scripts), and client-mod\PUBLISHING.md: the owner publishes it to Steam
  config\    supervisor.example.toml, sector-plan.example.json, server-template.cfg,
             cleanup-policy.example.json
  Start-Heimdall.ps1, Stop-Heimdall.ps1, Install-/Uninstall-HeimdallAutostart.ps1,
  QUICKSTART.md, OWNER-TESTS.md, manifest.json (SHA-256 of every file),
  THIRD-PARTY-NOTICES.txt (HarmonyLib and every crate in bin, with their licence texts)
  docs\      OPERATOR-MANUAL.md, PLAYER-COMMANDS.md (from heimdall\docs), and
             docs\reference\ with every repo doc they link to

The Keen reference assemblies come from -EngineRoot (read-only) and 0Harmony.dll
from -ReferenceDir; neither is committed to git.

0Harmony.dll is vendor code (HarmonyLib 2.4.2.0, MIT, github.com/pardeike/Harmony):
lib/net48/0Harmony.dll from the NuGet package Lib.Harmony, version 2.4.2, unmodified, its
SHA-256 verified against nuget.org on 1 Dec 2026 (L6-15; 2.3.3.0 before). It is
pinned by SHA-256: the build stops if it is missing or different, and manifest.json
records its hash, version and source.
#>
param(
    [string] $Version,
    [string] $OutRoot,
    [string] $EngineRoot = 'C:\Program Files (x86)\Steam\steamapps\common\SpaceEngineersDedicatedServer\DedicatedServer64',
    [string] $ReferenceDir = (Join-Path $PSScriptRoot '..\reference'),
    [string] $ToolRoot = '',
    [string] $CargoTargetDir = (Join-Path $PSScriptRoot '..\..\target\release-build'),
    [switch] $SkipBuild
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $OutRoot) { $OutRoot = Join-Path $repo 'dist' }
$hostToml = Get-Content (Join-Path $repo 'heimdall\rust\host\Cargo.toml') -Raw
$crateVersion = [regex]::Match($hostToml, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $Version) { $Version = "$crateVersion-$(Get-Date -Format yyyyMMdd)" }
if ($Version -notmatch '^[0-9A-Za-z.\-]+$') { throw "Invalid version '$Version'." }
# The zip name must match what the programs report (the console shows the crate
# version): -Version is the crate version, or the crate version plus a suffix.
if ($Version -ne $crateVersion -and -not $Version.StartsWith("$crateVersion-")) {
    throw "Version '$Version' does not match the crate version $crateVersion (use $crateVersion or $crateVersion-<suffix>)."
}

# -ToolRoot: a Rust install folder holding cargo\ and rustup\. Empty: the usual
# rustup install (CARGO_HOME and RUSTUP_HOME, or ~\.cargo and ~\.rustup).
if ($ToolRoot) {
    $env:CARGO_HOME = Join-Path $ToolRoot 'cargo'
    $env:RUSTUP_HOME = Join-Path $ToolRoot 'rustup'
}
if (-not $env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $env:USERPROFILE '.cargo' }
if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = Join-Path $env:USERPROFILE '.rustup' }
$env:CARGO_TARGET_DIR = $CargoTargetDir
$env:DOTNET_SKIP_FIRST_TIME_EXPERIENCE = '1'
$env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
$env:DOTNET_NOLOGO = '1'
$cargo = Join-Path $env:CARGO_HOME 'bin\cargo.exe'

# Windows PowerShell turns a native tool's stderr into errors under 'Stop';
# run tools with 'Continue' and judge them by their exit code instead.
function Invoke-Tool([string] $Exe, [string[]] $Arguments) {
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $Exe @Arguments 2>&1 | ForEach-Object { "$_" } | Out-Host; $LASTEXITCODE }
    finally { $ErrorActionPreference = $previous }
}
$manifest = Join-Path $repo 'heimdall\rust\Cargo.toml'

$plugins = 'Heimdall.Native.Shared', 'Heimdall.Native.Commands', 'Heimdall.Native.Backup',
    'Heimdall.Native.Fence', 'Heimdall.Native.Destination', 'Heimdall.Native.Registry', 'Heimdall.Native.Panel',
    'Heimdall.Native.Redirect', 'Heimdall.Native.Arcade'
# (Heimdall.Native.Spawn is a lab plugin: not shipped. Redirect is staged only when
# supervisor.toml turns player_transfer on: it serves the players' client mod.
# Arcade is staged only when a server's plugins line names "arcade".)
$harmonyLib = Join-Path $ReferenceDir '0Harmony.dll'
$harmonyLibSha256 = '77e6901ecc606aec66c2a972782a3779e4f50c037d2d165eb7ececdd4d8f794d'
$harmonyLibVersion = '2.4.2.0'
$harmonyLibSource = 'HarmonyLib 2.4.2.0 (MIT, github.com/pardeike/Harmony), NuGet Lib.Harmony, version 2.4.2, lib/net48'
if (-not (Test-Path -LiteralPath $harmonyLib)) {
    throw "0Harmony.dll not found in $ReferenceDir. Copy 0Harmony.dll ($harmonyLibSource) there, or pass -ReferenceDir; its SHA-256 must be $harmonyLibSha256."
}
$foundHash = (Get-FileHash -LiteralPath $harmonyLib -Algorithm SHA256).Hash.ToLowerInvariant()
if ($foundHash -ne $harmonyLibSha256) {
    throw "$harmonyLib has SHA-256 $foundHash, not the pinned $harmonyLibSha256 ($harmonyLibSource)."
}
$foundVersion = [Reflection.AssemblyName]::GetAssemblyName($harmonyLib).Version.ToString()
if ($foundVersion -ne $harmonyLibVersion) { throw "$harmonyLib is version $foundVersion, not $harmonyLibVersion." }
if (-not (Test-Path -LiteralPath (Join-Path $EngineRoot 'Sandbox.Game.dll'))) { throw "Keen assemblies not found in $EngineRoot" }

if (-not $SkipBuild) {
    # No build-machine paths in the release: rustc rewrites these prefixes in panic
    # locations and generated-code paths (the rightmost matching prefix wins). The
    # paths contain spaces, so the flags go in CARGO_ENCODED_RUSTFLAGS (0x1f-separated).
    $remaps = [ordered]@{ $env:RUSTUP_HOME = '/rustup'; $env:CARGO_HOME = '/cargo'; $CargoTargetDir = '/target'; $repo = '/build' }
    $env:CARGO_ENCODED_RUSTFLAGS = ($remaps.GetEnumerator() | ForEach-Object { "--remap-path-prefix=$($_.Key.TrimEnd('\'))=$($_.Value)" }) -join [char]0x1f
    $env:RUSTFLAGS = $null
    try {
        $code = Invoke-Tool $cargo @('build', '--manifest-path', $manifest, '--release', '--locked',
            '-p', 'heimdall-controller', '-p', 'heimdall-host', '-p', 'heimdall-desktop', '-p', 'heimdall-migrate')
    } finally { $env:CARGO_ENCODED_RUSTFLAGS = $null }
    if ($code) { throw 'cargo build failed.' }
    # Every plugin that uses HarmonyLib references $(HarmonyReference), so the pinned
    # copy above is the one compiled against, in a clean checkout too. Deterministic
    # builds with PathMap: the PDB path inside each DLL starts /build/, not the checkout path
    $pathMap = "$($repo.TrimEnd('\'))\=/build/"
    foreach ($plugin in $plugins) {
        $project = Join-Path $repo "heimdall\src\$plugin\$plugin.csproj"
        $code = Invoke-Tool 'dotnet' @('build', $project, '-c', 'Release', '-nologo', '-v:q', '-m:2',
            "/p:EngineRoot=$EngineRoot", "/p:HarmonyReference=$harmonyLib",
            '/p:Deterministic=true', "/p:PathMap=$pathMap")
        if ($code) { throw "dotnet build failed for $plugin." }
    }
}

$bundle = Join-Path $OutRoot "Heimdall-$Version"
if (Test-Path -LiteralPath $bundle) { throw "$bundle already exists; choose another -Version." }
$bin = New-Item -ItemType Directory -Path (Join-Path $bundle 'bin') -Force
$pluginDir = New-Item -ItemType Directory -Path (Join-Path $bundle 'plugins') -Force
$release = Join-Path $CargoTargetDir 'release'
# The operator console is the Slint app (L3-07); heimdall-migrate is the world
# migration command line that docs\MIGRATION.md documents (L6, shipped since 0.1.1).
$programs = 'heimdall-controller', 'heimdall-host', 'heimdall-desktop', 'heimdall-migrate'
foreach ($program in $programs) {
    $exe = Join-Path $release "$program.exe"
    if (-not (Test-Path -LiteralPath $exe)) { throw "$exe was not built." }
    Copy-Item -LiteralPath $exe $bin
}

# One copy of each DLL. Every plugin's Shared copy must be the same build.
$shared = Get-ChildItem (Join-Path $repo 'heimdall\src\Heimdall.Native.Shared\bin\Release') -Recurse -Filter 'Heimdall.Native.Shared.dll' |
    Where-Object { $_.FullName -match '\\net48\\' } | Select-Object -First 1
if (-not $shared) { throw 'Heimdall.Native.Shared.dll (net48) was not built.' }
Copy-Item $shared.FullName $pluginDir
$sharedHash = (Get-FileHash $shared.FullName -Algorithm SHA256).Hash
foreach ($plugin in $plugins | Where-Object { $_ -ne 'Heimdall.Native.Shared' }) {
    $out = Join-Path $repo "heimdall\src\$plugin\bin\Release"
    Copy-Item (Join-Path $out "$plugin.dll") $pluginDir
    $copy = Join-Path $out 'Heimdall.Native.Shared.dll'
    if ((Test-Path $copy) -and (Get-FileHash $copy -Algorithm SHA256).Hash -ne $sharedHash) {
        throw "$plugin was built against a different Heimdall.Native.Shared.dll."
    }
}
# Each shipped plugin carries the release version (Shared and the SDK keep their
# own API version, 1.0.0).
foreach ($plugin in $plugins | Where-Object { $_ -ne 'Heimdall.Native.Shared' }) {
    $assemblyVersion = [Reflection.AssemblyName]::GetAssemblyName((Join-Path $pluginDir "$plugin.dll")).Version
    if ("$($assemblyVersion.Major).$($assemblyVersion.Minor).$($assemblyVersion.Build)" -ne $crateVersion) {
        throw "$plugin.dll is version $assemblyVersion, not $crateVersion (its .csproj <Version>)."
    }
}
Copy-Item -LiteralPath $harmonyLib $pluginDir
# Hash the copy that ships, not only its source above (L9-18 #21).
$bundledHarmony = Join-Path $pluginDir '0Harmony.dll'
$bundledHarmonySha256 = (Get-FileHash -LiteralPath $bundledHarmony -Algorithm SHA256).Hash.ToLowerInvariant()
if ($bundledHarmonySha256 -ne $harmonyLibSha256) {
    throw "plugins\0Harmony.dll has SHA-256 $bundledHarmonySha256 after the copy, not the pinned $harmonyLibSha256."
}
# The Panel plugin (L7) is built on the SDK, which goes beside it.
Copy-Item (Join-Path $repo 'heimdall\src\Heimdall.Native.Panel\bin\Release\Heimdall.Sdk.dll') $pluginDir
# The Arcade plugin (L8) is an SDK plugin too, so it must load that same SDK copy.
$sdkHash = (Get-FileHash (Join-Path $pluginDir 'Heimdall.Sdk.dll') -Algorithm SHA256).Hash
if ((Get-FileHash (Join-Path $repo 'heimdall\src\Heimdall.Native.Arcade\bin\Release\Heimdall.Sdk.dll') -Algorithm SHA256).Hash -ne $sdkHash) {
    throw 'Heimdall.Native.Arcade was built against a different Heimdall.Sdk.dll than Heimdall.Native.Panel.'
}
# Every shipped DLL that uses HarmonyLib must be compiled against the pinned version:
# -SkipBuild ships whatever is in bin\Release, which may be an older build (L9-18 #21).
# The references are read in a child process, because an assembly loaded for
# reflection stays loaded and a second run in this session would read the old copy.
$shippedDlls = [string[]]@(Get-ChildItem -LiteralPath $pluginDir -Filter '*.dll' | Where-Object { $_.Name -ne '0Harmony.dll' } |
    ForEach-Object { $_.FullName })
$harmonyRefs = @(& powershell.exe -NoProfile -NonInteractive -Command {
    param([string[]] $Paths)
    $ErrorActionPreference = 'Stop'
    foreach ($path in $Paths) {
        $ref = [Reflection.Assembly]::ReflectionOnlyLoad([IO.File]::ReadAllBytes($path)).GetReferencedAssemblies() |
            Where-Object { $_.Name -eq '0Harmony' }
        [pscustomobject]@{ Name = [IO.Path]::GetFileName($path); Harmony = if ($ref) { "$($ref.Version)" } else { '' } }
    }
} -args (,$shippedDlls))
if ($harmonyRefs.Count -ne $shippedDlls.Count) { throw "Read the references of $($harmonyRefs.Count) of $($shippedDlls.Count) plugin DLLs." }
if (-not ($harmonyRefs | Where-Object { $_.Name -eq 'Heimdall.Native.Fence.dll' -and $_.Harmony })) {
    throw 'Heimdall.Native.Fence.dll shows no HarmonyLib reference; the reference check is not reading the DLLs.'
}
$staleHarmony = @($harmonyRefs | Where-Object { $_.Harmony -and $_.Harmony -ne $harmonyLibVersion })
if ($staleHarmony) {
    throw "Built against another HarmonyLib than $harmonyLibVersion (rebuild without -SkipBuild): $(($staleHarmony | ForEach-Object { "$($_.Name) $($_.Harmony)" }) -join ', ')."
}
"HarmonyLib $harmonyLibVersion referenced by: $(($harmonyRefs | Where-Object Harmony | ForEach-Object Name) -join ', ')." | Out-Host

# The players' client mod (L1's move part and L7's panel): script files only,
# for the owner to publish to Steam (client-mod\PUBLISHING.md).
$clientSource = Join-Path $repo 'heimdall\client-mod\HeimdallClient'
$clientScripts = @(Get-ChildItem -LiteralPath (Join-Path $clientSource 'Data\Scripts\HeimdallClient') -File -Filter '*.cs')
if ($clientScripts.Count -eq 0) { throw "The client mod has no scripts in $clientSource." }
$clientOut = New-Item -ItemType Directory -Force (Join-Path $bundle 'client-mod\HeimdallClient\Data\Scripts\HeimdallClient')
$clientScripts | Copy-Item -Destination $clientOut
Copy-Item -LiteralPath (Join-Path $repo 'heimdall\client-mod\PUBLISHING.md') (Join-Path $bundle 'client-mod')
# The Workshop thumbnail ships inside the mod folder. The showcase banner
# (workshop-banner.jpg) is left out until the owner picks one without the old
# name (L0, 1 Dec 2026); PUBLISHING.md does not link to it.
Copy-Item -LiteralPath (Join-Path $clientSource 'thumb.png') (Join-Path $bundle 'client-mod\HeimdallClient')

Copy-Item -Path (Join-Path $PSScriptRoot 'bundle\*') -Destination $bundle -Recurse

# THIRD-PARTY-NOTICES.txt at the bundle root: HarmonyLib (fixed text), then every
# crate in the four executables with the licence files from its package (offline
# registry; identical texts are written once).
$notices = New-Object Text.StringBuilder
$head = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'THIRD-PARTY-NOTICES.head.txt'))
# The pinned 0Harmony.dll is HarmonyLib's fat build with these libraries merged in.
foreach ($merged in 'HarmonyLib', 'MonoMod', 'Mono.Cecil', 'Iced') {
    if (-not $head.Contains($merged)) { throw "THIRD-PARTY-NOTICES.head.txt has no notice for $merged (merged into 0Harmony.dll)." }
}
[void] $notices.Append($head.Replace('{HARMONYLIB_SHA256}', $harmonyLibSha256))
$registry = Join-Path $env:CARGO_HOME 'registry\src'
$crates = [ordered]@{}
foreach ($binary in $programs) {
    $previous = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    $lines = & $cargo tree --manifest-path $manifest --locked -p $binary -e normal `
        --target x86_64-pc-windows-msvc --prefix none -f '{p}|{l}|{r}' 2>$null
    $treeExit = $LASTEXITCODE; $ErrorActionPreference = $previous
    if ($treeExit) { throw "cargo tree failed for $binary." }
    foreach ($line in $lines) {
        $parts = "$line".Split('|')
        $match = [regex]::Match($parts[0], '^(\S+) v(\S+)(.*)$')
        if (-not $match.Success -or $match.Groups[3].Value -match '\([A-Za-z]:\\') { continue }  # our own path crates
        $key = "$($match.Groups[1].Value) $($match.Groups[2].Value)"
        if (-not $crates.Contains($key)) {
            $crates[$key] = [pscustomobject]@{ Name = $match.Groups[1].Value; Version = $match.Groups[2].Value
                License = $parts[1].Trim(); Repository = ($parts[2] -replace '\s*\(\*\)\s*$', '').Trim() }
        }
    }
}
if ($crates.Count -lt 50) { throw "cargo tree listed only $($crates.Count) crates; the notices would be incomplete." }
$texts = [ordered]@{}   # sha256 of the normalised text -> block number and text
$sha = [Security.Cryptography.SHA256]::Create()
$withoutFile = 0
foreach ($crate in $crates.Values | Sort-Object Name, Version) {
    $source = Get-ChildItem $registry -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Join-Path $_.FullName "$($crate.Name)-$($crate.Version)" } |
        Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (-not $source) { throw "$($crate.Name) $($crate.Version) is not in the offline registry ($registry)." }
    $blocks = @()
    # Licence files at the package root, and everything in a LICENSES\ folder (Slint's REUSE layout).
    $licenceFiles = @(Get-ChildItem -LiteralPath $source -File | Where-Object Name -match '^(licen[cs]e|copying|copyright|notice)') +
        @(Get-ChildItem -LiteralPath $source -Directory | Where-Object Name -match '^licen[cs]es?$' | Get-ChildItem -File)
    foreach ($file in $licenceFiles | Sort-Object Name) {
        $text = ([IO.File]::ReadAllText($file.FullName) -replace "`r`n", "`n").Trim()
        $hash = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text)))
        if (-not $texts.Contains($hash)) { $texts[$hash] = [pscustomobject]@{ Number = $texts.Count + 1; Text = $text; First = "$($crate.Name) $($crate.Version), $($file.Name)" } }
        $blocks += "[T$($texts[$hash].Number)] $($file.Name)"
    }
    $where = if ($blocks) { $blocks -join ', ' } else {
        $withoutFile++
        'no licence file in the package; the licence is as declared in its Cargo.toml (standard texts: MIT and Apache-2.0 in section 3; BSL-1.0 at https://www.boost.org/LICENSE_1_0.txt)'
    }
    [void] $notices.Append("$($crate.Name) $($crate.Version)`n  licence:    $($crate.License)`n  repository: $($crate.Repository)`n  texts:      $where`n`n")
}
[void] $notices.Append("`n3. Licence texts`n----------------`n")
foreach ($block in $texts.Values) {
    [void] $notices.Append("`n[T$($block.Number)] (first seen in $($block.First))`n$('-' * 78)`n$($block.Text)`n")
}
# CRLF throughout: the head file may already have CRLF (a Windows checkout), so
# normalise to LF first; otherwise it becomes CR CR LF (L9-11 low 5).
[IO.File]::WriteAllText((Join-Path $bundle 'THIRD-PARTY-NOTICES.txt'), (($notices.ToString() -replace "`r`n", "`n") -replace "`n", "`r`n"), (New-Object Text.UTF8Encoding $false))
"Third-party notices: HarmonyLib and $($crates.Count) crates ($($texts.Count) distinct licence texts; $withoutFile crates ship no licence file)." | Out-Host

# Owner docs (L5): docs\OPERATOR-MANUAL.md and docs\PLAYER-COMMANDS.md. Their
# relative links point into the repo; in the bundle, a link to a bundle file
# (heimdall\dist\bundle\X) goes to the bundle's own copy, and every other linked
# repo doc is shipped in docs\reference\ with the link rewritten to it.
$docSource = Join-Path $repo 'heimdall\docs'
$ownerDocs = 'OPERATOR-MANUAL.md', 'PLAYER-COMMANDS.md'
# Docs ship as written (the public repo has no build-machine paths to hide).
function Hide-DevPath([string] $Text) { $Text }
# Which docs ship. Only what an owner reads (L9-11 low 4: never the lanes' lab
# notes, reports or designs, which describe the build PC):
#   docs\            the owner docs and every heimdall\docs page they reach, plus
#                    the images they show (heimdall\docs\images\ -> docs\images\);
#   docs\reference\  the owner-facing repo docs in $referenceDocs that those
#                    pages link to. Flattened names: heimdall\rust\README.md ->
#                    rust-README.md.
# Every relative link in every shipped doc is then rewritten: to the shipped
# copy, to the bundle's own file (heimdall\dist\bundle\X), or, for anything not
# shipped (a design doc, a report, a source file), to plain text naming it. A
# link to a file that does not exist in the repo stops the build.
$referenceDocs = 'heimdall\COMMANDS.md', 'heimdall\BACKUP-JOBS.md', 'heimdall\PLUGIN-ECOSYSTEM.md',
    'heimdall\client-mod\PUBLISHING.md', 'heimdall\rust\README.md'
$linkPattern = '(?<bang>!?)\[(?<label>[^\]]*)\]\((?<path>[^)#\s:<>]+)(?<anchor>#[^)\s]*)?\)'
$imageExtensions = '.png', '.jpg', '.jpeg', '.gif', '.svg', '.webp'
function Resolve-DocLink([string] $FromDoc, [string] $Path) {
    $relative = [Uri]::UnescapeDataString($Path) -replace '/', '\'
    [IO.Path]::GetFullPath((Join-Path ([IO.Path]::GetDirectoryName($FromDoc)) $relative))
}
function Get-RelativeLink([string] $FromShipped, [string] $ToShipped) {
    $base = New-Object Uri ('file:///bundle/' + ($FromShipped -replace '\\', '/'))
    $base.MakeRelativeUri((New-Object Uri ('file:///bundle/' + ($ToShipped -replace '\\', '/')))).OriginalString
}
if (Test-Path -LiteralPath (Join-Path $docSource $ownerDocs[0])) {
    $bundleSource = (Resolve-Path (Join-Path $PSScriptRoot 'bundle')).Path
    $repoRoot = $repo.TrimEnd('\') + '\'
    $allowed = @($referenceDocs | ForEach-Object { [IO.Path]::GetFullPath((Join-Path $repo $_)) })
    $shipped = [ordered]@{}   # repo file (full path) -> path inside the bundle
    $queue = New-Object Collections.Queue
    foreach ($name in $ownerDocs) {
        $source = Join-Path $docSource $name
        if (-not (Test-Path -LiteralPath $source)) { throw "Owner doc missing: $source" }
        $queue.Enqueue($source)
    }
    while ($queue.Count) {   # docs\: every heimdall\docs page reachable from the owner docs
        $doc = $queue.Dequeue()
        if ($shipped.Contains($doc)) { continue }
        $shipped[$doc] = "docs\$([IO.Path]::GetFileName($doc))"
        foreach ($link in [regex]::Matches([IO.File]::ReadAllText($doc), $linkPattern)) {
            $target = Resolve-DocLink $doc $link.Groups['path'].Value
            if ($target -like '*.md' -and [IO.Path]::GetDirectoryName($target) -ieq $docSource -and (Test-Path -LiteralPath $target)) { $queue.Enqueue($target) }
        }
    }
    foreach ($doc in @($shipped.Keys)) {
        foreach ($link in [regex]::Matches([IO.File]::ReadAllText($doc), $linkPattern)) {
            $target = Resolve-DocLink $doc $link.Groups['path'].Value
            if ($shipped.Contains($target) -or -not (Test-Path -LiteralPath $target)) { continue }
            if ($allowed -contains $target) {
                $shipped[$target] = 'docs\reference\' + (($target.Substring($repoRoot.Length) -replace '^heimdall\\', '') -replace '\\', '-')
            }
        }
    }
    # The images the shipped docs show, when they live under heimdall\docs.
    $assets = [ordered]@{}
    foreach ($doc in @($shipped.Keys)) {
        foreach ($link in [regex]::Matches([IO.File]::ReadAllText($doc), $linkPattern)) {
            $target = Resolve-DocLink $doc $link.Groups['path'].Value
            if ($imageExtensions -contains [IO.Path]::GetExtension($target).ToLowerInvariant() -and
                $target.StartsWith($docSource + '\', [StringComparison]::OrdinalIgnoreCase) -and (Test-Path -LiteralPath $target)) {
                $assets[$target] = 'docs\' + $target.Substring($docSource.Length + 1)
            }
        }
    }
    $flatNames = @(@($shipped.Values) + @($assets.Values) | Group-Object | Where-Object Count -gt 1 | ForEach-Object Name)
    if ($flatNames) { throw "Two docs would ship under the same name: $($flatNames -join ', ')" }
    foreach ($entry in $shipped.GetEnumerator()) {
        $doc = $entry.Key; $out = $entry.Value
        $text = [regex]::Replace([IO.File]::ReadAllText($doc), $linkPattern, {
            param($match)
            $target = Resolve-DocLink $doc $match.Groups['path'].Value
            $bang = $match.Groups['bang'].Value; $label = $match.Groups['label'].Value; $anchor = $match.Groups['anchor'].Value
            if (-not (Test-Path -LiteralPath $target)) {
                throw "$($doc.Substring($repoRoot.Length)) links to $($match.Groups['path'].Value), which does not exist in the repo."
            }
            if ($target.StartsWith($bundleSource + '\', [StringComparison]::OrdinalIgnoreCase)) {
                return "$bang[$label]($(Get-RelativeLink $out $target.Substring($bundleSource.Length + 1))$anchor)"
            }
            if ($shipped.Contains($target)) { return "$bang[$label]($(Get-RelativeLink $out $shipped[$target])$anchor)" }
            if ($assets.Contains($target)) { return "$bang[$label]($(Get-RelativeLink $out $assets[$target]))" }
            if ($bang) { return "(${label}: picture not included in this bundle)" }
            $where = if ($target.StartsWith($repoRoot, [StringComparison]::OrdinalIgnoreCase)) { $target.Substring($repoRoot.Length) -replace '\\', '/' } else { [IO.Path]::GetFileName($target) }
            if ($label.Trim('`') -ieq $where) { return "``$where`` (in the Heimdall source; not included in this bundle)" }
            "$label (``$where`` in the Heimdall source; not included in this bundle)"
        })
        $path = Join-Path $bundle $out
        New-Item -ItemType Directory -Force ([IO.Path]::GetDirectoryName($path)) | Out-Null
        [IO.File]::WriteAllText($path, (Hide-DevPath $text), (New-Object Text.UTF8Encoding $false))
    }
    foreach ($entry in $assets.GetEnumerator()) {
        $path = Join-Path $bundle $entry.Value
        New-Item -ItemType Directory -Force ([IO.Path]::GetDirectoryName($path)) | Out-Null
        Copy-Item -LiteralPath $entry.Key -Destination $path
    }
    "Docs: $(@($shipped.Values | Where-Object { $_ -notlike 'docs\reference\*' }).Count) owner docs, $(@($shipped.Values | Where-Object { $_ -like 'docs\reference\*' }).Count) reference docs, $($assets.Count) images." | Out-Host
} else {
    Write-Warning "Owner docs not found in $docSource; the bundle has no docs\ folder."
}

# Nothing shipped may name the build machine: no user-profile path (as text or
# UTF-16), no file:/// link or broken relative link in a doc, and no note about
# this PC's folder permissions ("Everyone: FullControl", "Everyone:(F)").
$profilePath = [Environment]::GetFolderPath('UserProfile')
$labNote = '(?i)Everyone\s*[:(]?\s*(Full\s*Control|\(F\)|F\b|Modify)'
# Images (L6-13): the text checks below can't read a picture, so only images a
# person has looked at ship. Each one is listed with the SHA-256 it had when it
# was reviewed (no build-machine path, no old name, no EXIF or text chunks).
# An image not listed, or changed since its review, stops the build: look at it
# again, then update its hash here. The images compiled into heimdall-desktop.exe
# are checked the same way, at their source in the repo. An .svg is hashed with
# CRLF read as LF, so a checkout's line endings don't count as a change.
$imageTypes = '.png', '.jpg', '.jpeg', '.gif', '.svg', '.webp', '.ico', '.bmp'
$reviewedImages = [ordered]@{
    # L6-13 (c753098): retaken with the Heimdall header and no local path.
    'docs\images\l6-import-world.png'         = '8446dda46e32dcf74c14eda4c5639f647a27f63bf0c606df6cc73b9c0c764717'
    'docs\images\l6-create-cluster.png'       = '5b6c7ee89c42c34378434f72f8fa5728f5dc403c963312b3e5122921703d157c'
    # The owner's black-hole icon (L6-11).
    'client-mod\HeimdallClient\thumb.png'     = '7ace388c988d9b78a692b8b224901a9baaee4a93da16f3683bf0776f82bae04e'
    # client-mod\workshop-banner.jpg is NOT listed: it still reads HARMONY.
}
$reviewedDesktopImages = [ordered]@{
    'heimdall\rust\desktop\assets\atlas-planets.png'       = '706677c25ad42f0db536dcb13dc6fb2d4f37fbb947ed37aed9ab08aca0e3be3f'
    'heimdall\rust\desktop\assets\heimdall-header-24.png'  = '731fc5f8e17bfc99c3c8a59d60881ba8eecd1745e927e6355f85711fc404584c'
    'heimdall\rust\desktop\assets\heimdall-header-48.png'  = '5a1a763286327eee98e6bd0c6827470e168f2f491989c62e229d8e7a0e3cc1c6'
    'heimdall\rust\desktop\assets\heimdall-header-96.png'  = 'd7fc8652dca458b289db4269f2243f1a4bc0150442e3e04fe973bd6ac14559fc'
    'heimdall\rust\desktop\assets\heimdall-header.svg'     = 'c1924033f30386318530eee5d1c54a8f39e3d405c549ca97f94cfdb2649eccfd'
    'heimdall\rust\desktop\assets\heimdall-icon.ico'       = 'd22db5233abab3c155c38eb69962b55b26d2fd306fbeb11f01180c3802425d83'
    'heimdall\rust\desktop\assets\heimdall-icon.png'       = '5a7db23242b18b246d013473d17e74d7b2a6456b3254043675ec65a6bb63851d'
}
function Get-ImageHash([string] $Path) {
    $bytes = [IO.File]::ReadAllBytes($Path)
    if ([IO.Path]::GetExtension($Path) -ieq '.svg') {
        $bytes = [Text.Encoding]::UTF8.GetBytes([Text.Encoding]::UTF8.GetString($bytes).Replace("`r`n", "`n"))
    }
    $sha = [Security.Cryptography.SHA256]::Create()
    try { -join ($sha.ComputeHash($bytes) | ForEach-Object { $_.ToString('x2') }) } finally { $sha.Dispose() }
}
$imageProblems = @()
foreach ($file in Get-ChildItem $bundle -Recurse -File | Where-Object { $imageTypes -contains $_.Extension.ToLowerInvariant() }) {
    $shown = $file.FullName.Substring($bundle.Length + 1)
    $listed = @($reviewedImages.Keys | Where-Object { $_ -ieq $shown })
    if (-not $listed) { $imageProblems += "$shown is not a reviewed image" }
    elseif ((Get-ImageHash $file.FullName) -ne $reviewedImages[$listed[0]]) { $imageProblems += "$shown changed since it was reviewed" }
}
$desktopAssets = Join-Path $repo 'heimdall\rust\desktop\assets'
foreach ($file in Get-ChildItem $desktopAssets -File | Where-Object { $imageTypes -contains $_.Extension.ToLowerInvariant() }) {
    $shown = $file.FullName.Substring($repo.TrimEnd('\').Length + 1)
    $listed = @($reviewedDesktopImages.Keys | Where-Object { $_ -ieq $shown })
    if (-not $listed) { $imageProblems += "$shown (compiled into heimdall-desktop.exe) is not a reviewed image" }
    elseif ((Get-ImageHash $file.FullName) -ne $reviewedDesktopImages[$listed[0]]) { $imageProblems += "$shown (compiled into heimdall-desktop.exe) changed since it was reviewed" }
}
if ($imageProblems) {
    throw "Only reviewed images ship. Look at each of these, then list it with its SHA-256 in Build-Release.ps1:`n  $($imageProblems -join "`n  ")"
}

# Nor the old product name (renamed Harmony -> Heimdall in L6-11): no file name
# and no file text (UTF-8 or UTF-16) may carry a Harmony program, script, plugin,
# folder, package or environment-variable name. HarmonyLib, 0Harmony.dll and a
# "Harmony prefix" (HarmonyLib's patches) are the vendor library and stay, as does
# Fence's "harmony-version" refusal reason (the HarmonyLib version it checks).
$oldName = '(?i)(?<![0-9A-Za-z])harmony(?:[-_.\\/](?!(?:dll|version)(?![0-9A-Za-z]))|\s+\d)'
$leaks = @()
foreach ($file in Get-ChildItem $bundle -Recurse -File) {
    $bytes = [IO.File]::ReadAllBytes($file.FullName)
    $texts8 = [Text.Encoding]::UTF8.GetString($bytes); $texts16 = [Text.Encoding]::Unicode.GetString($bytes)
    $shown = $file.FullName.Substring($bundle.Length + 1)
    if ($shown -match '(?i)(?<!0)harmony') { $leaks += "$shown has the old name in its path" }
    if ($file.Name -ne '0Harmony.dll') {
        foreach ($text in $texts8, $texts16) {
            $old = [regex]::Match($text, $oldName)
            if ($old.Success) { $leaks += "$shown has the old name: '$($old.Value)'"; break }
        }
    }
    foreach ($needle in @($profilePath) | Where-Object { $_ }) {
        if ($texts8.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase) -ge 0 -or
            $texts16.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase) -ge 0) { $leaks += "$shown contains '$needle'" }
    }
    if ($file.Extension -in '.md', '.txt' -and $file.Name -ne 'THIRD-PARTY-NOTICES.txt') {
        $note = [regex]::Match($texts8, $labNote)
        if ($note.Success) { $leaks += "$shown has a lab note: '$($note.Value)'" }
    }
    if ($file.Extension -eq '.md') {
        if ($texts8 -match 'file:///') { $leaks += "$shown has a file:/// link" }
        foreach ($link in [regex]::Matches($texts8, $linkPattern)) {
            if (Test-Path -LiteralPath (Resolve-DocLink $file.FullName $link.Groups['path'].Value)) { continue }
            $leaks += "$shown links to $($link.Groups['path'].Value), which is not in the bundle"
        }
    }
}
if ($leaks) { throw "The bundle names the build machine or the old product name, has lab notes or has broken links:`n  $($leaks -join "`n  ")" }

$previous = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
$commit = (& git -C $repo rev-parse HEAD 2>$null)
$ErrorActionPreference = $previous
$files = Get-ChildItem $bundle -Recurse -File | ForEach-Object {
    [ordered]@{ path = $_.FullName.Substring($bundle.Length + 1); bytes = $_.Length
        sha256 = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
}
[ordered]@{ schema = 'heimdall.release.v1'; version = $Version; commit = "$commit"
    built = (Get-Date).ToUniversalTime().ToString('o'); keenBuildTested = '26815074'
    vendor = @([ordered]@{ path = 'plugins\0Harmony.dll'; version = $harmonyLibVersion; sha256 = $bundledHarmonySha256; source = $harmonyLibSource })
    files = @($files)
} | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $bundle 'manifest.json') -Encoding UTF8

$zip = "$bundle.zip"
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip }
Compress-Archive -Path (Join-Path $bundle '*') -DestinationPath $zip
# The checksum owners compare against (QUICKSTART step 0); publish it beside the zip.
$zipHash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
[IO.File]::WriteAllText("$zip.sha256", "$zipHash  $([IO.Path]::GetFileName($zip))`r`n", (New-Object Text.UTF8Encoding $false))
"Bundle: $bundle"
"Zip:    $zip ($([math]::Round((Get-Item $zip).Length / 1MB, 1)) MB)"
"SHA256: $zipHash ($zip.sha256)"
