# Block refresh on spawn

When a mod changes a block (for example, it makes an assembler hold more), grids that already existed keep the old value. Ships from prefabs, blueprints, encounters or backups made before the change still spawn with the old capacity. Block refresh fixes that every time a grid enters the world.

**It is off by default.** When you turn it on, it starts in **preview mode**: it logs what it would change and changes nothing.

## Why it happens

Each block in a saved grid carries its inventory's capacity (volume, mass, item count). When Keen builds the block, it uses the **saved** capacity instead of the block's current definition. It also throws away any item that no longer fits the saved capacity.

The source is Keen's `MyInventory.Init` and `OnAddedToContainer` in Sandbox.Game.dll. See `reports/L2-12.md` for the exact code.

## What it changes

| Value | What block refresh does |
|---|---|
| Inventory volume, mass, item count | Set to the definition's value. **Never set below what the inventory holds now.** If the items would not fit the new size, the old size is kept and logged as `overfill-kept`. It is tried again the next time the grid enters the world. |
| A block on your swap list (X becomes Y) | X is replaced by Y, only where your rule says (see Swaps). |

**Items are never deleted.**

## Where grids enter the world

The refresh runs every time a grid enters the world, before any block of it is built. Each entry is logged with its source.

| Source | What |
|---|---|
| `mes` | Modular Encounters Systems spawns |
| `encounter`, `cargo-ship`, `respawn-ship`, `prefab` | Keen's own encounters, cargo ships, respawn ships and prefabs |
| `paste` | Blueprints and pastes |
| `projector` | Each block welded from a projection |
| `transfer` | Grids arriving from another server (L1) |
| `restore` | Heimdall backup restores (L2) |
| `fix-ship` | L7's Fix ship button |
| `npc`, `other` | Anything else (`npc`: the grid is flagged as NPC-spawned) |
| `world-load` | Grids loading with the world. **Off by default.** Use the sweep for grids already in the world. |

You can turn each source on or off.

## Swaps

A swap rule turns block X into block Y when a grid spawns. Use it when a mod replaces a block with a better one.

**A rule is refused when you save it** if Y does not fit where X was. Y must have:
- the same block type (both cargo containers, say);
- the same grid size (large or small);
- the same block size;
- the same mount points.

**Also refused:**
- a chain (Y is itself swapped);
- a second rule for the same X;
- a Y that players cannot build.

The check runs against each server's block list (the `catalog` job). Ask for a catalog before you add swaps.

**By default, a swap never applies to these sources:**
- `restore`
- `transfer`
- `fix-ship`
- `world-load`

They bring back a player's own grid as it was. A rule can name its own `sources` to change this.

## Grids already in the world: the sweep

1. **Sweep preview.** Lists every grid with a stale capacity and what would change. It changes nothing.
2. **Sweep apply.** Fixes the grids from that preview (or the ones you pick).
   - It needs block refresh turned on for that server.
   - It needs a preview made under the same settings and at most two hours old.
   - It sets each capacity live, never below the contents.
   - The world is saved at the end.
   - Connected players see the new capacity after they reconnect.

## Controller routes (operator token)

| Route | What |
|---|---|
| `GET /v1/refresh/settings` | Returns `{settings, revision, updatedUnixMs, everPreviewed, defaults, sources, limits}`. |
| `PUT /v1/refresh/settings` | Send `{revision, settings}`. Returns `{revision, configureJobs, swaps}` and queues a `configure` job on every server. |
| `POST /v1/refresh/swaps/validate` | Send `{swaps: [...]}`. Returns `{accepted, report}` without saving; for checking rules as they are typed. |
| `POST /v1/refresh/jobs` | Send `{node, mode}`, where `mode` is `configure`, `status`, `catalog`, `log`, `sweep-preview` or `sweep-apply`. `sweep-apply` also takes `previewJobId` and optional `grids: ["<entity id>"...]`. Returns `{job, replayed}`. |
| `GET /v1/refresh/jobs?node=&limit=` | Returns `{jobs: [{job, counts}]}`, newest first. |
| `GET /v1/refresh/jobs/{id}` | Returns `heimdall.refresh.job/1`: `{job, sweep?, swaps?, refused?, status?, recent?, fixes?, catalogBlocks?}`. |
| `GET /v1/refresh/catalog?node=` | Returns `{node, catalogJobId, count, blocks: [...]}`. Each block is `{id, name, gridSize, size, mounts, public, inventoryM3}`. |
| `GET /v1/refresh/audit?limit=` | Returns `{audit: [{id, unixMs, actor, action, node, detail}]}`: settings saved and jobs queued, newest first. |

