# Terrain reset (voxel reset)

Mining and digging leave holes in planets and asteroids. A terrain reset puts terrain that nobody uses back the way the world generator made it, ore included. It never touches terrain near a base, a beacon, a grid or a player.

**It is off by default.** You can always preview what it would do. A reset happens only when you start one yourself from a preview.

## What gets reset

The server splits changed terrain into cubes (64 m by default). A cube is reset only if **every** rule below lets it go.

| Rule | Keeps a cube when… | Setting |
|---|---|---|
| Age | it was changed less than this many minutes ago | `ageMinutes` (default 1440 = one day) |
| Beacons | it overlaps the sphere around an **owned** beacon | `protectBeacons`, `radiusMode`, `fixedRadiusM`, `minBeaconRadiusM` |
| Stations | it overlaps the sphere around an **owned station**: a static grid with at least `minStationBlocks` blocks. The sphere covers the station plus `stationRadiusM` | `protectStations`, `stationRadiusM`, `minStationBlocks` |
| Grids | it is closer than this to **any** grid, owned or not. **At least 10 m**: a cube under or next to a grid is never reset | `gridDistanceM` (default 50) |
| Players | it is closer than this to any character. **At least 50 m** | `playerDistanceM` (default 500) |
| Your sector | it is not wholly inside a sector this server owns (clusters only) | the sector plan |

**Beacon radius:**
- `radiusMode: "broadcast"` uses each beacon's own broadcast radius. A player can turn their beacon up to protect more.
- `radiusMode: "fixed"` uses `fixedRadiusM` for every beacon.
- Either way, a beacon protects at least `minBeaconRadiusM` (default 50 m).

**A reset restores the generator's shape, not the shape a map was shipped or saved with.** Some stock and hand-made asteroids were stored in a shape their generator does not make. Keen counts that whole asteroid as changed, so a reset would reshape it.
- Example: the lab world's BaseAsteroid. Every one of its cells reads as changed, and after a reset its test holes stayed empty: the generator makes no rock there.
- A base on such an asteroid is kept by the beacon, station and grid rules.
- Preview first, and look at `voxelMaps` for a map where every cell is a candidate.

**Not reset:**
- **Terrain with no generator** behind it, such as an asteroid stored only as a file. The preview lists it as `no-generator`.
- **Boulders.**
- **Terrain Keen cannot date** (`age-unknown`).

## How to use it

1. **Preview.** Queue a preview for one server. It changes nothing.
2. **Read it.** For each cube it shows:
   - where it is, and which voxel map;
   - how old the change is;
   - whether it would be reset, or why it is kept.

   It also shows totals per voxel map, per sector and per reason, and the volume.
3. **Turn it on** (`enabled: true`, for all servers or per server).
4. **Apply** that preview, or only some cubes from it.

   Each cube is checked again on the server just before it is reset, because grids and players move. A cube that now breaks a rule is skipped and reported.
5. **Read the result.**
   - Every reset is written to `HeimdallBackup/terrain/resets.jsonl` and to the server log.
   - The world is saved at the end of the apply.

**When an apply is refused:**
- the reset is off;
- the settings changed since the preview (preview again);
- the preview is more than two hours old;
- another apply is still waiting for that server.

**Schedule:** you can set one (`schedule.previewEveryMinutes`, from 15 to 10080). It only queues previews. Nothing is ever reset unattended.

## Controller routes

All routes need the operator token.

| Route | What |
|---|---|
| `GET /v1/terrain/settings` | `{settings, revision, updatedUnixMs, defaults, limits}`. Revision 0 means never saved (the defaults). |
| `PUT /v1/terrain/settings` | Body `{revision, settings}`, where `revision` is the one you read. Returns `{revision}`. Refusals: `409 terrain-settings-revision` (someone else saved first; the current revision is in the body) or `400 terrain-settings-invalid` with `field`. |
| `POST /v1/terrain/jobs` | Body `{node, mode: "preview"}`, or `{node, mode: "apply", previewJobId, cells?: [id…]}`. Optional `Idempotency-Key` header. Returns `{job, replayed}`. |
| `GET /v1/terrain/jobs?node=&limit=` | `{jobs: [{job, counts}]}`, newest first. |
| `GET /v1/terrain/jobs/{id}` | `{schema: "heimdall.terrain.job/1", job, preview?, apply?}`. See below. |

