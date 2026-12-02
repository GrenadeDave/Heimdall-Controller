# Backup and cleanup jobs: Controller routes

Lane L2 · 28 November 2026 · slice F.
Code:
- routes: [`backup.rs`](rust/controller/src/backup.rs)
- store and logic: [`backup_jobs.rs`](rust/controller/src/backup_jobs.rs)
- plugin side: [`JobAgent.cs`](src/Heimdall.Native.Backup/JobAgent.cs) and [`JobOps.cs`](src/Heimdall.Native.Backup/JobOps.cs)
- player-command handlers for L5: [`BackupCommandHandlers.cs`](src/Heimdall.Native.Backup/BackupCommandHandlers.cs)

An operator asks for backup work. The node's Backup plugin claims it over the authenticated bridge (BRIDGE-CHANNEL.md) and runs it on its game thread. Then it reports one result.

Lab command files (`HEIMDALL_BACKUP_COMMANDS`) still work, for lab runs only.

## Rules (all routes)

- **Host/Origin layer:** every route sits inside L1's layer, with the same rules as every other Controller route. Responses are `Cache-Control: no-store`. Error bodies are `{"error": "<code>"}`, sometimes with `field` or `detail`, and never contain internal text.
- **401:** a missing or unknown credential gets 401 with `WWW-Authenticate: Bearer`.
- **403:** the wrong kind of credential gets 403: `operator-required` on operator routes, `node-credential-required` on node routes.
- **Backups expose owner data,** so every read needs a credential too.

## Operator routes (operator credential)

| Method | Path | Body or query | Answer |
|---|---|---|---|
| POST | `/v1/backup/jobs` | a **job request** (below). Optional `Idempotency-Key: <1–128 chars>` header. | `201 {job, replayed:false}`, or `200 {job, replayed:true}` for the same key and same request. A different request under the same key gets `409 idempotency-conflict`. |
| GET | `/v1/backup/jobs` | `?node=&state=&limit=` (limit 1–500, default 100) | `{jobs:[job…], summary:{<node>:{<state>:count}}}`, newest first |
| GET | `/v1/backup/jobs/{jobId}` | | `{job}` |
| POST | `/v1/backup/jobs/{jobId}/cancel` | | `{job}`. Only works while `queued`; otherwise `409 job-not-cancellable`. |
| GET | `/v1/backup/archives` | | Vault listing (L2-02) |
| GET | `/v1/backup/archives/{archiveId}` | | Vault inspection (L2-02) |
| GET | `/v1/backup/index` | exactly one of `owner=`, `subject=`, `schedule=`, `cleanupRun=`; optional `limit` | Index find (L2-05). `cleanupRun=<jobId>` returns `{removals:[{subjectId, archiveId}]}`. |
| GET | `/v1/backup/index/status` | | Background sync status |

### Job requests

These are the kinds. `node` is the enrolled node name. (`terrain` and `refresh` are described in their own documents.)

```json
{ "kind": "capture", "node": "alpha", "entityId": "84844223111426725", "linkType": "Physical" }

{ "kind": "restore", "node": "alpha", "archiveId": "j-…",
  "placement": "original" | "forced" | "near-player" | "near-position",
  "player": "steam:7656…" | "id:1441…",        // near-player
  "position": [x, y, z] }                      // near-position

{ "kind": "cleanup", "node": "alpha", "policy": { …CleanupPolicy (F17)… },
  "mode": "dry-run" | "apply", "maxRemovals": 1–50 }   // default 10

{ "kind": "schedules", "node": "alpha", "file": { "schema": "heimdall.backup.schedules/1",
  "enabled": false, "unattended": false, "schedules": [ … ] } }

{ "kind": "capture-all", "node": "alpha", "trigger": "manual" | "schedule" | "before-restart",
  "scope": "players" | "retention-only", "runId": "<32 hex>",
  "retention": { "keepCount": 1–100, "keepDays": 0–365, "vaultCapGiB": 0–10000 } }   // default 5, 14, 0
```

