# Heimdall

Heimdall runs several Space Engineers dedicated servers on one Windows PC as a
single cluster. It uses Keen's own dedicated server and its built-in `-plugin`
switch: there is no replacement game server and no third-party plugin loader.

It has four parts:

- **The supervisor** (`heimdall-host`) starts, stops, restarts and updates the
  servers. It saves before every stop and restarts a server that crashes. Game
  updates go through SteamCMD into a fresh install, with a canary run and
  rollback.
- **The Controller** (`heimdall-controller`) is the cluster's memory: ranks,
  bans, the audit log, grid backups, chat, players and transfers between servers.
- **The console** (`heimdall-desktop`) is the owner's window onto all of it.
- **The plugins** (`Heimdall.Native.*`, C# for .NET Framework 4.8) run inside
  each server: chat commands and ranks, grid backup and restore, the in-game
  player panel, and moving players and their grids between servers.

A small workshop mod (`heimdall/client-mod`) lets a server send a player to
another server in the cluster. Players never install it; it downloads like any
server mod. `heimdall-migrate` splits an existing world into a cluster.

Heimdall is at version 0.x: usable, still changing.

- **Source:** https://github.com/GrenadeDave/Heimdall-Controller
- **Issues / Discussions:** bug reports and feature requests go to
  [Issues](https://github.com/GrenadeDave/Heimdall-Controller/issues); questions and ideas go to
  [Discussions](https://github.com/GrenadeDave/Heimdall-Controller/discussions).

![The Servers page](docs/screenshots/servers.png)

![Whole-server backups on a schedule](docs/screenshots/backups.png)

![Starter kits for players](docs/screenshots/kits.png)

## Documentation

| For | Read |
|---|---|
| Installing and running a release | [QUICKSTART.md](heimdall/dist/bundle/QUICKSTART.md), then the [operator manual](heimdall/docs/OPERATOR-MANUAL.md) |
| Opening servers to players safely | [SECURITY.md](heimdall/docs/SECURITY.md) |
| Moving an existing world into a cluster | [MIGRATION.md](heimdall/docs/MIGRATION.md) |
| Chat commands and ranks | [PLAYER-COMMANDS.md](heimdall/docs/PLAYER-COMMANDS.md), [COMMANDS.md](heimdall/COMMANDS.md) |
| Backups | [BACKUP-JOBS.md](heimdall/BACKUP-JOBS.md), [BACKUP-SCHEDULES.md](heimdall/docs/BACKUP-SCHEDULES.md) |
| Writing a plugin | [PLUGIN-ECOSYSTEM.md](heimdall/PLUGIN-ECOSYSTEM.md) and the sample in `heimdall/src/Heimdall.Sdk.Sample` |
| Publishing the client mod | [PUBLISHING.md](heimdall/client-mod/PUBLISHING.md) |
| The Rust programs in detail | [heimdall/rust/README.md](heimdall/rust/README.md) |

## Repository layout

| Folder | What it holds |
|---|---|
| `heimdall/rust` | The Cargo workspace: `host`, `controller`, `desktop` (Slint UI), `migrate`, and the shared crates `authority`, `sector` and `wire` |
| `heimdall/src` | The server plugins, `Heimdall.Sdk` for third-party plugin authors, and `Heimdall.Sdk.Sample` |
| `heimdall/client-mod` | The players' workshop mod (scripts, thumbnail, publishing steps) |
| `heimdall/dist` | `Build-Release.ps1` and the files every release bundle carries (start and stop scripts, example config, quick start) |
| `heimdall/docs` | Owner documentation |
| `verification` | Offline tests for the plugins' engine-free code, and the fixtures the Rust tests read |

## Building

You need Windows 10 or 11 (x64) and:

- **Rust** through [rustup](https://rustup.rs). `heimdall/rust/rust-toolchain.toml`
  pins the toolchain, and rustup installs it on first use.
- **The .NET SDK** and the **.NET Framework 4.8 Developer Pack**, for the plugins.
- **Space Engineers Dedicated Server** (Steam app 298740). The plugins compile
  against its assemblies in `DedicatedServer64`. They are not in this repository.
- **HarmonyLib 2.4.2.0** (`0Harmony.dll`, MIT,
  [pardeike/Harmony](https://github.com/pardeike/Harmony)), from the NuGet
  package Lib.Harmony 2.4.2. It is not in this repository; see below.

### Getting 0Harmony.dll

Take `lib/net48/0Harmony.dll` from the NuGet package
[Lib.Harmony 2.4.2](https://www.nuget.org/packages/Lib.Harmony/2.4.2) and put
it at `heimdall/reference/0Harmony.dll` (ignored by git). From the repository
root in PowerShell:

```powershell
Invoke-WebRequest https://www.nuget.org/api/v2/package/Lib.Harmony/2.4.2 -OutFile Lib.Harmony.2.4.2.zip
Expand-Archive Lib.Harmony.2.4.2.zip Lib.Harmony.2.4.2
New-Item -ItemType Directory -Force heimdall\reference | Out-Null
Copy-Item Lib.Harmony.2.4.2\lib\net48\0Harmony.dll heimdall\reference\
(Get-FileHash heimdall\reference\0Harmony.dll -Algorithm SHA256).Hash
```

The hash must be
`77E6901ECC606AEC66C2A972782A3779E4F50C037D2D165EB7ECECDD4D8F794D`.
`Build-Release.ps1` refuses any other file.

### The Rust programs

```powershell
cargo build --manifest-path heimdall/rust/Cargo.toml --release --locked
cargo test --manifest-path heimdall/rust/Cargo.toml --workspace --locked
```

### The plugins

Each plugin is an ordinary SDK-style project. Pass the dedicated server's
`DedicatedServer64` folder if it is not in Steam's default library:

```powershell
dotnet build heimdall/src/Heimdall.Native.Commands/Heimdall.Native.Commands.csproj -c Release `
  -p:EngineRoot="E:\SteamLibrary\steamapps\common\SpaceEngineersDedicatedServer\DedicatedServer64"
```

`-p:HarmonyReference=<path to 0Harmony.dll>` overrides the default
`heimdall/reference/0Harmony.dll`.

### A release bundle

`Build-Release.ps1` builds everything and writes `dist\Heimdall-<version>.zip`
with the programs, plugins, scripts, docs and third-party notices:

```powershell
& heimdall\dist\Build-Release.ps1 -EngineRoot "E:\SteamLibrary\steamapps\common\SpaceEngineersDedicatedServer\DedicatedServer64"
```

It checks `0Harmony.dll` against a pinned SHA-256 before it builds.

### Offline tests

Each `verification\Test-*.ps1` compiles one plugin component with its tests
using the .NET Framework compiler and runs them, without a game server:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File verification\Test-Retention.ps1
```

## Licence

Heimdall is released under the [MIT licence](LICENSE).
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) lists the third-party software
Heimdall builds with; each keeps its own licence.

Space Engineers is a trademark of Keen Software House. Heimdall is not made by
or affiliated with Keen Software House.
