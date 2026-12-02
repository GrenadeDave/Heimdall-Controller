# Heimdall.Native.Shared: grid fingerprint v1

One versioned library answers the three questions that the old hashes mixed together. Each question has its own digest:

| Digest | Question | Scheme string | Survives | Changes when |
|---|---|---|---|---|
| **identity** | Is this the same logical grid? | `heimdall.grid.identity/1` | entity-ID remap, world moves, rebuild, damage, rename, looting | a member's Heimdall logical id changes, or the member set changes |
| **payload** | Are these exactly the archived bytes? | `heimdall.grid.payload/1` | nothing | any byte changes, including entity IDs and positions |
| **structure** | Is this grid built the same way? | `heimdall.grid.structure/1` | entity-ID remap, world translation and rotation, member order and block order | any in-scope block value changes (see below) |

`GridFingerprint.Version` is `1`. If you change what a digest covers, or how any value is formatted, bump the version and the scheme strings. Digests from different versions never compare.

Keep every decision tied to the right question:
- **Restore refuses while the original exists:** identity, plus the original's entity ID in the same world.
- **Archive intact:** payload.
- **Restored grid is the archived grid:** structure, computed on the builder at capture and on the spawned live grid.

## What each digest includes and excludes

The authoritative lists are `GridFingerprint.{Identity,Payload,Structure}{Includes,Excludes}`. Print them in receipts.

**Identity** includes:
- the Heimdall logical group ID
- the sorted logical grid IDs of every member

It excludes:
- entity IDs
- world pose
- every block, name, owner and cargo value

`Identity()` returns `null` if any member has no logical ID. Null means "unassigned", never "matches". Use `MintLogicalId()` at first capture.

**Structure** includes:
- member count
- per grid: size, static flag and block count
- per block:
  - definition **type and subtype**, with the `MyObjectBuilder_` prefix removed
  - minimum cell and orientation (forward and up)
  - colour HSV (4 decimals) and skin
  - canonical owner key and share mode
  - integrity and build ratios (3 decimals)
- mechanical and connector links (base↔top, connector partner), written as target member and cell, or as `external`
- cargo per block and inventory index: item type and subtype with the summed raw amount. Stack layout is ignored.

Structure excludes:
- entity IDs
- world pose and velocity
- subgrid relative pose (rotor angle and piston extension drift)
- names, custom data, terminal settings, toolbars and PB scripts. The payload digest covers these.
- inventories of `Reactor`, `OxygenGenerator`, `OxygenTank`, `HydrogenEngine`, `Refinery`, `Assembler`, `SurvivalKit`, `Drill`, `ShipGrinder` and `ShipWelder`
- power, gas, battery, timer and queue state
- input order

## Layout

| File | Engine? | Contents |
|---|---|---|
| `GridShape.cs` | no | The engine-neutral group, grid, block, link and inventory model |
| `GridFingerprint.cs` | no | The digests, the canonical text and `Differences()` for diagnostics |
| `LegacyRecipes.cs` | no | The v0 recipes, for side-by-side reporting while L1 migrates |
| `Engine/EngineGridReader.cs` | net48 only | `FromBuilders(...)` and `FromLive(...)` (game thread). Owner resolvers: `IdentityOwner` and `SteamOwner` |

The core files must compile as C# 5, because the verifier builds them with the .NET Framework `csc`. Don't use `$""`, `?.`, `nameof` or expression bodies.

Targets:
- `net48`: the full library
- `netstandard2.0`: the core only

Build:
```powershell
dotnet build -c Release heimdall/src/Heimdall.Native.Shared
```

Offline proof: `verification/Test-GridFingerprint.ps1`, which uses the fixture `verification/fixtures/grid-fingerprint.v1.json`. The fixture's golden digests pin the v1 canonical format.

## How the canonical text is built

1. Map every block entity ID to (member, cell), so that links become positions.
2. Compute each member's *local* digest. In this pass, links to other members name only the target cell, so the result doesn't depend on member order.
3. Order the members by local digest. Break ties between identical members by their sorted inbound links (source local digest, role and source cell).
4. Emit `heimdall.grid.structure/1`, `grids=N`, and then for each member `gK|size=…|static=…|blocks=…` followed by its sorted `gK|b|…`, `gK|r|…` and `gK|i|…` lines. Hash the result as UTF-8 joined by `\n` with SHA-256.

If two members are still indistinguishable after the tie break, the code adds an `indistinguishable-members` warning. In that case any assignment produces the same text, except for links that cross between the identical twins.

## Replaced recipes (v0)

| Recipe | Where | Problems |
|---|---|---|
| Agent `GridManifest` | `Heimdall.Agent/GridManifest.cs` | Its header includes the **world position**, so any move changes the hash. It uses `Position` where the builder uses `Min`, so live and builder views disagree. It hashes cargo per stack, and only for cargo containers. |
| Destination, Probe and Spawn `StructureHash` | `DestinationPlugin.cs:501`, `ProbePlugin.cs:798`, `SpawnPlugin.cs:880` | The line is `Size\|static` then `Min\|subtype\|fwd,up`. It is **subtype only**, so a different type with the same or an empty subtype collides. It ignores colour, owner, damage, cargo and links, and covers a single grid only. Destination uses the entity ID to tell a source from its copy, which does not survive a remap. |
| Fence `StructureHash` | `FencePlugin.cs:1093` | A count line, then `subtype\|Min`. It also ignores orientation, size and the static flag. |

`LegacyRecipes.SharedStructureV0` and `FenceStructureV0` reproduce the last two recipes, so that you can report old and new digests side by side during migration.