**`capture-all` (L2-25, 0.2.0; [BACKUP-SCHEDULES.md](docs/BACKUP-SCHEDULES.md) §3 and §5).**
- **Who queues it.** L1's Back up now route and the scheduler loop. Both use `BackupJobStore::queue_capture_all`, which makes the `runId` and copies the server's effective retention settings into the request. The scheduler sends `requestedBy: scheduler`, `trigger: schedule`, and `scope: retention-only` for the daily retention pass.
- **One at a time per server.** While a `capture-all` is `queued` or `claimed` on a node, another one for that node (any trigger or scope) gets **`409 capture-all-running`** with `jobId`. Other kinds are not affected. A finished or cancelled one frees the server.
- **Idempotency.** A repeat with the same `Idempotency-Key` and the same node, trigger and scope answers the first job (`replayed`), with its own `runId` and retention.
- **On the node** (op `capture-all`, no world change and no save):
  - **Groups:** every Physical group that is a player grid (L2-24's owner rule). Holograms are never groups; they are only counted.
  - **Stations (L2-27 fix):** a Physical group holding an economy station is split like a cleanup subject (L2-24b). A player's ship docked to the station is captured on its own (`linkType: Mechanical`), and the station's part is `skipped.notPlayer`. If the station list can't be read, a group with any NPC-owned member is skipped as `notPlayer` and the result has `stationsUnknown: true`.
  - **Skipped:** `notPlayer` (NPC, economy station, unowned), `occupied` (a seated pilot), and `unchanged` (the structure digest equals the group's newest verified whole-server archive).
  - **Archives:** every other group is captured as `a-<runId>-<n>`, with `captureReason: "capture-all"`, `trigger` and `runId` in the manifest, one group per slice.
  - **Failures:** a group that fails is counted in `failed` and the run goes on.
  - **A retried job** (its lease ran out) finds its own run's archives by `runId`, doesn't capture those subjects again, and numbers new archives after every folder the run left.
  - **Then retention**, every run, for whole-server archives only (below).
  - **`retention-only`** skips the captures and runs only retention.
- **Outcome:** `captured-all` or `retention-done`. The job fails only when nothing could run (`capture-all-vault-unavailable`, an invalid `runId` or retention).
- **Result:** `result.captureAll` = `{runId, trigger, scope, groups, captured, alreadyInRun, skipped:{occupied, unchanged, hologram, notPlayer}, failed, failures:[…≤50], archives:[…≤500], pruned, vaultBytes, capBlocked, retention:{…}, captureGameThreadMs, wallMs}`. The `capture-all` op row also has `maxFrameMs`, the worst frame of the run.
- **Retention** (`RetentionPlanner.PlanWholeServer`), per grid, newest first:
  - **Per grid** means per grid entity id (the manifest's source ids), not per group (L2-28). An archive's rank is its best rank over its grids, so docking and undocking can't pin an archive of every combination.
  - **Times** are clamped to now. This run's archives rank first, and the same pass never deletes them (`current-run`).
  - It never deletes the newest verified archive, an unverified one, or one with any restore journal. It also never deletes one a queued or claimed restore waits for: the claim's `pinnedArchives` (`restore-queued`). Nor one whose grid is in `departed.json`: moved to another server, or removed by its owner.
  - Otherwise it deletes from rank `keepCount` on, and anything older than `keepDays` (0 = no age limit).
  - **What it deletes:** only the folder it scanned, and only when that folder's manifest names it (`archiveId`), with a safe id.
  - **Then the vault cap** (0 = none): while the whole vault is larger than `vaultCapGiB`, it deletes the oldest of what is still kept. When only protected archives remain, `capBlocked` is true.
  - Every deletion is logged to `capture-all/retired.jsonl` first. The index marks it retired on its next sync.
  - Manual, cleanup, Fix ship and `schedules.json` archives are never considered.
- **Store helpers for the routes:** `capture_all_running(node)` and `capture_all_last(node)`, the newest `succeeded` or `failed` one.
- **Upgrade:** a store made before L2-25 gets the new kind by the same copy-and-rename as `terrain` and `refresh`, with every row and idempotency key kept.

**What gets refused:**
- An apply whose policy isn't `archiveBeforeRemoval: true` is refused with **`400 archive-first-required`**. A dry run doesn't need archive-first.
- Other invalid fields get `400 job-invalid` with `field` set: node, entityId, linkType, archiveId, placement, player, position, mode, maxRemovals, or file schema and IDs.
- Only `grid-groups` policies are accepted for cleanup.

**Archive and request IDs** come from the job ID: a capture writes `j-<job hex>`, and a restore uses request `r-<job hex>`. A job that runs again after its lease ran out finds its own archive or journal and doesn't repeat the work.

### The job view

```json
{ "jobId": "job-<32 hex>", "node": "alpha", "kind": "cleanup", "request": { … },
  "requestedBy": "operator" | "player:<steam>" | "unattended",
  "state": "queued" | "claimed" | "succeeded" | "failed" | "cancelled",
  "attempts": 1, "createdUnixMs": …, "claimedUnixMs": …, "leaseUntilUnixMs": …,
  "planSubjects": ["group-…"], "finishedUnixMs": …, "outcome": "cleaned",
  "result": { "schema": "heimdall.backup.job-result/1", "jobId": "…", "kind": "cleanup",
              "archives": ["cl-job-…-1"], "removed": [{"subjectId": "group-…", "archiveId": "…"}],
              "ops": [ { "op": "observe" | "plan" | "cleanup" | "capture" | "restore" | "save" | …,
                         "outcome": "…", "reason": "…", "durability": "durable", "maxFrameMs": 123.4, … } ] } }
```

**Outcomes:**
- `captured`, `restored`, `previewed` (dry run), `cleaned` (apply), `installed` (schedules), `captured-all` and `retention-done` (capture-all)
- `<op>-<reason>` on failure, for example `restore-placement-occupied` or `save-save-not-durable`
- `lease-expired` after 3 attempts
- `plugin-error`

**States:**
- `queued → claimed → succeeded | failed`
- `queued → cancelled`
- A claim has a 10-minute lease. When it runs out, the job goes back to `queued`, at most 3 attempts in total.

## Node routes (the plugin's bridge credential)

| Method | Path | Body | Answer |
|---|---|---|---|
| POST | `/v1/backup/node/claim` | `{claimKey?}` | `{job}` (the oldest queued job **for this node**, now leased to this session) or `{job:null}`. A repeated `claimKey` answers the job that key already leased (see below). |
| POST | `/v1/backup/node/jobs/{jobId}/plan` | `{pass: 1\|2, observation: <heimdall.cleanup.observation>}` (up to 16 MiB) | `{plan}`: a `heimdall.backup.cleanup-plan/1` for the plugin's `cleanup` op |
| POST | `/v1/backup/node/jobs/{jobId}/result` | `{succeeded, outcome, result}` | `{job, replayed}`. An identical repeat is accepted as a replay. |
| GET | `/v1/backup/node/players/{steamId}/archives` | | `{steamId, archives}`: verified, not retired, at most 20 (for `!backup list`) |
| POST | `/v1/backup/node/player-restore` | `{commandRequestId, archiveId, forSteamId?}` | `201 {job}` (a near-player restore), or `200` on replay |

### Claim keys (L2-15)

A claim whose reply is lost (a 504, or the node's 15 s timeout) may still have committed. Without a key, the node's retry leased a **second** job and the first sat stranded for its 10-minute lease, and could end up `failed` after 3 attempts.

- The plugin sends `claimKey` (32 hex characters; 1 to 64 letters, digits or `-` are accepted). It keeps the same key across every retry of one claim, including the next poll after an uncertain outcome, and makes a new one only after a definite answer.
- The Controller keeps, per node session, the last key and the job it leased. A claim with that key answers the same job while it is still leased to that session and its lease has not run out. It is not another attempt. Otherwise (finished, cancelled, re-queued, or no job was queued) the claim runs as usual.
- The record is taken before the store is opened, so a retry that arrives while the first attempt still waits on the database queues behind it and then sees its record.
- It is kept in memory only. No schema change. A Controller restart ends every node session, and a new session never sends an old key.
- A claim with no body or `{}` (older plugins) works as before. A bad key gets `400 job-invalid` with `field: claimKey`.
- Tests only: `HEIMDALL_BACKUP_STORE_LIMIT_MS` (100 to 120000) gives the job routes a deadline, after which they answer `504 store-timeout` while the work goes on. It is unset in production (no deadline).

### How cleanup runs

The F17 evaluator and its archive gate decide what gets removed. The plugin never decides.

1. **Plugin:** `observe` (Physical groups, fingerprint-v1 manifests, vault archives), then `plan` with **pass 1**. The Controller runs the policy's preview:
   - It defers subjects already claimed by another active F20 run or another claimed job.
   - It picks otherwise-eligible subjects, up to `maxRemovals`: those **held for `archive-required`**, and those already `archive-before-removal` (an older matching archive exists; a fresh one is still captured).
   - It records them as this job's `planSubjects`. For an unattended job, they also become F20 subject claims.
2. **Dry run:** the plugin re-validates each subject and writes the report. Nothing else happens.
3. **Apply:** the plugin re-validates, then captures and verifies one archive per subject. Then it runs `observe` and `plan` again with **pass 2**. The Controller releases only this job's own subjects that the evaluator now reports as `archive-before-removal` with a matching, verified archive. The plugin removes them (re-checking the archive bytes, members, structure, occupancy, online owner and faction, and players in range) and saves. The save counts only on durable save evidence.
4. **Result:** the plugin reports the result. The Controller releases the claims, closes the F20 run if there is one, and re-syncs the index. `GET /v1/backup/index?cleanupRun=<jobId>` then links each removal to its archive.

**Player grids only, and economy stations (L2-24, the owner's rules).**
- **Only player grids are backed up.** A member's owner kind (`RestoreGuard.OwnerKind`, L9-10) is `player` when one of its big owners has a Steam account **or any block was built by a player** (`source: engine.BuiltBy`; this covers armor-only ships with no owner, and a player's ship that an NPC grid was merged into); `npc` only when **every** big owner is a Keen NPC identity (`IdentityIsNpc`); `unowned` with no owner and no player builder; and `unknown` otherwise (for example an owner whose identity Keen removed, or any error), which is archived like a player's. A group with no `player` (or `faction`/`unknown`) member is not a player grid. The evaluator gives it `remove` with the reasons `matched-policy` and `not-a-player-grid`: it still has to match the policy and pass every protection, but it is **never archived**. Pass 1 plans it (the plugin's archive step reports it `not-archived`); pass 2 releases it without an archive, and the plugin removes it directly, after re-checking that no member has gained a player owner (`became-a-player-grid`). A `grid-backup` job excludes it (`not-a-player-grid`). Mixed ownership counts as a player grid, so it is archived first.
- **Economy trade stations are never touched.** The plugin flags each member that is an NPC faction's station (the faction's `Stations` list, `StationEntityId`) with `economyStation: true`. The evaluator **always holds** a group with a flagged member, with reason `economy-station`, whatever the policy says (including `Any` and `AnyOwned`). The plugin checks the station list again right before acting and skips a station (`economy-station`). If the station list can't be read, every NPC-owned member is reported as a station and the cleanup op skips everything (`economy-stations-unknown`): fail closed.
- `capture-all` (whole-server backups) captures only player grids too and counts the rest as `skipped.notPlayer`.
- **The policy's own exemptions (L2-26, [BACKUP-SCHEDULES.md](docs/BACKUP-SCHEDULES.md) §7).**
  - `filters.exemptFactions` (NPC faction tags) and `filters.exemptGridNames` (`*`/`?` patterns) hold an **NPC-owned** grid's subject, as `exempt-faction` or `exempt-grid-name`, right after the station rule. That is never a removal and never a backup.
  - **A player's grid never counts (L2-28):** players choose names and can join a player faction with any tag.
  - **Splitting:** the node splits subjects at exempt NPC grids, as at stations, so a ship docked or landed on one is judged on its own.
  - The observation gives each member `factionTags` (NPC factions only) and `name`. With a list in force, an NPC member without the field holds its subject (`exemption-unknown`).
  - A tag held by a player faction on that world is ignored, and listed in `exemptTagsIgnored`.
  - The plan carries both lists, and the cleanup op checks them again on the live group right before acting.
  - A bad list is `400 cleanup-policy-invalid` with `field`. That includes a pattern with no literal character (`*`, `?*`, `??`) and an entry with leading or trailing spaces.
- **A `capture-all` posted through `POST /v1/backup/jobs` (L2-28):** it is queued like Back up now. The Controller makes the `runId` and copies the server's effective retention settings; the body's `runId` and `retention` are ignored.
- Scheduled captures (`schedules.json`) capture only groups whose majority owner is a player, so a faction schedule naming an NPC faction captures nothing (`skippedNotPlayer`). One-grid captures by an operator stay explicit: they capture what the operator names.

## Unattended scheduled cleanup (off by default)

**Turn it on** with Controller environment variables:

| Variable | Meaning |
|---|---|
| `HEIMDALL_BACKUP_UNATTENDED_CLEANUP=1` | The explicit switch. Anything else means off. |
| `HEIMDALL_BACKUP_UNATTENDED_NODE=<node>` | The one node that runs the plans |
| `HEIMDALL_BACKUP_UNATTENDED_MAX_REMOVALS` | The cap per run. Default 5, at most 50. |
| `HEIMDALL_BACKUP_UNATTENDED_SECONDS` | How often the tick runs. Default 30, at least 5. |

The plans themselves are F20 cleanup job definitions, imported with `--cleanup-jobs <file>`.

**How a tick works:**
- Each tick claims every due F20 slot. A slot is unique per (job, slot), and a job can have only one active run, so **two nodes or two Controllers never run one plan**.
- Each claimed slot becomes one `apply` job, `requestedBy: "unattended"`, with idempotency key `f20-run-<runId>`.
- A policy that isn't archive-first, or isn't `grid-groups`, **fails its run** instead of creating a job.

## Player commands (handlers by L2, framework by L5)

| Chat | Catalogue name | Default rank | Effect |
|---|---|---|---|
| `!backup list` | `backup.list` | player | Your newest verified archives (at most 20). Moderator and above may name another player. |
| `!backup restore <archiveId>` | `backup.restore` | player | Below admin: your own archive only (owner = `steam:<you>`), restored near you. |
| `!backup restore <archiveId> [here]` | `backup.restore` | admin | Any archive: at its original position, or near you with `here`. |
| `!grids delete …` (L5) | archiver | L5's rank | L5 asks the Backup plugin to archive the exact group first; it deletes only on `verified`. |

L5 accepted this split: both names default to player, and **the handler enforces own/any from the `rank` field** (owner 3, admin 2, moderator 1, otherwise 0).

**Contract (L5's, accepted by L2).** The Backup plugin registers BCL-typed delegates in AppDomain data slots in `Init`, and removes them in `Dispose`:

| Slot | Request | Callback |
|---|---|---|
| `heimdall.commands.handler.v1:backup.list` | `heimdall.commands.request.v1`: requestId, command, actor, actorSteamId, actorIdentityId, rank, arguments, target | `{ok, reply (≤2000), detail (≤500)}` |
| `heimdall.commands.handler.v1:backup.restore` | as above | as above |
| `heimdall.commands.archiver.v1` | requestId, actor, reason `grids-delete`, linkType `Physical`, rootEntityId (long), gridEntityIds (long[]) | `{verified, archiveId, archivedEntityIds (long[]), detail}` |

Each slot holds an `Action<IDictionary<string,object>, Action<IDictionary<string,object>>>`. Commands calls it on the game thread **after** it has authorized and audited the command.

**Handler rules:**
- Never block the tick. The work moves to a worker; measured handler return time is at most 1.4 ms.
- Call back exactly once, within 300 s.
- `detail` codes: `usage`, `request-id`, `no-subject`, `rank`, `archive-missing`, `not-your-grid`, `no-position`, `count=<n>`, or the restore outcome.

**Restore path:** the delegate runs in-process after Commands has authorized and audited the command. So the plugin reads its own vault, checks ownership from the manifest, and queues a local restore job (`job-<requestId>`). The callback fires when the restore and its durable save finish. For an out-of-process caller, the Controller also offers `POST /v1/backup/node/player-restore`. That route re-reads L5's `command_audit` row (allowed, same node, `backup.restore`, archive owner) before it queues a near-player restore job on that node.

**Archiver:** captures archive `a-<requestId>`. It reports `verified` only when the manifest is verified **and** its member set equals `gridEntityIds`. Otherwise it reports `detail: group-differs-from-request`, and L5 does not delete.

## SDK events (slice H)

The Backup plugin publishes two events through the host's `heimdall.sdk.v1.publish` slot (PLUGIN-ECOSYSTEM.md §4.3; source `heimdall.native.backup`, schema `heimdall.sdk.event.v1`). It holds no reference to the SDK or to Commands. When the slot is absent (Commands not loaded), the event is skipped. A publish never blocks and never throws.

| Kind | When | Fields |
|---|---|---|
| `backup.archived` | every **verified** capture, whatever started it | `archiveId`; `reason` (`operator-job`, `schedule`, `cleanup`, `grids-delete`, or `capture` for lab commands); `entityIds` (`long[]`, the archived group's source entity ids) |
| `cleanup.run` | every finished cleanup job: an operator dry run or apply, and every unattended F20 slot (which runs as an apply job) | `jobId`; `removed` and `archived` (counts); `mode` (`dry-run` or `apply`); `outcome` (the job outcome, for example `previewed` or `cleaned`) |

Each job result records the publish result: `result.sdkEvent` for `cleanup.run`, and `result.ops[].event` on capture rows. The value is `published`, `no-host` or `failed:<Type>`.

Offline proof: `verification/Test-BackupSdkEvents.ps1`, which compiles Backup's `SdkEvents.cs` with Commands' real `SdkHost` and the SDK's `HeimdallEvents`, then checks publish, deliver and subscribe.