**`preview`:**
- `counts`: `candidates`, `reset`, `protected`, `overCap`, `resetVolumeM3`, `protectedVolumeM3`;
- `protectedByReason`, `voxelMaps`, `voxelMapsSkipped` and `zones`;
- `sectors`: `[{sector, resetCells, keptCells, resetVolumeM3, keptVolumeM3}]`;
- `resettableInOwnSector`;
- `cells`: each cube has `id`, `voxelName`, `voxelKind`, `center`, `worldMin`, `worldMax`, `sizeM`, `ageMinutes`, `volumeM3`, `action` (`reset` or `protected`), `reasons`, `sector` and `inOwnSector`.

**`apply`:**
- `counts`: `requested`, `reset`, `protected`, `already-pristine`, `revert-not-applied`, `voxel-unavailable` and `resetVolumeM3`;
- `cells`: each with `id`, `outcome`, `reasons`, `path`, `frames` and `wallMs`.

### Settings, in full (`heimdall.terrain.settings/1`)

```json
{
  "schema": "heimdall.terrain.settings/1",
  "enabled": false,
  "rules": {
    "protectBeacons": true, "radiusMode": "broadcast", "fixedRadiusM": 500, "minBeaconRadiusM": 50,
    "protectStations": true, "stationRadiusM": 300, "minStationBlocks": 50,
    "gridDistanceM": 50, "playerDistanceM": 500, "ageMinutes": 1440,
    "cellSizeM": 64, "maxCells": 500
  },
  "schedule": { "previewEveryMinutes": 1440 },
  "nodes": { "beta": { "enabled": false, "fixedRadiusM": 900 } }
}
```

**Per-server overrides:** an entry under `nodes` overrides any of these for that server only:
- `enabled`;
- `protectBeacons`, `radiusMode` and `fixedRadiusM`;
- `protectStations`, `stationRadiusM` and `minStationBlocks`;
- `gridDistanceM` and `playerDistanceM`;
- `ageMinutes` and `maxCells`.

**Validation:**
- A value out of range is refused, never quietly changed.
- `cellSizeM` is 16, 32, 64, 128 or 256.
- `maxCells` is at most 2000.

## How it works (for the curious)

- **Finding changed terrain:** Heimdall splits each voxel map into cubes, looking only where Keen reports data that differs from the generator. The cubes that still differ are the candidates.
- **How old a change is:** Keen records when each region was last written to; its own trash-removal "voxel revert" uses the same record.
  - Keen keeps that record only while the server runs. It does not come back from a save.
  - So a change made before the server started counts as **at least as old as the server's uptime** (`ageSource: "before-server-start"`). Right after a restart nothing passes a one-day age rule; it starts to pass once the server has run for a day.
- **Resetting a cube:** it is the admin voxel hand's **Revert**, the same Keen call, on that cube.
  - Keen deletes the stored changes, so the generator's shape and ore come back.
  - Keen sends the change to connected players.
  - If part of the cube is still changed afterwards, Heimdall finishes it on the server with the exact range, the way Keen's own trash revertor does. The result says so (`path: "voxel-hand+exact-range"`), and connected players see that part after they reload the map. This happens:
    - on the edge of a voxel map, where Keen's revert leaves a one-voxel shell;
    - when the box holds a character or a moving grid;
    - when another voxel operation is still running on that map.
- **Where the code is:** the rules are in `TerrainPlanner.cs` and the engine calls in `TerrainOps.cs` (Backup plugin). The Controller side is in `controller/src/terrain.rs`.
