# Moving an existing world to Heimdall

This guide is for an owner who ran **one** Space Engineers server with several planets and player bases. It turns that world into a Heimdall cluster: **one server per sector**, each holding only what is inside its boundary, with nothing lost and nothing duplicated.

Status (L6 slice B, 2026-11-29):

| Step | State |
|---|---|
| 1. Import the world and propose sectors | **Built.** `heimdall-migrate` and the Universe editor's **Import existing world…** (clicked through in the app) |
| 2. Split plan (dry run) and straddler decisions | **Built, offline.** `heimdall-migrate split`, `heimdall-migrate decide` |
| 3. Split execution on copies, and rollback | **Run live** on a two-node lab split (`verification/Test-MigrateLive.ps1`, report L6-02). Section 3 |
| Registry seeding (players, factions) | **Run live** against L1's Controller |
| **Create cluster from this world** (the whole of step 3, into the servers Heimdall manages, with Undo) | **Built**: Universe editor panel and `heimdall-migrate create-cluster` / `undo-cluster` (L6-03). Section 4; owner's steps in OPERATOR-MANUAL §13 |

Nothing in steps 1–2 writes to a save. The tool refuses to write any output inside a save folder.

---

## 1. Import the world

**Always work on a copy.** Stop the old server, then copy its whole world folder (the one holding `Sandbox.sbc`) somewhere else. The importer opens files read-only, but every later step also works from copies, so start the habit here.

### In the app

**Universe editor → Import existing world…** → choose the copied world folder.

![The Universe editor after importing a copied world: 8 bodies and 9 proposed sectors, unsaved](images/l6-import-world.png)

The editor reads the save and replaces the current draft with a proposed plan. It is **unsaved**: review it, change anything, then **Save**. The status line says what was found and lists any sectors that were shrunk or merged.

### From a terminal

```powershell
heimdall-migrate inspect "C:\Worlds\MyWorld-copy"
heimdall-migrate propose "C:\Worlds\MyWorld-copy" --out C:\Heimdall\plans\myworld.json [--servers alpha,beta]
```

`--servers` matters only for a world with no planets (below). The app passes your servers itself.

### What is read

| From | What |
|---|---|
| `Sandbox.sbc` | session name, game version, mods (Workshop IDs), identities, players (Steam ID → identity), factions and members, NPC identities |
| `SANDBOX_0_0_0_.sbs` | planets and moons (name, generator, seed, centre, radius, atmosphere, hill radius), asteroid voxel maps, every grid (blocks, owners, builders, static or not, position and rotation, rotor/piston/hinge, connector and landing-gear links, seated pilots), characters, and other entities (floating objects, bags, safe zones) |

