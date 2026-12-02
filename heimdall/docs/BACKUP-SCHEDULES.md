# Backup schedules and triggers (0.2.0 contract)

**Status:** contract for 0.2.0. The owner approved it on 30 November 2026. All 0.2 code stays on lane branches until the coordinator has named the 0.1.1 commit.

**Built so far:**
- L1-18: the settings routes and the scheduler loop (§1, §6).
- L2-25: the `capture-all` job kind, the op and retention (§3, §5). [BACKUP-JOBS.md](../BACKUP-JOBS.md) has the details.
- L2-26: the cleanup exemptions' backend (§7): validation, the evaluator, the observation fields and the plugin's revalidation. L3's editor is still to come.

## What it is for

The owner's request: "Backups should be an option for server owners to start whenever they want: right before a restart, at an intermittent cleanup/save, or on a schedule they set."

The owner gets one **Backups** tab in the desktop app's **Settings** page, with the same server picker as the Player panel tab (**All servers** or one server). It offers:
- **Back up now:** the whole server, at once.
- **On a schedule:** every N hours, or daily at set times (UTC, like scheduled restarts).
- **Before a scheduled restart.**
- **With cleanup:** cleanup always archives first; this makes the owner's choice visible and switchable per server.
- **How long to keep backups:** keep N per grid, D days, and a cap on the vault's size.

**What stays the same:**
- One-grid capture, restore and every restore rule (L2-10 to L2-22).
- Manual archives, cleanup archives and Fix ship archives are never pruned by these settings.

## 1. Settings: `GET` and `PUT /v1/backup/settings[?node=<node>]` (L1)

**Storage and precedence.** The settings are stored like the panel settings (`panel_settings.rs`): one cluster row (`backup`) and one optional row per server (`backup:<node>`). Precedence is **the server's own row, then the cluster row, then the defaults**. `GET` answers with the effective settings and where they came from.

**Access.** Operator only, `Cache-Control: no-store`, the same refusals as the other settings routes.

```json
{
  "schema": "heimdall.backup-settings.v1",
  "revision": 3,
  "source": "node | cluster | default",
  "settings": {
    "schedule": { "mode": "off | every | daily", "everyHours": 6, "dailyUtc": ["04:00"] },
    "beforeRestart": false,
    "withCleanup": true,
    "scope": "players",
    "keepCount": 5,
    "keepDays": 14,
    "vaultCapGiB": 0
  }
}
```