## Save evidence: when a save counts (`Engine/SaveEvidence.cs`, owned by L1)

`MySession.OnSaved(true)` fires when the **in-memory snapshot** is taken. The world is then written to disk on another thread, which took 25 s under load in the L1 lab. A process that dies in that window loses the save. L1's live slice C lost a transferred grid this way. Any receipt that claims a save (transfer, backup, host-observed save) must wait for `SaveEvidence.Check(...) == Durable`:

1. **No save in progress:** `SaveEvidence.EngineSaving()` returns false.
2. **The world file shows it:** a complete `SANDBOX_0_0_0_.sbs` (it contains `</MyObjectBuilder_Sector>`), with a last-write time no earlier than one second before the save began, contains `<EntityId>N</EntityId>` for each entity that should be present, or for none of them when they should be absent. Mixed results are `Contradicted`, and the receipt must not be written.

What it pins:

| Pin | Value |
|---|---|
| Async save flag | `Sandbox.Game.Screens.Helpers.MyAsyncSaving.InProgress` (static `bool` property) |
| Snapshot flag | `Sandbox.Game.World.MySession.m_isSnapshotSaveInProgress` (private instance `bool`, read on `MySession.Static`) |
| Build proven on | App Version `01_211_019`, `Sandbox.Game.dll` SHA-256 `bb2966fcd557ffefa9ab061b8971dbd8129e3244aa29c1feda0f750d9d41d6f2` (`PinnedAppVersion`, `PinnedSandboxGameSha256`) |
| Sector check | the XML `SANDBOX_0_0_0_.sbs` only; `.sbsB5` is not read |

The engine probe uses reflection only, so the file compiles without the engine (C# 5, framework `csc`). If either flag cannot be resolved on a build, `Observable` is false, `EngineSaving()` always returns true, and nothing is ever durable. That is fail closed: re-pin and re-prove on a new build before trusting it. Call `EngineSaving()` from any thread, then call `Check` from a worker thread, because it reads the sector file (up to 512 MiB).

## Payload codec v1 (`PayloadCodec.cs`, owned by L2)

`heimdall.payload.codec/1` is a versioned container for grid payloads: Backup archives today, and transfer payloads once L1 adopts it. It's engine-free, C# 5 compatible, and builds for both targets.

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | magic `89 48 50 43 0D 0A 1A 0A` (`"\x89HPC\r\n\x1a\n"`) |
| 8 | 1 | header version, `1` |
| 9 | 1 | codec: `0` none, `1` deflate (raw RFC 1951) |
| 10 | 2 | flags, `0` (anything else is refused) |
| 12 | 8 | decoded length, little-endian |
| 20 | 32 | SHA-256 of the decoded bytes |
| 52 | … | body |

**Rules:**
- **Backward compatible:** bytes without the magic are a *legacy* payload, the raw protobuf that every archive before codec v1 stored. `Decode` returns them unchanged with `Codec = "legacy"`.
- **What digests cover:** the payload digest (`heimdall.grid.payload/1`, and `payloadSha256` in manifests and transfer receipts) stays the hash of the **stored** bytes. The header's decoded digest proves that decoding gave back exactly what was encoded.
- **Refusal codes** (`CodecException.Code`): `truncated`, `unsupported-version`, `unsupported-codec`, `unsupported-flags`, `too-large` (decoded length above 512 MiB by default; this is the bomb guard), `length-mismatch`, `corrupt` and `digest-mismatch`.
- **Encoder names:** `none`, `deflate` or `deflate-fastest` (the default for new archives), and `deflate-optimal`. All of them decode the same way.
- **Tests:** `verification/Test-SharedPerf.ps1`, including a pinned golden header.

## Spawn budget (`SpawnBudget.cs`, owned by L2; L1 adopts it for transfers)

This is one per-frame game-thread budget for **every** Heimdall spawner in the server process, so one large restore or transfer cannot stall a full server. It is a token bucket, measured in milliseconds:

- **Refill and admission:** each frame refills `BudgetMsPerFrame` (default 8 ms; Backup reads `HEIMDALL_SPAWN_BUDGET_MS`), up to one full frame's budget. `TryAdmit(frame, estimateMs, waitedFrames)` admits a unit when the bucket holds `min(estimate, budget)`.
- **Oversized units** (one big group add, which the engine cannot split) run only on a frame where no other spawn work ran.
- **Charging:** `Charge(frame, actualMs)` books the measured cost. Debt carries over, so the long-run average stays at or below the budget whoever spends it.
- **Starvation guard:** a unit refused `MaxDeferFrames` times (default 600) is admitted with the reason `starvation-guard`.
- **Shared state:** the ledger is a `double[]` in the AppDomain slot `heimdall.spawn-budget.v1`, so plugins that each load their own copy of this assembly still share one budget. The first caller's budget wins.

**How Backup uses it (`strategy: "async"`):**
1. `MyEntities.CreateAsync(builder, addToScene: false, …)` runs grid Init on Keen's entity-creation thread. The game thread's parallel-update drain does not wait for that thread, so it doesn't spin for the whole Init.
2. Once every grid of the linked group has finished Init, the whole group is added to the scene with `MyEntities.Add`, in one frame, once the budget admits it. **The unit is the linked group, never a single grid.** Adding mechanically linked grids in different frames left the 2,187-block platform outside its own group (live run `sliceg-perf-fleet-2`). L1: admit a transfer's group the same way.
3. The measured add time is charged, and so are the per-frame link checks.