- A gzip-compressed sector (the game's "compress saves" option) is read directly.
- A save with only the binary sector (`SANDBOX_0_0_0_.sbsB5`) is refused with a reason. Load and save it once in the game or the dedicated server to write the XML sector.
- **Planet centre.** The save stores the corner of the planet's voxel storage. The importer adds half the storage size, which the game sizes as the next power of two that holds the hill diameter. For every stock planet in *Star System* this gives the expected centre (EarthLike at the origin).

### Grid groups

Grids joined by **rotors, pistons, hinges, wheels** (mechanical) or by a **locked connector or landing gear** count as one group. This matches the engine's *Physical* grouping that Heimdall Backup uses, so a ship docked to a station stays with the station. A landing gear locked to a planet or asteroid does not join anything.

### The proposed plan

| Sector | Shape and size | Owner node |
|---|---|---|
| One per planet or moon (`role: planet` or `moon`, parent `space`) | a sphere at the planet centre, radius = the larger of the atmosphere and the hills, plus 10 % (at least hills + 5 km) | `node-<planet>` |
| `space` (root) | a sphere around every planet sector, grid, character and asteroid, plus 50 km | `node-space` (the host) |
| `general` (General Sector) | catch-all for anything outside every sphere | `node-space` |

- **Neighbours too close.** When two planets' spheres would overlap (a moon in a close orbit), both are shrunk proportionally, never below their hills. The status line says so.
- **Inseparable bodies.** When even the hills cannot be separated, the bodies share one sector and one server ("EarthLike + Moon").
- **Moons** are the stock moon generators (Moon, Europa, Titan, Triton) and any body under 25 km radius. Change the kind in the editor if needed.
- **The plan's `migration` block** records the source folder, counts and mod list. The editor preserves it, and the Controller ignores it.

Rename nodes to the servers you will run (one per planet, or put two small moons on one node by giving them the same owner).

### A world with no planets (L6-07)

A space-only world (Green Station, an empty-space survival start) has no body to build sectors around. The proposal then uses a default you can adjust like any other:

| Item | What |
|---|---|
| `body-world-centre` | a 1 km marker body (kind `moon`, named "World centre (marker, not a planet)") at the centre of the grids. Plans need at least one body; it only shows on the map |
| `space` (root) | a sphere around everything's bounding box (plus 50 km), owned by your **first server**, which hosts |
| `space-2`, `space-3`, … | one box per further server, children of `space`: slabs of the bounding box, 20 m apart, cut where about the same number of blocks falls on each side. The cuts are chosen in this order: (1) through gaps no ship reaches across, trying the axes widest spread first, so nothing needs deciding; (2) halfway between ships' centres on the widest axis, leaving any ship that reaches across for the cluster panel's boundary decisions; (3) evenly, if there are fewer ship groups than servers |
| `general` | as above, owned by the first server |

The root keeps the first slab and everything outside the boxes. The app knows your servers, so the sectors are already owned by them and need no mapping. From a terminal, pass `--servers`. Without it, all of space goes to one node, `node-space`. The note on the status line says which axis and which kind of cut was used. Checked on copies of the stock worlds, two servers: *Asteroid Armory* splits 4,773 / 9,919 blocks with no boundary grids; *Green Station*'s station groups overlap on every axis, so it splits 9,694 / 3,835 with one station group to decide; *Empty World* (no grids) splits evenly.

---

## 2. Split plan (dry run)

```powershell
heimdall-migrate split "C:\Worlds\MyWorld-copy" C:\Heimdall\plans\myworld.json --json C:\Heimdall\plans\myworld-split.json --table C:\Heimdall\plans\myworld-split.txt
```

Each **grid group** goes to exactly one sector, decided by one point:
- a group with a static grid (a base) uses the **largest static grid's block centre**, so a ship docked to a base stays with the base;
- any other group uses its **block-weighted centre**.

Points resolve like live routing: the deepest sector containing the point wins (a planet sector beats `space`), and the General Sector takes only what no sphere holds.

The report (table and JSON) gives:

| Section | Meaning |
|---|---|
| Per sector | groups, grids, blocks, top owners by block count, characters, other entities, asteroids |
| **Boundary straddlers** | groups whose extent (a sphere around the anchor that holds every block) crosses a sector boundary. Each is tentatively assigned by its anchor; **you decide** with `heimdall-migrate decide` (section 3.0): assign it to a sector, or keep it in General |
| Outside every bounded sector | groups kept by the General Sector |
| Characters | a seated pilot goes with its grid; anyone else by position |
| Players with no character body | they spawn wherever they first join after the split |
| Registry seed | identity, player, NPC, faction and member counts for the cluster registry |
| **Reconciliation** | grids, groups, blocks, characters and other entities: assigned vs source; source duplicates; assigned more than once; never assigned |

**BALANCED** means every grid is assigned to exactly one real sector and every total matches the source. The command exits with code 2 otherwise. Do not go on to step 3 until it is balanced and every straddler is decided.

IDs in the JSON are strings (64-bit values lose precision in browsers).

---

## 3. Split execution

Goal: every node ends with a copy of the world holding exactly its sectors' grids; every removed grid has a verified archive identical to the copy kept by its owner; the original is untouched throughout.

The execution driver is `verification/Test-MigrateLive.ps1`. Every check it makes is a `heimdall-migrate` command (tested Rust); the script only stages copies, boots Keen's dedicated server with Heimdall Backup, and collects receipts. **It never runs against the original:** each node gets its own copy, and `heimdall-migrate` refuses to write any output inside the original's folder.

### 3.0 Decide every straddler

The split refuses to execute while any boundary straddler is undecided. Record each decision in the plan file:

```powershell
heimdall-migrate decide "C:\Worlds\MyWorld-original" C:\Heimdall\plans\myworld.json --group 122138319496258514 --assign space
heimdall-migrate decide "C:\Worlds\MyWorld-original" C:\Heimdall\plans\myworld.json --group 4471020039 --general
```

- `--assign <sector>` puts the whole group in that sector (any sector in the plan).
- `--general` keeps it in the General Sector.

The decision is stored in the plan as `migration.straddlers["<group key>"]`, so a re-run of `split` shows it. `split` then prints **READY TO EXECUTE** only when the split is balanced and every straddler is decided. Every execution command (`lab-commands`, `lab-check`, `characters`) refuses otherwise, with exit code 2.

### 3.1 Freeze and fingerprint the original

1. Stop the old server for good (no autosave can change the original after the dry run).
2. `heimdall-migrate manifest <original> --out original.manifest.json` records the size and SHA-256 of every file.
3. At the end, `heimdall-migrate verify-manifest <original> original.manifest.json` must report no changed, missing or added file.

### 3.2 Copy the world to each node

Each node gets a full copy of the original folder (all planet and asteroid voxel files, `Sandbox.sbc` with all identities and factions). In each copy:
- the `.sbsB5` cache is deleted, so Keen loads the XML sector file;
- autosave is off until the split is done.

**Free characters** (not seated in a grid) stay only on the node that owns their position. Backup has no character operation, so `heimdall-migrate characters ... --strip` cuts other nodes' characters out of the copy **offline, before its first boot**. It writes each one to `character-<id>.xml` in an archive folder first, reads it back, and only then rewrites the copy (atomic rename). `--restore` puts them back. A pilot seated in a cockpit or cryo pod is part of the grid and moves with it.

### 3.3 Boot 1: census, then archive

On each copy, one boot runs Backup's command list (from `heimdall-migrate lab-commands --stage census` and `--stage capture`):
1. `census` (Physical links). `lab-check --stage census`: the untouched copy has exactly the source save's groups, grid IDs and block counts. `--stage census-agree`: every node's census has the same structure digest for every group.
2. For every group the split gives to **another** node: `capture` into this node's vault, then `verify-archive`. `lab-check --stage capture`: each archive verified, and its structure digest equals the **owning node's census** for that group.

Nothing has been removed yet. Any failed check stops the migration here.

### 3.4 Boot 2: archive-first removal, durable save, recount

1. `remove` each archived foreign group (Backup re-verifies the archive before removing).
2. `save`. `lab-check --stage remove`: every removal done, and SaveEvidence says **durable**: every removed grid is absent from a sector file rewritten after the save began. The driver also checks that each `saved` receipt is after Keen's "Session snapshot save - END" line.
3. **Recount** offline from the saved copy:

   ```powershell
   heimdall-migrate recount "C:\Worlds\MyWorld-original" "<node world folder>" C:\Heimdall\plans\myworld.json --node node-mars --json <out.json>
   ```

   **MATCH** means the copy holds exactly the grids the split gave that node's sectors: none missing (loss), none extra (duplicate), the same block counts. Exit code 2 otherwise.

### 3.5 Boot 3: reload check

A fresh load of the split copy runs `census` again. `lab-check --stage reload`: the loaded world holds exactly this node's share. In the lab run the same boot then goes on to the rollback proof (3.7).

### 3.6 Identities and factions into the registry

Before any node opens to players, seed L1's registry from the original `Sandbox.sbc`:

```powershell
heimdall-migrate seed-registry "C:\Worlds\MyWorld-original" --plan-only
heimdall-migrate seed-registry "C:\Worlds\MyWorld-original" --controller 127.0.0.1:<port> --token-file <operator token>
```

- Each player with a Steam ID: `PUT /v1/identities/{steam}` with the display name.
- Each faction with at least one player: `POST /v1/factions` (founder: the save's founder, else a leader, else the first player), then `PUT /v1/factions/{id}/members/{steam}` for every other player, as `leader` or `member`.
- The request ID is derived from the save's faction ID and session name, so running it again changes nothing (the registry answers 200 instead of 201).
- NPC identities and factions with no player (pirates, economy traders) are not seeded. They stay the same in every copy, because the copies share one lineage.

### 3.7 Open, and keep the way back

Open the nodes to players only after every recount says MATCH and the original's manifest still verifies.

**Rollback** is proven on every node (`lab-check --stage rollback`):
1. `restore` every archive at its original position (`placement: original`), then a durable `save`. Each restore must report `structureMatches`.
2. A fresh boot runs `census`. Its groups (structure digest and block count) must equal the census taken before anything was removed.
3. `characters --restore` puts the cut characters back; grid, group, block and character counts equal the original.

Outside the lab, the original folder is never touched, so the old single server can also be started on it again, and any node's copy can be thrown away and recopied.

### 3.8 Timing

Each boot of the lab's nine-planet world takes about five minutes, almost all of it Keen loading planets; the Backup operations take under a second. Plan about 20 minutes per node for boots 1–3, plus the rollback proof.

### 3.9 Voxel and engine caveats

- **Voxel edits.** Each copy keeps every voxel file, so terrain dug before the migration stays where it is in every copy. After the split, terrain changes on one node do not appear on the others. That is harmless for planet surfaces (only the owning node simulates them), but an asteroid near a sector boundary can differ between nodes.
- **Several planets per server is fine.** The engine runs any number of planets in one world. One planet per server is Heimdall's choice for load, not an engine limit; an owner can put two planets on one node by giving both sectors the same owner. Every copy still loads every planet (gravity and visuals across boundaries stay correct), which costs memory and disk on each node.
- **Entity IDs stay unique** across the cluster after the split, because each grid survives on exactly one node. Later transfers handle collisions separately (L1).
- **Medical rooms and survival kits** respawn only on the node that keeps them. Players choosing a respawn point see only that node's points.
- **NPC economy stations** are grids and split by position. The economy component in `Sandbox.sbc` still lists every station on every node. Whether the engine tolerates the missing ones is unverified: a live test is planned.
- **PCU and block limits** are counted per node after the split, so a player with bases on two planets uses each node's limits separately until L1's identity sync carries limits.
- **Disk.** N nodes means N full copies of the world, including every planet's voxel data.
- **Mods** must be the same on every node. The plan's `migration.mods` lists them from the save.

---

## 4. Create cluster from this world (one step, with Undo)

Section 3 is the method. `heimdall_migrate::cluster` runs it end to end into the servers Heimdall already manages. The desktop's Universe editor calls it from **Create cluster…** after **Import existing world…**, and the CLI exposes the same calls.

```powershell
heimdall-migrate map-owner C:\Heimdall\plans\myworld.json --from node-earthlike --to alpha
heimdall-migrate cluster-preview C:\Heimdall\data "C:\Worlds\MyWorld-copy" C:\Heimdall\plans\myworld.json
heimdall-migrate create-cluster C:\Heimdall\data "C:\Worlds\MyWorld-copy" C:\Heimdall\plans\myworld.json
heimdall-migrate undo-cluster C:\Heimdall\data
```

- **Target.** It reads Heimdall's `data\` folder: `heimdall.json` (the dedicated server and the Controller port), `supervisor.toml` and each server's spec and `SpaceEngineers-Dedicated.cfg` (world folder, Backup vault, ports), and the supervisor's `status.json`.
- **Preview.** `cluster-preview` exits with 2 while anything blocks, and lists each blocker:
  - an unbalanced split, or an undecided or invalid straddler decision;
  - a plan owner that is not a server, or a server that is running;
  - an imported world that is a server's own world;
  - the Controller not answering, or another migration holding `data\migrations\active.lock`.
- **Create** records every step in `data\migrations\<UTC date-time>\journal.json` before moving on:
  1. Manifest of the original.
  2. A private runtime: a copy of `DedicatedServer64`, a `Content` junction, and Heimdall Backup and Shared from the bundle's `plugins\`.
  3. Per server: its world moved to `previous\<server>\` (same volume, a rename), the original copied in, the `.sbsB5` cache deleted, and foreign free characters archived, then cut.
  4. Boots 1–3 of section 3, on each server's own instance folder and ports, with archive IDs `mig-<run>-<server>-<group>`. The archives stay in that server's vault, restorable later from Maintenance → Backups.
  5. After boot 2, the recount of the saved world must MATCH.
  6. Departures (L6-04, for L2-13's rule). Offline, servers stopped, each server's backup root gets `departed.json` (`heimdall.backup.departed/1`). It lists one entry per grid the server's world no longer keeps: `{"to": <the server that keeps it>, "source": "migration", "unixMs": "<ms>", "migration": <run id>}`. Entries already there, such as earlier transfers, are kept. The journal records which ids were added or replaced (`nodes[].departed`) before the file is written. Heimdall Backup then refuses a player-limited restore of any archive whose originals include a departed id (`original-departed`). Without this, a server's old archive of a grid that now lives on another server would pass `original-exists` and spawn a duplicate. An admin or operator may still restore.
  7. Registry seeding.
  8. `data\sector-plan.json` replaced; the previous one is kept.
  9. The original's manifest verified again.

  A failed check stops the run and leaves the journal `failed`. Nothing is deleted.
- **Ready to Start.** The Controller reads the sector map only when it starts. So the last step is: restart Heimdall, then **Start** each server. The supervisor can't run the archive-first boots itself, because it strips `HEIMDALL_*` from its servers. That is why the servers must be stopped during Create.
- **Undo** (servers stopped) has four steps. It is refused while a server runs.
  - It takes this run's entries out of each server's `departed.json` and puts back any earlier entry it replaced. An entry changed since, such as a later transfer of the same grid, is kept and reported. The file is deleted if the run created it and nothing else is left.
  - It moves each split world to `undone\<server>\` and puts the previous world back by rename.
  - It restores the previous sector map.
  - It deletes the factions this run created (`DELETE /v1/factions/{id}?expectedRevision=`). Seeded identities stay: they are the same players.

## Commands reference

| Command | Does | Writes |
|---|---|---|
| `heimdall-migrate inspect <save> [--json out]` | counts and planets; optional full dump | only `--json`, never inside the save |
| `heimdall-migrate propose <save> --out plan.json` | proposed plan, notes, compile check | `plan.json` |
| `heimdall-migrate split <save> <plan> [--json] [--table]` | dry-run table and report; exit 2 if not balanced | the report files |
| `heimdall-migrate recount <original> <copy> <plan> --node <id> [--json]` | post-reload recount; exit 2 on mismatch | the report file |
| `heimdall-migrate decide <save> <plan> --group <key> (--assign <sector> \| --general)` | records a straddler decision | the plan file |
| `heimdall-migrate manifest <folder> --out m.json` / `verify-manifest <folder> m.json` | SHA-256 of every file; later, proof nothing changed | the manifest |
| `heimdall-migrate lab-commands <original> <plan> --node <id> --stage <census\|capture\|remove\|reload\|restore\|final> --out c.json` | Backup command list for one boot; refuses an unready plan | the command file |
| `heimdall-migrate lab-check <original> <plan> --node <id> --stage <census\|census-agree\|capture\|remove\|reload\|rollback> --receipt r.json [...]` | checks one boot's Backup receipt; exit 2 on failure | nothing |
| `heimdall-migrate characters <original> <plan> --node <id> --copy <folder> --archive <dir> (--strip\|--restore)` | cuts (archive first) or restores other nodes' free characters in a copy; refuses the original | the copy and the archive |
| `heimdall-migrate seed-registry <original> (--controller <addr> --token-file <f> \| --plan-only) [--json]` | seeds L1's registry with players and factions; idempotent | the registry |
| `heimdall-migrate map-owner <plan> --from <plan-node> --to <server>` | renames a plan node (sector owners, General, host) to a server | the plan file |
| `heimdall-migrate cluster-preview <data-root> <original> <plan>` | the split per server, with every blocker; exit 2 if not ready | nothing |
| `heimdall-migrate create-cluster <data-root> <original> <plan>` | section 4: the split into Heimdall's servers, journaled | the servers' worlds, their vaults, `data\migrations\`, `data\sector-plan.json`, the registry |
| `heimdall-migrate undo-cluster <data-root> [--id <run>]` | puts every server's previous world, sector map and `departed.json` back | the same |
| `heimdall-migrate cluster-probe <data-root> <server> <commands.json>` | one check boot of a stopped server's world with Backup command-file ops, in a private runtime (`data\migrations\probes\`); prints the receipt. For live checks | whatever the ops do (a restore op can spawn) |