| Field | Values | Default | Meaning |
|---|---|---|---|
| `schedule.mode` | `off`, `every`, `daily` | `off` | when scheduled backups run |
| `schedule.everyHours` | 1 to 168, whole hours | 6 | for `every`. A run starts at the first scheduler tick after the interval passed since the last run started. It is **not** aligned to the epoch. |
| `schedule.dailyUtc` | 1 to 8 times, `HH:MM`, 24-hour, UTC, no duplicates | `["04:00"]` | for `daily`. The same form as the host's `daily_utc` restarts. |
| `beforeRestart` | bool | `false` | take a whole-server backup before each **scheduled** restart of that server (§4). Not before a crash restart, a manual restart or an update roll. |
| `withCleanup` | bool | `true` | cleanup jobs for that server archive what they remove. `false` is **refused** for `apply` (archive-first stays enforced, as today). It is shown in the tab so the owner sees it. |
| `scope` | `players` | `players` | what a whole-server backup captures: every **player** grid group on the server, except occupied ones (§3). `players` is the default and the only value (the owner's rule, L2-24); any other value answers `400 backup-settings-invalid`. A per-owner scope is left for later. |
| `keepCount` | 1 to 100 | 5 | whole-server archives kept **per grid** |
| `keepDays` | 0 to 365 (0 = no age limit) | 14 | whole-server archives older than this are pruned |
| `vaultCapGiB` | 0 to 10000 (0 = no cap) | 0 | when the server's vault is larger, the **oldest whole-server archives** are pruned first, down to the cap, keeping the rules in §5 |

**`PUT` body.** It takes `{revision, settings}`, with `revision` being what the editor read; a stale revision answers `409 revision-conflict`. A body equal to the stored settings is a no-op answering `unchanged: true`, as for block refresh (L2-17).
- **Errors:** unknown fields, or a value out of range, answer `400 backup-settings-invalid` with `field`.
- **Clearing an override:** `PUT ?node=<node>` with `{"revision": n, "settings": null}` removes the server's override.
- **Effect:** a save takes effect on the scheduler's next tick. No server restart is needed.

**Revisions (agreed by L1 and L3).** There is one revision per stored row; the cluster row (`backup`) and each server's row (`backup:<node>`) count separately.
- `GET ?node=X` answers the revision of X's **own** row (0 if X has none), and `PUT ?node=X` checks that one. `GET` and `PUT` with no `node` use the cluster row.
- Clearing with `settings: null` moves that row's revision on.
- A body equal to the stored one answers `unchanged: true`, whatever revision was sent.
- `409 revision-conflict` carries `current` and `revision` (the same number: the row's current revision).

## 2. Back up now: `POST /v1/backup/capture-all?node=<node>` (L1 route, L2 job)

**Queueing.** Operator only. The `POST` takes **no body**. It queues one `capture-all` job for that server (§3) and answers `201 {"job": …}`. With `Idempotency-Key` it is replayed like other jobs. One `capture-all` per server at a time: while one is queued or running, the call answers `409 capture-all-running` with that `jobId`.
- **No node:** `POST /v1/backup/capture-all` without `node` queues one job per server, in parallel, and answers `{"jobs": […]}`.

**Status.** `GET /v1/backup/capture-all?node=<node>` answers the server's last and current run:

```json
{ "node": "alpha", "running": null, "capBlocked": false,
  "last": { "jobId": "job-…", "trigger": "manual | schedule | before-restart", "scope": "players | retention-only", "state": "succeeded",
            "startedUnixMs": 0, "finishedUnixMs": 0, "groups": 12, "captured": 11,
            "skipped": { "occupied": 1, "unchanged": 0, "hologram": 0, "notPlayer": 4 }, "failed": 0,
            "pruned": 3, "vaultBytes": 123456789 },
  "next": { "trigger": "schedule", "atUnixMs": 0 } }
```

**`scope`**: `running` (when set) and `last` both carry the job request's `scope` (`players` or `retention-only`), so the app can tell the daily retention pass from a backup run.

**`capBlocked`** (top level, next to `node`, `running`, `last` and `next`) is the vault's current state, set by retention (§5): true when the vault is over `vaultCapGiB` and what is left is protected. The app reads it there.

**Jobs list.** The job is also in `GET /v1/backup/jobs`, as kind `capture-all`.

## 3. The `capture-all` job kind and op (L2)

**Job.** `JobRequest::CaptureAll { node, trigger: "manual" | "schedule" | "before-restart", scope: "players" | "retention-only", runId, retention }`. The Controller validates it like the other kinds.
- `runId` is 32 hex characters, and the Controller makes it.
- `retention` is `{keepCount, keepDays, vaultCapGiB}` from the server's effective settings when the job is queued (`BackupJobStore::queue_capture_all`), so the node never reads the settings itself.

**The plugin op `capture-all`** runs on the game thread in slices, the same per-frame budget as scheduled captures (ScheduleOps):
- **Groups:** every **Physical** grid group on the server, from `Groups()`, that is a **player grid**: its majority owner has a Steam account (the test scheduled captures use since L2-24). Holograms are never included (L6-08, L2-21).
- **Not player grids:** NPC grids, economy trade stations and unowned grids are never captured; they are counted in `skipped.notPlayer`.
- **Skipped:** a group with a seated pilot (`skipped.occupied`). A group whose structure digest equals its newest whole-server archive (`skipped.unchanged`, so an idle server doesn't fill the vault).
- **Archive ids:** `a-<runId>-<n>`. Manifests carry `captureReason: "capture-all"`, `trigger` and `runId`.
- **Failures:** a group that fails to capture is counted (`failed`) and the run goes on. The job ends `succeeded` when every group is captured, skipped or failed-and-counted; `failed` only when nothing could run.
- **Order:** the run finishes with **retention** (§5) for that server, then the index sync.
- **Cost:** it is reported like other captures (game-thread milliseconds, the worst frame).

`BACKUP-JOBS.md` gets the new kind.

## 4. Before a scheduled restart: supervisor → Controller (L4 calls, L1 answers)

**When.** When a server's **scheduled** restart reaches its last countdown step before saving (`step_schedule`, before `drain_players`), and that server's effective `beforeRestart` is true, the supervisor calls:

```
POST /v1/backup/capture-all?node=<node>&trigger=before-restart&wait=<seconds>
Authorization: the supervisor's operator token
```

- **The wait.** The Controller queues the job, as in §2, and waits up to `wait` seconds for it to finish. The supervisor sends **`wait` = the remaining countdown, at most 300**. The Controller answers `200 {"job":…, "state":"succeeded|failed|running"}` when the job ends or the wait runs out.
- **Never blocks a restart:** the supervisor uses a client timeout of `wait + 10` s. A timeout, an error, a refusal (`409 capture-all-running`), a Controller that is down, or `beforeRestart` false all mean the restart goes on **as scheduled**. The supervisor logs one line, `restart-backup outcome=<succeeded|failed|timeout|skipped|error> job=<id>`, and the server's status gets the outcome.
- **No duplicate world save:** the backup only reads live grids, and the restart's own verified save follows as today.
- **Off by default.** It only works when the plugin is loaded (`backup` in that server's `plugins`). Without it, the call answers `409 backup-plugin-absent` and the restart goes on.

## 5. Retention (L2)

**When it runs.** At the end of every `capture-all` run and once a day per server, for **whole-server archives only** (`captureReason: "capture-all"`).
- **Per grid:** keep at most `keepCount`, and none older than `keepDays`. **Never delete the newest verified archive of a grid**, never one being restored, and never an unverified one. These are the same rules as `RetentionPlanner` today.
  - **"Grid" means each grid's entity id (L2-28, L9-13 #10)**, not the grid group. An archive counts as "newest" only while it is the newest archive of at least one of its grids. Otherwise docking and undocking (a new group each time) would pin one archive per combination for good.
  - **Clock (L2-28, L9-13 #9):** a manifest time later than now counts as now. The current run's archives rank first and are never deleted by that run's own pass.
  - **A queued restore (L2-28, L9-13 #13):** a claimed `capture-all` carries `pinnedArchives`, the archives of every restore still queued or claimed. Those are kept (`restore-queued`).
  - **What is deleted (L2-28, L9-13 #12):** only the folder that was scanned, and only when its manifest's `archiveId` names that folder.
- **Vault cap:** if the server's vault is larger than `vaultCapGiB`, delete the oldest whole-server archives first, until it is under the cap. The per-grid newest archive is still kept. If the cap can't be met because what remains is protected, the status says `capBlocked: true` and nothing protected is deleted.
- **Never pruned:** manual one-grid archives, cleanup archives, Fix ship archives, archives that are the source of a restore journal, and archives of departed or player-removed grids (L2-13 to L2-22). Staff still need those.
- **Older schedules:** schedules from `schedules.json` (0.1) keep their own `keepCount`/`keepAgeMs`. The two never prune each other's archives.

## 6. The scheduler loop (L1)

- **The loop.** One loop in the Controller, ticking every 30 s. For each server whose effective `schedule.mode` isn't `off`, it queues a `capture-all` with `trigger: schedule` when it is due (§1).
- **Where it keeps state.** The last scheduled start per server is in the Controller's database, so a Controller restart doesn't run a missed slot twice. After downtime it runs **once**, then follows the schedule.
- **Busy servers.** A server that is down or stopped is skipped and retried at the next tick. Each skip is logged once per slot.
- **Daily retention.** The same loop queues the daily retention pass (§5), as a `capture-all` job with `scope: "retention-only"` (L2's choice): the same job kind, queue, one-at-a-time rule and status, with no captures. `trigger` is `"schedule"`; the status's `last.captured` is 0 and `last.pruned` counts what it removed.

## 7. Cleanup exemptions

**Status:** 0.2.0. The backend is built (L2-26, tightened by L2-28 after L9-13); L3's editor is still to come. Nothing here is in 0.1.1. Economy trade stations are already always held (L2-24); this lets an owner exempt more **NPC** grids.

**Only NPC grids can be exempt (L2-28, L9-13 #7 and #8).** Players choose their own grids' names and can make or join a player faction with any tag. So:
- a name or faction match counts only on a member whose owner is an NPC identity (`owner.kind: npc`);
- a faction tag counts only for an NPC faction (the plugin reports NPC factions' tags only).

A player's grid never shields anything, whatever its name or tag. The owner's intent was always NPC factions and NPC grid names.

**Where.** Two new optional fields in a cleanup policy's `filters` (the F17 policy), so each policy carries its own list:

```json
"filters": {
  "exemptFactions": ["SPRT"],
  "exemptGridNames": ["Trade Hub*", "*Outpost*"]
}
```

| Field | Values | Default | Meaning |
|---|---|---|---|
| `exemptFactions` | 0 to 100 NPC faction tags, 1 to 8 characters each, compared case-insensitively | `[]` | an **NPC-owned** member whose big owner belongs to one of these **NPC** factions is held, reason `exempt-faction` (member and tag in the detail). A tag that a player faction holds on this world is ignored: the observe and cleanup results list it in `exemptTagsIgnored`, and the observation's `unverified` says so. |
| `exemptGridNames` | 0 to 100 patterns, 1 to 64 characters each | `[]` | an **NPC-owned** member whose grid name (`DisplayName`) matches one pattern is held, reason `exempt-grid-name` (member and pattern in the detail). `*` matches any run of characters and `?` one character; nothing else is special. Matching is case-insensitive and on the whole name. |

**Rules.**
- An exemption **holds** its subject, before every other check. It is never a removal and never a backup.
- **Only the exempt grid's part (L2-28):** the node splits cleanup subjects at exempt NPC grids, as at stations (L2-24b). The cleanup job passes both lists to `observe`. Only the exempt grid's mechanical part (its rotors, pistons and hinges) is one subject and held. A ship docked or landed on it is its own subject, judged on its own.
- **Observation:** the plugin adds `factionTags` (the big owners' **NPC** faction tags) and `name` to each member. With a list in force, an NPC-owned member without the field holds its subject (`exemption-unknown`): when in doubt, do nothing. A player's member without the field changes nothing.
- **Validation:** an empty pattern, a duplicate, or a value out of range answers `400 cleanup-policy-invalid` with `field`. So does a pattern with no literal character, such as `*`, `?*` or `??`, which matches every name or names only by length. So does an entry with leading or trailing spaces (L2-28, L9-13 #14).
  - `field` is `filters.exemptFactions` or `filters.exemptGridNames`.
  - Duplicates are compared case-insensitively. A blank entry or one with a control character is refused too.
  - Where: `POST /v1/backup/jobs` (a `cleanup` job). The preview route `GET /v1/cleanup/preview` keeps its existing `422 cleanup-policy-invalid`, now with `field`. An unattended cleanup job set with a bad list is refused whole, like any invalid set.
  - A policy without the fields is unchanged, and empty lists aren't written back.
- **Revalidation:** the plugin checks both lists again right before acting and skips a match (`exempt-faction`, `exempt-grid-name`), since a grid can be renamed or change hands between the plan and the action.
  - The plan carries the policy's two lists (`exemptFactions`, `exemptGridNames`).
  - A live member whose name or faction can't be read is skipped as `exemption-unknown`.
  - The report entry has `exemption: {member, detail}`.
- **Order:** an economy station is still checked first (`economy-station`). Then the exemptions, before overlapping runs, transfers, seats and every filter. Within the exemptions, a match in any NPC member comes before a missing field in another.
- **Not done:** no audit line is written when a policy's lists change (L9-13 #14). Policies are files the operator edits, and L3's editor will save through a route that can audit them.
- **The editor (L3):** two list fields on the policy editor, with the wildcard rule in plain words, and the preview showing which groups each entry holds.

## 8. Who builds what

| Lane | Builds | Done when |
|---|---|---|
| **L2** | cleanup exemptions in the evaluator, observation and revalidation (§7); `capture-all` op and job kind; retention for whole-server archives (count, days, vault cap); `skipped` counters; `BACKUP-JOBS.md` | offline tests (scope, skips, retention rules and protected archives); live: Back up now on two servers, a run with an occupied grid and a hologram, retention pruning, the cap |
| **L1** | `GET/PUT /v1/backup/settings` (precedence, revision, unchanged, validation); `POST/GET /v1/backup/capture-all` (one at a time per server, wait, status); the scheduler loop with persisted last-run | route tests against the real binary; scheduler tests with a fake clock |
| **L4** | the pre-restart call in `step_schedule` (wait, timeout, never blocks, log line, status field) | tests: success, timeout, Controller down and plugin absent all restart on time; one live scheduled restart with `beforeRestart` |
| **L3** | the policy editor's exemption lists (§7); Settings → **Backups** tab: server picker, schedule (off / every N hours / daily times), before restart, with cleanup (shown, and locked on for apply), keep count, keep days, vault cap, **Back up now** with the last run's status and the next run's time | the app's settings round trip and the tab's states (running, failed, cap blocked) |

**Docs:** the operator manual §4 ("Backups") and the owner-switch table get the tab's settings, with their defaults, in plain words. That is owned by L2, with L3's wording for the tab.