**`PUT /v1/refresh/settings` refusals:**

| Code | Status | Meaning |
|---|---|---|
| `refresh-settings-revision` | 409 | Someone else saved first. |
| `refresh-settings-invalid` | 400 | The body names the bad `field`. |
| `refresh-preview-first` | 409 | Apply mode is refused until a revision with preview mode on was saved. |
| `refresh-catalog-missing` | 409 | You have swap rules but no server catalog yet. |
| `refresh-swaps-refused` | 400 | The body has `swaps.nodes.<node>.rules[]`, each `{from, to, accepted, reason}`. |

**`sweep-apply` refusals:**
- `refresh-disabled`
- `refresh-preview-not-found`, `refresh-preview-unusable`
- `refresh-preview-stale`
- `refresh-settings-changed`
- `refresh-grid-not-in-preview`
- `refresh-nothing-to-fix`
- `refresh-apply-active`

### Settings (`heimdall.refresh.settings/1`)

```json
{
  "schema": "heimdall.refresh.settings/1",
  "enabled": false,
  "mode": "preview",
  "refreshInventories": true,
  "sources": { "paste": false },
  "swaps": [
    { "from": "CargoContainer/LargeBlockSmallContainer", "to": "CargoContainer/ModSmallContainer" },
    { "from": "Assembler/LargeAssembler", "to": "Assembler/ModAssembler", "sources": ["mes", "prefab"] }
  ],
  "nodes": { "beta": { "enabled": true, "mode": "apply" } }
}
```

- `sources` lists only the sources you change; the rest keep their defaults.
- A block id is `TypeId/SubtypeId`, with or without the `MyObjectBuilder_` prefix.

### The fix log

Each change is one line in `HeimdallBackup/refresh/fixes.jsonl` on the server, and also goes to the server log. The `log` job returns the newest lines, and `status` returns counters per source.

A line (`heimdall.refresh.fix/1`) has:
- `source` and `mode` (`preview` or `apply`);
- `grid` and `gridName`;
- `inventoriesChecked`, `inventoriesFixed`, `overfills` and `swaps`;
- `details`: up to 40 rows of `{block, at, inventory, outcome, changes[{field, from, to, action}], items}`.

A sweep writes the same lines with `source: "sweep"`.

## For other plugins (L1 transfer, L7 Fix ship)

Two `AppDomain` data slots use plain .NET types only, so no assembly reference is needed:

```csharp
// Before you add a grid's object builder: say where it comes from.
var tag = AppDomain.CurrentDomain.GetData("heimdall.refresh.tag.v1") as Action<object, string>;
if (tag != null) tag(gridBuilder, "fix-ship");   // or "transfer"
MyAPIGateway.Entities.CreateFromObjectBuilderParallel(gridBuilder, true, ...);

// Or refresh a builder yourself now (returns the fix row):
var refresh = AppDomain.CurrentDomain.GetData("heimdall.refresh.apply.v1") as Func<object, string, IDictionary<string, object>>;
```

Untagged grids are still refreshed. The call stack names their source, or they count as `other`.

## Limits

- **Projector welds:** a block welded from a projection is refreshed when it is built. This path is not yet proven live (see the report).
- **0Harmony.dll:** the patch needs `0Harmony.dll` beside the Backup plugin. The supervisor stages it when Commands, Fence or Spawn run on the same instance. Without it the plugin logs `refresh-start patch=refused:...` and the rest of backup still works.
- **Unknown block types:** a block whose inventory capacity Heimdall cannot work out is never changed. It is counted as `definitionUnknown`.
- **Sweep and connected players:** after a sweep apply, connected players see the old capacity until they reconnect. The server enforces the new one.
