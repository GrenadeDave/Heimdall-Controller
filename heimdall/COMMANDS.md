# Admin commands and permission ranks

28 November 2026 · Lane L5 · Status: **slice B.** The full Essentials command set is implemented. What is proven live, offline or only planned is in `reports/L5-01.md` (slice A) and `reports/L5-02.md` (slice B).

Heimdall's chat commands and ranks.The plugin is a net48 assembly loaded with Keen's `-plugin` flag. It talks only to the Rust Controller, over the authenticated bridge channel (BRIDGE-CHANNEL.md).

| Piece | Where |
|---|---|
| Rank model, catalogue, decision | `heimdall/rust/controller/src/commands.rs` |
| Store (schema v7 tables) | `heimdall/rust/controller/src/commands_store.rs` |
| Routes | `heimdall/rust/controller/src/commands_http.rs` |
| Plugin | `heimdall/src/Heimdall.Native.Commands` |
| Offline tests | `controller` unit tests, `controller/tests/commands_routes.rs`, `verification/Test-Commands.ps1` |
| Live proof | `verification/Test-CommandsLive.ps1` |

## 1. How a command flows

```
chat "!kick Bob spam"
  │  (game thread)  parse → shape check → cooldown → resolve "Bob" to a Steam ID
  ▼
bounded queue ──▶ worker thread "heimdall-commands-io"
                    POST /v1/commands/authorize   (node credential)
                    ◀── {allowed, reason, rank, commands}   ← audit row written here
  ◀── bounded queue
  │  (game thread)  allowed → execute; reply privately
  ▼
worker: POST /v1/commands/outcome {succeeded|failed, detail}   ← audit row completed
```

- **The game tick does no I/O.** Every Controller call, report write and save-evidence read runs on the worker thread. The tick only parses, looks names up in memory, executes engine calls and exchanges messages through queues of 64 entries. A full queue is answered with "busy", never by waiting.
- **The plugin fails closed.** The command does not run if:
  - there is no bridge file (`bridge-unavailable`)
  - the Controller refuses the request (`controller-<code>`)
  - no answer arrives after 3 tries (`controller-unreachable`)

  Retries send the same bytes with the same `requestId`, so a lost reply replays the recorded decision.
- **A refusal never crashes the tick.** Each step (accept, execute, reply) runs inside its own guard. An exception becomes a `step-error` report line, and the loop goes on.

### Two chat paths into the plugin

Both paths were found from the IL of engine build 26815074 (`Sandbox.Game.dll`, `VRage.Dedicated.dll`).

| Path | Entry point | Hidden from global chat by | Actor |
|---|---|---|---|
| Keen Remote API chat (`POST /vrageremote/v1/session/chat`) | `MyChatController.SendChatMessage` runs `MySession.ChatSystem.CommandSystem.CanHandle(msg)` and `Handle(msg)` on the game thread **before** it broadcasts. When neither matches a registered command, `MyChatCommandSystem` raises its public `OnUnhandledCommand(command, body, list)` event. | The plugin adds an `IMyChatCommand` for `!` words. `CanHandle` is then true, and Keen handles the message instead of broadcasting it. | `console` |
| Player chat | `MyMultiplayerBase.OnChatMessageReceived_Server(ChatMsg)`. It broadcasts and **never** consults the command system. | A Harmony prefix returns `false` for `!` messages. It is installed only when `HEIMDALL_COMMANDS_ENGINE` equals the SHA-256 of the loaded `Sandbox.Game.dll`, the same pinning rule as Fence. | `ChatMsg.Author` (Steam ID) |

**The Remote API echo (live finding, L5-01).** After the command system handles a Remote API message, Keen *still* sends its text as chat from the server's own identity (`Sync.MyId`), and that message arrives in `OnChatMessageReceived_Server`. The prefix hides a `!` message whose author is `Sync.MyId` and does not run it, because the console path already ran it. Where the prefix is refused (another engine build), Remote API commands still run exactly once, but their text shows in global chat.

Neither path uses`MyAPIGateway.Utilities.MessageEntered`. That event does not fire on a dedicated server for remote players: only Keen's local GUI chat calls `MyAPIUtilities.EnterMessage`.

**Replies are private.** A player's reply goes through `MyDedicatedServerBase.SendChatMessageToPlayer(text, steamId)`. The console has no chat target, so its reply goes to the plugin report (`command-reply`) and the Keen log (`[Heimdall.Commands] …`).

## 2. The command framework

### Parse

- **Prefix.** A command starts with `!`, which must be followed directly by a non-space character. `!!x`, `! x` and `/x` are not commands and stay ordinary chat.
- **Words.** Words are split on whitespace. `"double quotes"` group words, and `\"` inside quotes is a literal quote. Control characters are refused.
- **Limits.**
  - message: 1,024 characters
  - arguments: 16
  - each argument: 256 characters
- **Names.** The first word is the command name, lowercased. `grids` takes a sub-command: `!grids list` has the wire name `grids.list`.
- **Shape errors** never reach the Controller and are not audited, because nothing was attempted. They include:
  - an unknown command
  - a wrong argument count, which replies with the usage line
  - an unclosed quote

  Each is answered privately and reported as `command-parse-refused`.

### Arguments and targets

The plugin resolves names on the game thread before the authority check, so the Controller always sees a Steam ID for a player target:

| Command | Arguments | Target sent |
|---|---|---|
| `!kick <player> [reason]` | online player by exact name (case-insensitive) or Steam ID | `targetSubject` = Steam ID |
| `!ban <player\|steamId> [reason]` | an online player, or any Steam ID (offline bans) | `targetSubject` |
| `!unban <steamId>` | Steam ID | `targetSubject` |
| `!tp <player>` / `!tp <player> here` / `!tp <x> <y> <z>` | player, or three invariant-culture numbers (abs < 1e9) | `targetSubject` for the player forms |
| `!grids list [player]`, `!grids stop <entityId\|name>` | free text | `target` |
| `!help [command]`, `!motd`, `!players`, `!say <text>`, `!save` | | none |

A name that matches no online player, or more than one, is refused locally with a reply.

### Help

`!help` lists the usage lines of the commands **the actor's rank** may run. The list comes from the Controller's decision (`commands`), so a custom rank sees its grants. `!help <command>` shows one usage line and its summary.

### Cooldowns

Cooldowns are kept per actor and per command, in plugin memory, so checking one needs no I/O. The check and the start happen together when the command is accepted, before anything is queued (L5-15), so quick repeats are refused while the first is still with the Controller. If the command then doesn't run (denied, not authorized, busy, or a name that doesn't resolve), the cooldown is given back, so a denied attempt costs nothing.

| Command | Cooldown |
|---|---|
| `players` | 2 s |
| `tp` | 3 s |
| `grids.list` | 5 s |
| `grids.stop` | 2 s |
| `say` | 2 s |
| `save` | 30 s |
| `grids.delete` | 5 s |
| `give`, `promote`, `demote` | 2 s |
| `vote` | 3 s |
| `backup.list` | 5 s |
| `backup.restore` | 10 s |
| all others | none |

Cooldowns reset at restart. That is acceptable for anti-spam. They are not a security control.

### The catalogue

The defaults are the minimum built-in rank for each command. A custom rank can override them.

| Wire name | Default rank | Targets a player | Effect |
|---|---|---|---|
| `help` | player | | Lists the commands the actor's rank may use. |
| `motd` | player | | Shows the Controller's MOTD. |
| `players` | player | | Lists the online players: name and Steam ID, up to 40. |
| `kick` | moderator | ✓ | `MyMultiplayerBase.KickClient(steamId, kicked: true, add: true)`. |
| `ban` | admin | ✓ | Records the ban in the Controller first (section 5), then kicks the player if online. |
| `unban` | admin | | Removes the ban (section 5). |
| `tp` | moderator | ✓ | `IMyEntity.SetPosition` on a character not in a seat, placed 2 m behind the target. |
| `grids.list` | moderator | | Lists grids with physics, optionally filtered by `BigOwners`. Shows up to 20. |
| `grids.stop` | moderator | | Zeroes the linear and angular velocity of the grid and its **physical** group. |
| `say` | moderator | | `MyVisualScriptLogicProvider.SendChatMessage(text, "Server", 0, "Blue")`. |
| `save` | admin | | `MyAsyncSaving.Start`, confirmed only from save evidence (section 6). |
| `grids.delete` | admin | | Archive first through the archiver slot, verified, then delete and confirm absence on disk (section 10). |
| `give` | admin | | Adds `Type/Subtype` items to an online player's character inventory, after `CanItemsBeAdded` (section 9). |
| `promote` | moderator | ✓ | One built-in step up, or a named rank; never to or above the caller's own rank, never to owner (section 9). |
| `demote` | moderator | ✓ | One built-in step down, or a named lower rank (section 9). |
| `vote` | player | | `!vote restart`, `!vote day`, `!vote yes`, `!vote no`; online players only (section 9). |
| `backup.list` | player | | L2's handler (section 10). Listing another player's archives needs moderator, enforced by the handler. |
| `backup.restore` | player | | L2's handler (section 10). Only your own archive near you, unless admin; enforced by the handler. |
| `vote.day`, `vote.restart` | internal | | Not reachable from chat. Only the reserved `vote` subject runs them, after a vote passed. |

The plugin's `CommandCatalog` must list the same names as the Controller's `CATALOG`. The offline suite checks that (`catalog-matches-controller`).

## 3. Ranks

### Built-in ranks

`player` < `moderator` < `admin` < `owner`. A subject with no assignment is a **player**.

### Custom ranks

```json
PUT /v1/commands/ranks/vip   {"base": "player", "grants": ["tp"], "denies": ["players"]}
```

- **Name:** `[a-z0-9_-]{1,32}`. It may not be a built-in name.
- **Base:** `player`, `moderator` or `admin`. It is never `owner`. Owner is held only through an assignment the operator makes to the built-in `owner` rank.
- **Grants and denies:** catalogue names only. The same name may not appear in both.

### The decision

The decision is one pure function, `commands::decide`:

1. **Reserved subjects come first.** `scheduler` may run only `say` and `save` (`operator-schedule`, otherwise `not-schedulable`). `vote` may run only the internal `vote.*` actions (`vote-passed`, otherwise `not-a-vote-action`). An internal action is refused to every other actor, owners included: `internal-command`.
1. A banned actor is refused for every command: `actor-banned`.
2. `owner` may run everything.
3. A command in `denies` is refused: `denied-by-rank`.
4. A command in `grants` is allowed: `granted`.
5. Otherwise the command is allowed if the base level is at least the command's level (`rank-level`), and refused if not (`rank-too-low`).
6. **Target protection.** A command that targets a player (`kick`, `ban`, `tp`, `promote`, `demote`) is refused with `target-outranks` when the target's base level is equal to or higher than the actor's level for that command, unless the actor is an owner. A moderator cannot kick another moderator, and an admin cannot ban an admin. **Granted commands (L5-22):** for a command a custom rank holds through `grants`, the actor's level is one step above its base, but never above the command's own level. A target with the same base that may run the same command is a peer and is protected too. So a `helper` based on player with `mute` mutes plain players, never another helper, a moderator or anyone above. A moderator still reaches a helper.

### Subjects

A subject is a Steam ID (a nonzero decimal `u64` with no leading zeros), or one of three reserved names:
- `console`: Keen's Remote API chat
- `scheduler`: the operator's auto-commands
- `vote`: the action of a vote that passed

Only `console` can be given a rank. `scheduler` and `vote` have fixed powers (above) and can be neither assigned nor banned.

`console` stands for Keen's Remote API chat. That API is protected by Keen's own HMAC security key, but it carries no player identity, so the operator decides what the console may do by assigning it a rank like any other subject. The live lab gives it `lab-console`: base `player` plus a grant of `save`.

### Trust

The Steam ID of a player comes from the node, which is the game server that authenticated that player with Steam. The Controller trusts an enrolled node to report the sender truthfully. It does not trust the node to decide who is allowed: the rank, the ban and the decision are the Controller's.

## 4. Where ranks live: store schema v7

The new tables live in the Controller's authority database, on top of L2's **v6**.

| Table | Contents |
|---|---|
| `command_ranks` | custom ranks: name, base, grants (JSON), denies (JSON), `updated_unix_ms` |
| `command_rank_assignments` | subject → rank name |
| `command_bans` | subject, reason, `banned_by`, `request_id`, created, optional expiry |
| `command_settings` | key/value; holds `motd` |
| `command_audit` | the audit log (section 5) |
| `command_rank_changes` | slice B: the rank each allowed `!promote`/`!demote` will set, keyed by request ID, applied only with the succeeded outcome |

**v7 only adds tables.** Every statement in `commands_store::MIGRATION_V7` is `CREATE TABLE IF NOT EXISTS` / `CREATE INDEX IF NOT EXISTS`. Nothing in v1–v6 is altered.

**How it is applied today.** `CommandStore::open` opens the database after `AuthorityStore::open` has migrated it, and checks two things:

- `application_id` is `HRMN`
- `user_version` is at least 6

It then runs `MIGRATION_V7` inside one immediate transaction. It refuses a foreign database or one older than v6 without touching it.

L5 may not edit `authority_store.rs`, so `user_version` stays 6 for now. If the authority store saw a 7 today, it would refuse the database.

**Requested from L1 (planned).** Add `MIGRATION_V7` to every branch of the authority store's migration chain and set `SCHEMA_VERSION = 7`. The statements are idempotent, so both orders keep every row:

- a database the commands store already extended at v6
- a fresh v6 → v7 migration

The tests prove both:

- `v7_keeps_every_existing_row_and_adds_only_its_tables` takes a seeded v6 database with enrollments, a backup schedule and an archive. It compares every row of every table before and after, then checks that the authority store still opens it.
- `the_planned_user_version_bump_keeps_every_row` covers the requested bump.

**Concurrency.** The commands store holds its own SQLite connection to the same WAL database, with `busy_timeout` set to 2 s and `synchronous=FULL`. Work runs on the blocking pool with a 3 s deadline (`504 store-timeout`). The authority store's single writer thread is untouched.

## 5. The audit log

**What is recorded.** Every authorize request writes one row before it replies, whether it is allowed or denied. Every operator write to ranks, assignments, bans or the MOTD is recorded too, with actor `operator`.

| Column | Meaning |
|---|---|
| `seq` | monotonic sequence; used for paging |
| `request_id` | the plugin's 128-bit idempotency key (32 hex); `NULL` for operator rows |
| `at_unix_ms` | time of the decision |
| `node`, `session` | which enrolled boot asked, taken from the credential and never from the body |
| `actor`, `actor_rank` | **who**: Steam ID or `console`, and the rank used for the decision |
| `command`, `arguments` | **what**: the wire name and the argument words (JSON) |
| `target`, `target_subject` | **target**: display text and the resolved Steam ID |
| `decision`, `reason` | `allowed` / `denied`, and why (`rank-level`, `granted`, `rank-too-low`, `denied-by-rank`, `target-outranks`, `actor-banned`, `owner`) |
| `outcome`, `detail`, `outcome_unix_ms` | **result**: `pending` until the plugin reports `succeeded` or `failed` with a detail (for example `kicked`, `stopped=2;grid=…`, `durable;present=true;…`). `NULL` for a denied command. |

**Retention.** The newest 100,000 rows are kept. Older rows are pruned on insert.

**Idempotency.**

| Request | Result |
|---|---|
| Same `requestId` with an identical body | replays the recorded decision (`replayed: true`) |
| Same `requestId` with a different body | `409 request-conflict` |
| An outcome that is already final, sent again with the same value | replays |
| An outcome that is already final, sent with a different value | `409 outcome-conflict` |

Only the node that asked may report the outcome (`403 wrong-node`). A denied request has no outcome (`409 not-allowed`).

**Bans go through the audit row.** A node cannot write a ban directly. The ban takes effect only when the plugin reports `succeeded` for an **allowed** `ban` (or `unban`) audit row. The Controller then writes it in the same transaction:

- subject = the row's `target_subject`
- reason = the argument words after the first
- `banned_by` = the actor

The plugin waits for that commit before it kicks anyone. A refused ban writes no ban row; the live run checks this as `refused-ban-not-recorded`.

**Enforcement.** On a join (`MyMultiplayerBase.ClientJoined`), the tick checks an in-memory ban snapshot and kicks a banned Steam ID. The worker refreshes that snapshot from `GET /v1/commands/bans` every 30 s and updates it at once after a committed ban or unban. Bans survive Controller restarts (tested).

## 6. `!save` durability

L1 found live that Keen raises `MySession.OnSaved(true)` when the in-memory snapshot is taken, while the world file is still being written on another thread. `!save` therefore never reports "saved" from the engine's callback. The flow is:

1. **Tick.** The tick picks a sentinel: any saved grid with physics that exists now. It records the time, then calls `MyAsyncSaving.Start`.
2. **Every frame.** The tick publishes the engine state as `EngineSaving = MyAsyncSaving.InProgress || MySession.m_isSnapshotSaveInProgress`. If the flag cannot be read, it counts as saving.
3. **Worker.** The worker polls `SaveEvidence.Check(world, sentinel, expectPresent: true, began, EngineSaving)`. It confirms the save only when all of these hold:
   - no save is in progress
   - `SANDBOX_0_0_0_.sbs` was rewritten after the save began
   - the file is complete (`</MyObjectBuilder_Sector>`)
   - the file contains the sentinel's `<EntityId>`

   Then it reports outcome `succeeded` with detail `durable;…`, and the actor is told "World saved and confirmed on disk."
4. **Failure.** A contradiction, or 180 s without evidence, gives outcome `failed` with a reply that says the save is not confirmed.

`SaveEvidence.cs` is L1's file, now at `Heimdall.Native.Shared/Engine/SaveEvidence.cs` and compiled in as a linked source. Slice B uses its group form. The rules are the same everywhere:
- `!grids delete` waits for **every** deleted grid to be absent.
- `!save`, the scheduler's save and the restart vote wait for one sentinel grid to be present.
- A mixed result is a contradiction and is never confirmed.

## 7. Routes

All routes sit behind the existing Host/Origin layer: `main.rs` merges them before `.layer(host_and_origin)`. Bodies are capped at 16 KiB, unknown fields are refused, and errors are codes. `401` responses carry `WWW-Authenticate: Bearer`.

### Operator (operator credential)

| Method and path | Body / query | Result |
|---|---|---|
| `GET /v1/commands/ranks` | | built-in and custom ranks, assignments, the default rank |
| `PUT /v1/commands/ranks/{name}` | `{base, grants?, denies?}` | `201` when created, `200` when replaced. Errors: `400` `invalid-rank-name`, `builtin-rank`, `invalid-rank-base`, `unknown-command`, `grant-and-deny` |
| `DELETE /v1/commands/ranks/{name}` | | `409 rank-in-use`, `409 builtin-rank`, `404 unknown-rank` |
| `PUT /v1/commands/subjects/{subject}/rank` | `{rank}` | `404 unknown-rank`, `400 invalid-subject` |
| `DELETE /v1/commands/subjects/{subject}/rank` | | the subject reverts to `player` |
| `PUT /v1/commands/bans/{subject}` | `{reason, expiresUnixMs?}` | a Steam ID only; `console` cannot be banned |
| `DELETE /v1/commands/bans/{subject}` | | |
| `PUT /v1/commands/mutes/{subject}` | `{reason, expiresUnixMs?}` | slice D; a Steam ID only; audited `mute.put` |
| `DELETE /v1/commands/mutes/{subject}` | | audited `mute.delete` |
| `PUT /v1/commands/motd` | `{motd}` (≤ 1,024 characters) | |
| `GET /v1/commands/audit?after=<seq>&limit=<n≤500>` | | `{entries, next}` |
| `PUT /v1/commands/settings/{votes\|auto\|join\|extensions\|chat}` | the setting (sections 9, 11, 12) | the canonical stored form. Errors: `400 invalid-settings`, `404 unknown-setting` |
| `GET /v1/commands/restart-request` | | `{request}`: the newest restart a passed vote asked for, or `null` (for the host, L4) |
| `DELETE /v1/commands/restart-request` | | clears it once the host has restarted (audited) |

### Node (the plugin's node credential)

| Method and path | Body | Result |
|---|---|---|
| `POST /v1/commands/authorize` | `{schema: "heimdall.command-authorize.v1", requestId, actor, command, target?, targetSubject?, arguments[]}` | `{schema: "heimdall.command-decision.v1", requestId, allowed, reason, rank, base, commands[], auditSeq, replayed}` |
| `POST /v1/commands/outcome` | `{schema: "heimdall.command-outcome-report.v1", requestId, outcome: "succeeded"\|"failed", detail}` | `{outcome, auditSeq, replayed}` |

`ban`, `unban`, `promote`, `demote`, `mute` and `unmute` require `targetSubject` (`400 invalid-field`). For `promote`/`demote`, the decision also carries `newRank` and `previousRank`.

### Either credential (read-only)

| Method and path | Result |
|---|---|
| `GET /v1/commands/rank/{subject}` | the node-authenticated rank lookup: `{subject, rank, base, commands[], banned, muted}` |
| `GET /v1/commands/mutes` | the chat mutes in force (slice D): `{schema: "heimdall.command-mutes.v1", mutes: [{subject, reason, mutedBy, requestId, createdUnixMs, expiresUnixMs}]}` |
| `GET /v1/commands/bans` | the bans in force |
| `GET /v1/commands/motd` | the MOTD |
| `GET /v1/commands/catalog` | the command catalogue |
| `GET /v1/commands/settings` | `{schema: "heimdall.command-settings.v1", motd, votes, auto, join, extensions, chat}`; the plugin refreshes it every 30 s |

### Principal mistakes

These are refused before the store is touched:

| Mistake | Error |
|---|---|
| A node calls an operator route | `403 operator-required` |
| The operator calls a node route | `403 node-credential-required` |
| No credential, or a wrong one | `401 unauthenticated` |

## 8. Plugin configuration

| Variable | Meaning |
|---|---|
| `HEIMDALL_BRIDGE_FILE` | The bridge credential the host wrote (`heimdall.bridge-credential.v1`). Missing or invalid: every command is refused with `bridge-unavailable`. |
| `HEIMDALL_COMMANDS_REPORT` | An NDJSON evidence file written by the worker. Events: `plugin-init`, `session-ready`, `player-chat-patch`, `command-received`, `command-decision`, `command-outcome`, `command-reply`, `save-started`, `save-durable`, `command-parse-refused`, `ban-enforced`, `step-error` / `tick-error`. |
| `HEIMDALL_COMMANDS_ENGINE` | The SHA-256 of the expected `Sandbox.Game.dll`. The player-chat prefix is installed only when it matches. |
| `HEIMDALL_COMMANDS_LAB_INJECT` | **Lab only, never in production.** A directory of scripted `{kind: "chat"\|"join", author, text}` files (section 9). The host (L4) must never set it. |

Slice B report events: `client-joined`, `motd-sent`, `vote-started`, `vote-ended`, `auto-due`, `archive-requested`, `archive-result`, `grids-delete-refused`, `grids-deleted`, `settings-loaded`, `exit-requested`, `lab-injected`, `lab-inject-refused`.

The staged plugin folder needs `Heimdall.Native.Commands.dll` and `0Harmony.dll`.

## 9. Slice B behaviour

### `!promote` and `!demote`

`!promote <player|steamId> [rank]` and `!demote <player|steamId> [rank]` are decided by the Controller at authorize time, by `commands::rank_change`:
- **Without a rank,** the target moves one built-in step: player → moderator → admin, and back down.
- **With a rank,** it may be built-in or custom. An unknown name gets `unknown-rank`.
- **The new rank is strictly below the caller's own** (`rank-above-caller`), unless the caller is an owner.
- **Nobody reaches owner from chat** (`owner-by-operator-only`), not even an owner. Owner is assigned only through the operator route.
- **Direction is enforced.** A promote must not lower the target (`not-a-promotion`), a demote must not raise it (`not-a-demotion`), and the same rank again is refused (`no-change`).
- **The target protection of section 3 applies.** A moderator cannot demote another moderator.

The Controller stores the decided rank in `command_rank_changes` and applies it **only** with the succeeded outcome. The worker reports that outcome before the tick replies, so a lost reply never leaves a half-applied change. Demoting to `player` removes the assignment row.

### `!give`

`!give <player> <Type/Subtype> [amount]`, for example `Ingot/Iron 100` or `Component/SteelPlate 50`:
- **The target** must be online with a character.
- **The item** must be a physical item definition (`MyDefinitionManager.TryGetPhysicalItemDefinition`).
- **The amount** must be above 0 and at most 1,000,000. Only ore and ingots take fractional amounts.
- **Room is checked first,** with `CanItemsBeAdded` on the character's inventory, and nothing is added without room.

### Votes

`!vote restart` and `!vote day` start a vote; `!vote yes` and `!vote no` answer it.
- **Who votes.** Only **online** players vote, and only one vote runs at a time. The starter counts as yes. Ballots of players who go offline are dropped.
- **Passing.** A vote passes once yes ≥ max(`minimumVoters`, ⌈online × `thresholdPercent` / 100⌉). It fails after `durationSeconds`. Each kind then has a `cooldownSeconds` cooldown.
- **The action.** A passed vote runs its action as the reserved `vote` subject, so the action is audited separately from the ballots.
  - `vote.day` calls `SunRotationSetTime(dayTime)`. `dayTime` is in minutes into the world's day cycle, and 0 is the world's initial sun position.
  - `vote.restart` announces the restart and saves. When `SaveEvidence` confirms the save, the Controller records a **restart request** (`GET /v1/commands/restart-request`) for the host. With `restartMode: "exit"`, the plugin also calls `MySandboxGame.ExitThreadSafe()` after the durable save, and the host restarts the process.

The settings and their defaults:

```json
PUT /v1/commands/settings/votes
{"enabled": true, "thresholdPercent": 60, "minimumVoters": 2, "durationSeconds": 60,
 "cooldownSeconds": 600, "dayTime": 0, "restartMode": "request"}
```

### Auto-commands

```json
PUT /v1/commands/settings/auto
{"enabled": true, "entries": [
  {"id": "notice", "command": "say", "text": "Restart at 04:00 UTC", "everySeconds": 900},
  {"id": "hourly-save", "command": "save", "everySeconds": 3600, "offsetSeconds": 120}]}
```

- **Commands.** Only `say` and `save` can be scheduled, at most 32 entries, with intervals from 10 s to 7 days.
- **Firing.** An entry fires once per slot, floor((t − offset) / every). A newly seen or changed entry waits for its next slot, so a restart never fires a backlog.
- **Audit.** Each run is authorized and audited as the reserved `scheduler` subject. A scheduled save is confirmed from `SaveEvidence`, like `!save`.
- **Restart announcements** are L4's: the host's scheduled restart already sends its countdown through Keen's Remote API chat.

### MOTD on join

On `MyMultiplayerBase.ClientJoined`, a banned player is kicked; anyone else is queued for the MOTD.

```json
PUT /v1/commands/settings/join   {"motd": true, "waitSeconds": 90, "welcome": "first"}
```

The MOTD is sent privately once the player has a character, or after `waitSeconds`, whichever comes first. `welcome` (`first`, `every` or `off`) is when the player panel opens its Welcome page (section 23).

### Proving player chat without a client (lab only)

With `HEIMDALL_COMMANDS_LAB_INJECT=<dir>`, the worker reads `*.json` files from that directory, on its own thread, and renames each one to `.done`. Each file is `{kind: "chat", author: "<steamId>", text: "!…"}` or `{kind: "join", author: "<steamId>"}`.
- **`chat`** makes the tick call Keen's real static `MyMultiplayerBase.OnChatMessageReceived_Server(ChatMsg)` with that author and text. The pinned prefix, the Steam-ID rank check, the audit and the private reply then run exactly as they would for a client's message.
  - Only `!` text is injected, and only while the prefix is installed. The original method, which expects a network sender, therefore never runs for a scripted message.
- **`join`** calls the plugin's own join handler. That exercises the MOTD and the ban check, not Keen's join path.

The owner-run client test (`verification/CLIENT-TEST-L5.md`) covers what a scripted message cannot: a real character, inventory, MOTD on spawn, vote passing.

### Not done yet (planned)

- Per-command level overrides without a custom rank.
- A desktop (L3) view of ranks, bans, settings and the audit log, through the operator routes above (L3 is building it).
- The host acting on `restart-request` (requested from L4).
- Adopting store schema v7 in the authority store, once L1's bump is on master.

## 10. Extension interface for other plugins (agreed with L2, slice B)

Other Heimdall plugins add chat commands, and the archive step of `!grids delete`, **without an assembly reference in either direction**. Each one publishes delegates of framework (BCL) types in AppDomain data slots. Commands looks the slots up when it runs a command. That gives three properties:
- Load order does not matter.
- A missing plugin simply means "not available".
- Neither plugin's build depends on the other.

| Slot (`AppDomain.CurrentDomain.SetData(name, value)`) | Value type | Owner |
|---|---|---|
| `heimdall.commands.handler.v1:<wireName>`, for example `heimdall.commands.handler.v1:backup.list` | `Action<IDictionary<string, object>, Action<IDictionary<string, object>>>` | the plugin that implements the command |
| `heimdall.commands.archiver.v1` | the same delegate type | L2 (`Heimdall.Native.Backup`) |

### Command handlers

**Catalogue entries reserved for L2.** Both sides add them. The Controller's `CATALOG` and the plugin's `CommandCatalog` must match; `catalog-matches-controller` checks this.

| Wire name | Chat | Default rank | Targets a player |
|---|---|---|---|
| `backup.list` | `!backup list [player\|steamId]` | player | no |
| `backup.restore` | `!backup restore <archiveId> [here]` | player | no |

Agreed with L2 (28 Nov): both entries are open to players, and **L2's handler enforces the finer rule from the request's `rank` field**:
- `!backup list` with no argument lists the actor's own archives. Naming another player needs moderator or higher.
- `!backup restore` below admin restores only an archive owned by `steam:<actor>`, near the actor. Admin or owner may restore any archive, at its original position, or near the actor with `here`.

L2 accepted this section's contract unchanged. L2's handlers call back once, when the restore has finished with durable save evidence and a placement result (typically 2–15 s). L2's archiver captures and verifies the physical group of `rootEntityId`, and returns `verified: false` with a detail when the live group differs from `gridEntityIds`.

**Contract.**
1. Commands parses the command, applies the cooldown, and asks the Controller to authorize it (audited) **before** it calls the handler. A denied command never reaches the handler.
2. Commands calls the handler **on the game thread**, inside its own guard. The handler must not block: heavy work runs as the handler plugin's own coroutine or worker.
3. The request dictionary contains:
   - `schema` = `"heimdall.commands.request.v1"`
   - `requestId` (32 hex, also the audit key)
   - `command` (the wire name)
   - `actor` (`console` or a Steam ID)
   - `actorSteamId` (decimal string, `"0"` for the console)
   - `actorIdentityId` (decimal string, `"0"` if none)
   - `rank`
   - `arguments` (`string[]`, the words after the command name)
   - `target`, `targetSubject` (a string or `null`)
4. **Callback.** The handler calls the callback **exactly once**, from any thread. Its dictionary contains:
   - `ok` (bool)
   - `reply` (string, ≤ 2,000 characters, sent privately to the actor)
   - `detail` (string, ≤ 500 characters, written to the audit outcome)

   Commands queues the callback and handles it on its own threads.
5. **Deadline.** If the callback has not arrived within **300 s**, the outcome is `failed` with detail `handler-timeout`, and any later callback is ignored.
6. **No handler registered.** The reply is "not available on this server", and the outcome is `failed` with detail `no-handler`.

### The `!grids delete` archiver

`!grids delete <entityId|name>` is an admin command. It **never deletes without a verified archive**:

1. **Resolve and check.** After the Controller allows the command, the tick resolves the grid's **physical** group. It refuses with `occupied` if anyone is seated in the group, and with `no-archiver` if no archiver is registered. Nothing is touched in either case.
2. **Ask for an archive.** Commands calls the archiver on the game thread. The request contains:
   - `schema` = `"heimdall.commands.archive-request.v1"`
   - `requestId`
   - `actor`
   - `reason` = `"grids-delete"`
   - `linkType` = `"Physical"`
   - `rootEntityId` (long)
   - `gridEntityIds` (`long[]`, every grid Commands will delete)
3. **The result.** The archiver calls back once, within 300 s. The result contains:
   - `verified` (bool: the archive was written **and** read back and verified by L2's own rules)
   - `archiveId` (string)
   - `archivedEntityIds` (`long[]`)
   - `detail` (string)
4. **Delete.** Commands closes the grids only when all of these hold:
   - `verified` is true
   - the archived set equals the requested set
   - the live group still has exactly that membership, re-read at delete time, with nobody seated
5. **Confirm.** Commands then saves, and reports the outcome `succeeded` (`deleted;archive=<id>;durable;…`) only when `SaveEvidence` shows every deleted grid **absent** from a sector file rewritten after the save began. Anything else gives `failed` with the reason, and the audit row keeps the archive ID.

## 11. SDK extension commands (slice C)

Third-party plugins add chat commands through `Heimdall.Sdk`. The full contract is in `PLUGIN-ECOSYSTEM.md` §3 and §4; this section covers what the Controller and Commands add for it.

**Names.** `!<plugin> <name> [args]` has the wire name `ext.<plugin>.<name>`:
- Both words match `[a-z][a-z0-9-]{0,23}`.
- The plugin word may not be a built-in chat word (`help`, `motd`, `players`, `kick`, `ban`, `unban`, `tp`, `grids`, `say`, `save`, `give`, `promote`, `demote`, `vote`, `backup`), nor `ext`, `heimdall`, `sdk` or `all`.
- Built-in commands always win in the parser.

**Routes (Controller).**

| Route | Principal | Body / reply |
|---|---|---|
| `POST /v1/commands/extensions` | node | `{"schema":"heimdall.command-extensions.v1","commands":[{"name","level","usage","summary"}]}`, at most 64. It replaces the node's set; an empty list removes it. The reply is `{"accepted":[names],"refused":[{"name","error"}]}`. Per-entry errors are `invalid-name`, `duplicate-name`, `invalid-level` (owner is refused) and `invalid-text`. A bad schema or more than 64 entries refuses the whole body with 400. |
| `GET /v1/commands/catalog` | any | Now also `extensions: [{node, name, plugin, level, effectiveLevel, disabled, usage, summary, registeredUnixMs}]` |
| `PUT /v1/commands/settings/extensions` | operator | `{"levels": {name: player\|moderator\|admin\|owner}, "disabled": [names]}`, at most 256 names, shape-checked |

**Authorize.** An `ext.*` command is resolved against **the calling node's own registration**, which is held in memory. With no registration, the reply is 400 `unknown-command` (fail closed); a replay of an already recorded request ID still replays. The command never targets a player and is never internal. Its level is the operator's override if there is one, otherwise the plugin's. A disabled command is recorded `denied` / `disabled-by-operator`. Custom ranks may grant or deny `ext.*` names.

**Plugin.** Commands re-reads the SDK definitions each second and validates them again. A changed set is posted from the worker, and the set is re-posted with every 30 s refresh. Commands calls the handler through the §10 handler slot with the same request dictionary and the same 300 s deadline. `!help` lists plugin commands with their default level, and `!help <plugin> <name>` shows their usage.

**Schema.** No new tables: the registration is in memory, and the overrides use `command_settings`.

## 12. Cross-server chat bus (agreed with L1, 28 Nov; built in slice D)

**Ownership.**
- **L1** owns the bus routes and the `chat_messages` log (schema v8, `controller/src/chat.rs`).
- **L5** owns mutes, the `chat` setting and the plugin half (`ChatBus.cs`, `CommandsPlugin.Chat.cs`).

**Schema v8, single-sourced.** `commands::store::MIGRATION_V8` (the `command_mutes` table and its expiry index) is the only copy: L1's authority store refers to it and runs it first, on v7, then L1's own v8 statements. `CommandStore::open` requires v8.

**Plugin to bus.**
- **What is sent.** Only Global-channel player chat that does not start with `!`. Never the server's own messages (`author == Sync.MyId`: `!say`, auto-say, the Remote API echo, and bus rebroadcasts), so nothing loops.
- **Muted players** are refused in the player-chat prefix: it returns false, so Keen never broadcasts the line, and the player gets a private notice. The mute snapshot comes from `GET /v1/commands/mutes`: at once on this node's own `!mute`/`!unmute`; after every bus poll (at most every 5 s, slice E), so a mute issued on any node applies here within one 10 s poll window; at once for an author the Controller just refused as `muted`; and every 30 s with the bans. The Controller re-checks mutes and bans in the insert transaction (`403 muted|banned`), so a stale snapshot cannot leak a line to other servers.
- **The post** runs on the bus poster thread, never the game thread: `POST /v1/chat` with the node credential, body `{"requestId": 32 hex, "author": steamId, "authorName", "channel": "global", "text": 1..512 chars, "sentUnixMs"}`. A retry after no answer (status 0, 408, 429, 5xx) sends the same bytes with the same `requestId`, so a post that did land replays (`200 {"seq", "replay": true}`) instead of duplicating. Up to 5 tries, then dropped and reported.
- **The outbound queue** holds 64 posts; when full, a new post is dropped and counted.

**Bus to plugin.**
- **Polling.** A second thread long-polls `GET /v1/chat?after=<seq>&wait=10` (10 s since slice E, was 25; request timeout 20 s, one attempt; the loop is the retry, with 2 s between failures). The reply is `{"messages": [{seq, originNode, author, authorName, text, atUnixMs}], "next"}`, at most 100 messages.
- **Cursor, and restarts.** The cursor is saved to `chat-cursor.txt` beside the bridge file (the instance's `heimdall` folder) after each batch, by atomic replace. A restarted node resumes after the last batch it took, so it shows nothing twice and catches up on what was posted while it was down (within L1's retention). With no saved cursor it starts at `after=latest` (no backlog). A `410 cursor-expired` resumes at the `next` it gives. Delivery is **at most once per node**: a batch taken just before a crash is not shown again.
- **Rebroadcast.** The reader skips `originNode == own node`. The tick rebroadcasts at most 16 a frame with `MyMultiplayerBase.SendChatMessage(text, Global, 0, ChatMessageCustomData(author))`, where `author` is the `chat.prefix` with `{node}` replaced, a space, and the author's name (or Steam ID when the name is empty), capped at 96 characters.
- **Display names** are as the origin node sent them (its online player's name). They are labels, not identities: mutes and bans always key on the Steam ID.

**Mutes.**
- **Commands.** `!mute <player|steamId> [minutes] [reason]` and `!unmute <player|steamId>`, moderator, target-protected like `!kick` (no muting someone at or above your rank). `minutes` is 1 to 43,200 (30 days); without it the mute does not expire. Like a ban, the mute is written only with the command's succeeded outcome, in the same transaction.
- **Operator routes.** `GET /v1/commands/mutes` (either credential), `PUT /v1/commands/mutes/{subject}` `{"reason", "expiresUnixMs"?}` and `DELETE /v1/commands/mutes/{subject}` (operator), audited as `mute.put` / `mute.delete`. `GET /v1/commands/rank/{subject}` also reports `muted`.
- **Scope.** A mute stops global chat on every server (locally and on the bus). It does not stop commands.

**The `chat` setting.** `PUT /v1/commands/settings/chat` `{"bus": bool, "prefix": "..."}`. `bus` is off by default; `prefix` is at most 32 characters, no control characters, default `[{node}]`. The plugin reads it with the other settings (every 30 s).

## 13. SDK events from other lanes (slice D; requested from L1 and L2)

These are the shapes Heimdall.Sdk subscribers will see for the three events
other lanes publish. Each lane publishes with one call and no reference to
the SDK or to Commands:

```csharp
var publish = AppDomain.CurrentDomain.GetData("heimdall.sdk.v1.publish") as Action<IDictionary<string, object>>;
if (publish != null) publish(fields);   // absent = no Commands host: skip
```

**Rules for every event.**
- Any thread; the slot never blocks and never throws (the host copies the dictionary into a bounded queue of 256 and drops the oldest when full).
- Required keys: `schema` = `"heimdall.sdk.event.v1"`, `kind`, `source` (the publishing assembly's name), `atUnixMs` (long).
- Values are BCL only: `string`, `long`, `int`, `bool`, `string[]`, `long[]`. No engine types, no references to live objects.
- Publish once, when the fact is final (committed, durable), never for intermediate steps. An event is a notice, not a command: subscribers cannot change the outcome.
- Steam IDs are decimal strings; entity IDs are `long`.

| `kind` | Publisher | When | Fields (beyond the required keys) |
|---|---|---|---|
| `transfer` | **L1** (Destination, Fence) | Once per transfer per node, at its terminal state | `transferId` (string), `direction` (`"outbound"`\|`"inbound"`), `peerNode` (string), `outcome` (`"committed"`\|`"aborted"`\|`"refused"`), `entityIds` (long[]), `gridNames` (string[]), `playerSteamIds` (string[], may be empty), `detail` (string, at most 200) |
| `backup.archived` | **L2** (Backup) | Once the archive is verified on disk | `archiveId` (string), `reason` (`"command"`\|`"cleanup"`\|`"scheduled"`\|`"operator"`), `entityIds` (long[]), `ownerSteamIds` (string[]), `bytes` (long), `requestId` (string, empty when not from a command) |
| `cleanup.run` | **L2** (unattended cleanup) | Once per run, after its save is durable (or the run is abandoned) | `jobId` (string), `mode` (`"preview"`\|`"apply"`), `matched` (long), `archived` (long), `removed` (long), `skipped` (long), `durable` (bool), `detail` (string, at most 200) |

Constants for subscribers are already in `Heimdall.Sdk.HeimdallEventKinds` (`Transfer`, `BackupArchived`, `CleanupRun`). Status: **requested** in `reports/L5-04.md`; L1 and L2 to confirm or amend the fields before they publish.

## 14. Cluster-wide player presence (slice E)

**Ownership.** L5 owns `controller/src/presence.rs` (routes registered in `main.rs` with one `.merge`) and the plugin half (`CommandsPlugin.Presence.cs`, the worker's presence post and read). `/v1/atlas` and `atlas.rs` are L1's; see "Atlas" below.

**No schema change.** Presence is short-lived, so the Controller keeps it in memory, as it does the SDK command registry. Each report replaces that node's whole list. A node silent for more than 45 s (three missed refreshes) is dropped from every read.

**After a Controller restart** presence refills within one 15 s refresh. Until then it is `warming`, never a count that is too low: for at most 20 s after start, while some topology host (in `/v1/atlas`) has not reported yet; with no topology hosts, while no node has reported. L3 shows `warming` as "Updating…". A join history, if wanted later, would be a v9 table, agreed with L1 first.

**Plugin to Controller.** `POST /v1/presence` (node credential; the node comes from the credential):

```json
{"schema": "heimdall.presence-report.v1", "reason": "start|join|leave|refresh|stop",
 "players": [{"steamId": "7656…", "name": "Ada", "factionTag": "ADA", "joinedUnixMs": 1795919866190}]}
```

- Sent on the next worker pass after a join or leave, and every 15 s. Built on the game thread from `MySession.Players.GetOnlinePlayers()` (real players only, serial 0), with the faction tag from `MyAPIGateway.Session.Factions.TryGetPlayerFaction`, and posted from the worker.
- Up to 512 players. Names (64) and tags (8) are display text: trimmed, never refused. A bad Steam ID, a duplicate, a negative time or an unknown field refuses the whole report (`400 invalid-presence` / `too-many-players`), so a bad list never replaces a good one. Reply `{schema, node, count, atUnixMs}`.

**Reads.**
- `GET /v1/presence` (operator or node), for L3's Players page and the SDK:

```json
{"schema": "heimdall.presence.v1", "state": "available|unavailable", "count": 3,
 "nodes": [{"node": "alpha", "count": 2, "atUnixMs": 0, "ageMs": 0, "reason": "join"}],
 "staleNodes": ["gamma"], "staleAfterMs": 45000,
 "players": [{"steamId": "…", "name": "Ada", "factionTag": "ADA", "joinedUnixMs": 0, "node": "alpha"}]}
```

  `warming` is the restart window above (the `/v1/presence` read uses the no-topology rule); `unavailable` means no node reported within 45 s. Neither is ever shown as zero players.
- **SDK.** The worker reads `GET /v1/presence` every 15 s (and right after its own post). `HeimdallCluster.Current.Presence` is `cluster` while that list is current, with `ClusterPlayers` (node, name, faction tag, joined time), `IsOnline` (anywhere), `IsOnlineHere` and `NodeOf`; it falls back to `local-only` otherwise.

**Atlas.** `presence::atlas_presence_now()` gives the `/v1/atlas` `presence` block in the shape L3's atlas model parses (`desktop/src/app/atlas.rs`: `presence.state == "available"` and `presence.count`):

```json
{"state": "available", "count": 3, "scope": "node", "nodes": [{"node": "alpha", "count": 2}, {"node": "beta", "count": 1}],
 "reason": "players-attributed-to-node", "freshness": {"state": "fresh", "source": "presence", "ageMs": 900}}
```

Players are attributed to the node that reported them, never to a sector: the plugin does not know which sector a player is in. The count is the cluster total over fresh nodes. States: `available` (with `count`, `scope`, `nodes`), `warming`, `unavailable`; `count`, `scope` and `nodes` are present only when `available`, so the older shape and L3's fixtures are unchanged.

L5 made the wiring edits in L1's files with the coordinator's approval (L5-05): `atlas.rs` gained the `Available` and `Warming` states and the optional `count`, `scope` and `nodes` (additions only), and `main.rs`'s atlas handler sets `snapshot.presence = presence::atlas_presence(<topology host ids>)`.

## 15. Shared faction respawn (slice H)

**The problem it closes.** In Space Engineers v2 a medical room or survival kit that lets another faction respawn did so for as long as a tag line sat in its Custom Data. When the block changed hands, the old owner's allies could still respawn inside the new owner's base: the "trojan horse". Here the tag line is only a *request*. The permission is a **grant record** the plugin makes when the block's **current owner** saves the line, and the grant is re-checked against every fact at every respawn.

**Ownership.** L5 owns all of it: `controller/src/commands_respawn.rs`, the routes in `commands_http.rs`, the `respawn` setting, and the plugin half (`RespawnShare.cs`, `RespawnPatch.cs`, `CommandsPlugin.Respawn.cs`). No schema change: grants live on the game server, the Controller keeps a mirror in memory (like presence), and pending revokes are a `command_settings` row.

### The tag line

```
[Heimdall.Respawn] allow=BLU,GRN
```

The first such line in the block's Custom Data. Tags are upper-cased, 1-8 letters or digits, duplicates dropped, at most `maxFactions`. The owner's own faction is skipped (Keen already lets it spawn).

### Who can grant

A grant is made only from a **client's own network edit** of Custom Data (`MyTerminalBlock.OnCustomDataChanged`, sender from `MyEventContext`), and only when the sender's identity is:

- the block's owner, or
- a leader or founder of the owner's faction, when the operator sets `leadersMayGrant`.

Anything else that changes Custom Data, a player who isn't the owner, a programmable block, a mod, the server itself, **revokes** an existing grant (`custom-data-edited-by-other` or `custom-data-edited-by-server` for a network edit, `custom-data-changed` when the sweep finds the text hash changed) and never grants. The owner deleting the line revokes it (`owner-removed`).

A grant records: block, grid, block name, granting identity and Steam ID, the granting owner's faction, the share mode, the allowed tags, the time, and the SHA-256 of the Custom Data.

### When a grant ends by itself

Checked at every respawn request and swept every 2 s, first match wins:

| Reason | Fact |
|---|---|
| `block-removed` | the block no longer exists (ground down, deleted) |
| `grid-changed` | the block is on another grid (merged, split, rebuilt) |
| `ownership-changed` | the block's owner is not the granting identity |
| `share-mode-changed` | the share mode is not the one at grant time |
| `owner-left-faction` | the granting owner is no longer in the faction they were in |
| `custom-data-changed` | the Custom Data hash differs from the one granted |
| `block-not-functional` | the block is damaged or off |

A revoked grant is gone. A tag line left behind grants nothing until the current owner saves it again.

### The respawn decision

The plugin postfixes Keen's own `MyRespawnComponent.CanPlayerSpawn`. It can only turn Keen's *no* into *yes*, never the reverse, and never on an error. It says yes only when the setting is on, the grant is valid by every fact above, the player's faction is one of the allowed tags (or, with `includeAllies`, at peace and friendly with the granting owner's faction), and the player's cooldown for that block has passed. Because Keen's respawn list (`GetAvailableRespawnPoints`) calls the same method, the block shows in the player's respawn screen. A shared respawn (`SpawnInRespawn` into a block Keen alone would refuse) is recorded as a `use` and starts the cooldown.

### The setting

`PUT /v1/commands/settings/respawn` (operator), read by the plugin every 30 s:

```json
{"enabled": false, "maxFactions": 3, "includeAllies": false, "cooldownSeconds": 120, "minBlocks": 1, "leadersMayGrant": false}
```

`maxFactions` 1-16; `cooldownSeconds` 0-86400; `minBlocks` (the grid's block count needed to grant) 1-100000. Off by default. Turning it off makes every shared point refuse at once; grants stay recorded and work again if it is turned back on.

### Routes

**Node.** `POST /v1/respawn/points` (node credential, body at most 128 KiB). The node's whole list of live grants plus the events since its last post, sent on every change and every 30 s:

```json
{"schema": "heimdall.respawn-report.v1",
 "points": [{"block": "1101", "grid": "77", "name": "Medical Room", "grantor": "144115188075855873",
             "grantorSteam": "7656…", "grantorFaction": "RED", "factions": ["BLU"], "atUnixMs": 0}],
 "events": [{"kind": "grant|revoke|use|refused", "block": "1101", "grid": "77", "grantor": "…", "grantorSteam": "…",
             "player": "7656…", "factions": ["BLU"], "reason": "owner-granted", "atUnixMs": 0}]}
```

Entity and identity IDs are decimal strings. At most 256 points and 64 events; a bad entry refuses the whole report (`400 invalid-respawn-report`, `too-many-points`, `too-many-events`). Reply `{schema, points, audited, revoke: ["<block>", …]}`: `revoke` lists operator revokes waiting for this node. The plugin applies them, reports the `revoke` event (`operator-revoked`), and the pending entry clears when the block is gone from its next list.

**Operator.**

- `GET /v1/respawn/points`:

```json
{"schema": "heimdall.respawn-points.v1", "staleAfterMs": 120000,
 "nodes": [{"node": "alpha", "atUnixMs": 0, "ageMs": 900, "stale": false,
            "points": [{"block": "1101", "grid": "77", "name": "Medical Room", "grantor": "…", "grantorSteam": "…",
                        "grantorFaction": "RED", "factions": ["BLU"], "atUnixMs": 0, "revokePending": false}]}],
 "pendingRevokes": [{"node": "alpha", "block": "1101", "atUnixMs": 0}]}
```

- `DELETE /v1/respawn/points/{node}/{block}`: `202 {"node", "block", "queued", "state": "pending-node"}`; `404 unknown-spawn-point` if that node has not reported the block. The revoke takes effect on the node's next post (at most 30 s, sooner on any change).

**L3 panel shape.** A table per node from `GET /v1/respawn/points`: name, grid, owner faction, allowed factions, granted at, and a Revoke button calling the DELETE. Show `revokePending` as "Revoking…", and `stale: true` as "Server not reporting" (never as "no shared points").

### Audit

Every event is a `command_audit` row, reason = the event's reason, detail = grid:

| `command` | `actor` | `decision` | Examples of `reason` |
|---|---|---|---|
| `respawn.grant` | granting Steam ID | allowed | `owner-granted`, `owner-changed-grant` |
| `respawn.revoke` | granting Steam ID | allowed | any reason in the table above, `owner-removed`, `custom-data-edited-by-other`, `operator-revoked` |
| `respawn.use` | respawning player | allowed | `shared-respawn` |
| `respawn.refused` | the editor | denied | `not-the-owner`, `respawn-sharing-off`, `grid-too-small`, `no-known-faction` |

An identity with no Steam account (a scripted or NPC identity) is audited as `node:<node>`. An operator's DELETE is also audited as `respawn.revoke` with actor `operator` and reason `operator`.

### Plugin files

`respawn-grants.json` beside the Commands bridge file (schema `heimdall.respawn-grants.v1`, atomic replace, 1 MB cap), so grants survive a server restart and are re-validated against the loaded world on the first sweep.

### Cluster spawn points (design only, not built)

Respawning on another server's medbay means a player transfer, which is L1's (`--player-transfer`, off by default) and waits on the owner's F0 test. When that lands:

1. The Controller already holds every node's live grants (`GET /v1/respawn/points`), so the respawn screen on node A can list node B's shared points the player's faction may use, marked "on <node>".
2. Choosing one asks node B, not the mirror, whether the grant is still valid for that player (the same `Refusal` check, by a node route); the mirror can be up to 30 s old, so it is never the authority.
3. Only on B's yes does A start the transfer, and B spawns the player in the block. A refusal on B, or B not answering, leaves the player on A's respawn screen.
4. The cooldown and the `use` audit happen on B.

No new trust: B makes every decision about B's blocks, exactly as for a local respawn.

## 16. SDK invoke: commands without chat (L7, for the in-game player panel)

Requested by L7 and agreed with L5 (29 Nov 2026). Written by L7 in L5's files; **L5 reviews before merge.**

The player panel (`Heimdall.Native.Panel`, client mod channel 18515) runs its actions as SDK commands: `ext.panel.grids`, `ext.panel.ping`, `ext.panel.profile`. It calls the host's slot `heimdall.sdk.v1.invoke` (a `Func<IDictionary<string, object>, bool>`, game thread) instead of typing chat. Commands then runs **exactly the chat path** of section 1: parse, cooldown, resolve, `POST /v1/commands/authorize` (audit row), the SDK handler, the outcome. Only the private reply goes to the caller's callback instead of chat.

| Rule | How |
|---|---|
| **Who the actor is** | `actorSteamId` is trusted exactly as a chat author is. The panel takes it from the engine's secure-message `sender`, never from the payload. |
| **What may run** | `ext.*` names this node registered, plus five built-ins, each only in the panel's form: `kits.list` (no arguments) and `kits.claim <kit> [n]` (section 17); and for L7-03's pages `motd` (no arguments), `backup.list` (no arguments, so always the actor's own list) and `backup.restore <archiveId>` (one argument, never `here`). A longer form is `refused` / `invoke-form`. They keep chat's rank check, cooldowns and audit, and the parsed name must equal the invoked name (`invoke-name-mismatch`). `backup.restore` was held until L2-13's lineage slot, which closes the fix-then-restore duplicate, was merged and proven live (re-opened by the coordinator, 30 Nov); it keeps L2's restore guard. A read-only slot `heimdall.sdk.v1.invokable` (`Func<string, bool>`, set and cleared with the invoke slot) answers whether a name is allowed and known, without running it; the panel uses it to show "restores open soon". Every other built-in and any unknown name is answered `refused` / `not-invokable`. Arguments go through chat's parser and limits (16 arguments, 256 characters); a quote or backslash in an argument is `refused`. |
| **Limits** | One open request per actor: a second is answered `busy` at once. At most 64 open in all, in their own queue (8 started per frame, after chat's inbox), so panel traffic cannot starve chat. `invoke` returns false only when full or unloading. |
| **One answer** | Exactly one callback per request: `requestId`, `status` (`ok`, `failed`, `denied`, `unavailable`, `cooldown`, `busy`, `refused`), `text`, `reason`, `rank`, `cooldownSeconds`. For `ext.*` every path sends exactly one reply line, which is the callback's `text`. A callback that throws is caught and reported (`step-error`, `invoke-callback`). A request still open after 330 s is answered `failed` / `invoke-deadline`. |
| **Audit** | The same `requestId` as a chat job. The authorize body carries `"origin": "panel"` (optional, `[a-z][a-z0-9-]{0,15}`); the Controller stores it as the row's `detail`, `origin=panel`, until an outcome with its own detail replaces it. No schema change (a real column would be v9). |
| **Cooldowns** | Commands' own per-actor cooldowns, shared with chat. The operator's `extensions` setting may now carry `cooldownSeconds` per SDK command (`{"cooldownSeconds": {"ext.panel.profile": 300}}`, integers 0 to 3600, others are a 400). Absent means the plugin's registered value. It applies to chat and the panel alike. |

**Files.** New: `Heimdall.Native.Commands/CommandsPlugin.Invoke.cs`, `Heimdall.Native.Commands/InvokeBroker.cs` (engine-free). Small hooks: `CommandsPlugin.cs` (install/uninstall, the tick, `Accept`'s refusals through the sink, `Send`, `Execute`'s denied/unavailable marks), `CommandsPlugin.SliceB.cs` (the handler outcome's mark), `CommandWorker.cs` (`CommandJob.Origin` in the authorize body), `CommandLine.cs` (`Cooldowns.Override`), `Automation.cs` (`extensions.cooldownSeconds`). Rust: `commands_http.rs` (`origin`), `commands_store.rs` (`origin` as detail), `commands_settings.rs` (`cooldownSeconds`).

**Tests.** `verification/HeimdallInvokeTests.cs` (in `Test-Commands.ps1`): every status, exactly-once, busy, full, deadline, a throwing callback, the chat text round trip and its limits, and the cooldown override for chat and panel. Rust: `commands_settings` `extension_cooldown_override_bounds`, `commands_store` `panel_origin_is_kept_as_detail_until_an_outcome_detail`, and two `commands_routes` refusals for a bad `origin`. Live: `verification/Test-PanelLive.ps1` (report `reports/L7-01.md`).


## 17. Kits (L5-09)

Kits move from the legacy `Heimdall.Agent` path to `Heimdall.Native.Commands` and the Rust Controller, with prices in Space Credits.
- **The player panel (L7) shows the tiles** and claims through invoke (section 16).
- **The desktop app (L3) edits the catalog.**
- **Chat has `!kits list` and `!kits claim <kitId> [revision]`** (`!kit` works too). That is the whole chat surface: there is no catalog in chat.

### Who owns what

| Fact | Owner |
|---|---|
| The catalog, every claim, cooldowns, ranks, seasons | The Controller: tables `kit_catalog` and `kit_claims`, schema v9 (`MIGRATION_V9` in `commands_store_kits.rs`, run by the authority store's chain; it only adds tables). A Controller that knows only v8 refuses a v9 database at startup (`WrongDatabase`), so it never uses it silently. |
| The player's credits and inventory, the claim markers | The game server's world save. |

### A claim

1. **Authorize.** `kits.claim` is an ordinary command (level player): parse, cooldown (3 s), `POST /v1/commands/authorize`, which writes the audit row and checks the rank and ban.
2. **Reserve** with `POST /v1/kits/claims {requestId, subject, kitId, kitRevision?}`, in one transaction.
   - The claim must point at this node's own allowed `kits.claim` audit row for that player. Otherwise the reply is `unknown-request`, `request-conflict` or `wrong-node`, and nothing is written.
   - The Controller checks the season, the rank, "one open claim per kit" and the cooldown, then writes the claim as `reserved`, with the price and items as they were at that moment.
   - The request ID is the claim ID, so a resend replays the claim. A second click is a new command, so it meets `claim-pending`.
3. **Apply** on the node's game thread, in one frame (`KitClaimer.Apply`):
   1. If the claim's marker is already in the world, reply delivered with no charge.
   2. Check that the player is present, every item exists, and the inventory has room for the volume.
   3. Check the balance, then `MyBankingSystem.ChangeBalance(identity, -price)`.
   4. Add each item.
   5. Set the marker: script variable `heimdall.kit.<claimId>`, saved in the checkpoint.

   A failed add or marker removes the items already added and refunds, in the same frame (`delivery-failed-refunded`).
4. **Outcome.** The node posts `POST /v1/kits/claims/{claimId}/outcome {state, reason?}`:
   - `delivered`;
   - `cancelled` with `insufficient-credits`, `inventory-full`, `player-absent`, `unknown-item`, `delivery-failed-refunded`, `rolled-back` or `node-error`;
   - `rolled-back` (from the reconcile, below).

   The outcome is saved in `kit-outcomes.json` before it is posted, and re-posted until the Controller accepts or refuses it. Then the command's own outcome and reply follow.
5. **Reconcile after a restart.** `GET /v1/kits/reconcile` lists this node's claims from earlier sessions: the ones still `reserved`, and the ones `delivered` in the last 48 h. The node answers each from its loaded world:

   | Claim | Marker in the world | Answer |
   |---|---|---|
   | reserved | yes | `delivered` |
   | reserved | no | `cancelled` / `rolled-back` |
   | delivered | no | `rolled-back` |
   | delivered | yes | nothing to change |

   Markers older than 7 days are pruned at load.

**Why this is atomic.** The debit, the items and the marker change only the in-memory world, in one frame, and Keen's save takes a snapshot between frames. So a crash anywhere, including between the debit and the delivery, leaves the saved world with all three or none. With none, the reconcile releases the claim (no charge, no items, no cooldown). No double charge or double delivery is possible:
- the Controller holds one open claim per player and kit;
- the request ID is idempotent;
- the marker makes a re-apply a no-op.

Only `delivered` claims count for cooldowns. `cancelled` and `rolled-back` claims took nothing.

### The catalog (the L3 editor contract)

All operator routes:

| Route | What |
|---|---|
| `GET /v1/kits/catalog` | `{schema: "heimdall.kits.v1", catalogRevision, kits: [kit]}` |
| `PUT /v1/kits/catalog/{id}` | Body `{revision?, kit: draft}`. Omit `revision` to create (201); pass the revision you read to replace (200). A stale revision gets `409 kit-revision-conflict`. More than 64 kits gets `409 kit-catalog-full`. A bad field gets `400 invalid-field` with `field`. |
| `DELETE /v1/kits/catalog/{id}?revision=N` | Removes the kit; its claims stay in the log. |
| `GET /v1/kits/claims?subject=&kit=&before=&limit=` | The claims log, newest first, at most 500 per page. Each claim: `{claimId, kitId, kitRevision, subject, node, price, items, state, reason, createdUnixMs, resolvedUnixMs}`. |
| `POST /v1/kits/claims/{claimId}/resolve {state}` | Settles a `reserved` claim that no node ever answered: `cancelled` (reason `operator`) or `delivered`. |

`id` is `[a-z][a-z0-9-]{0,31}`. A draft (camelCase, unknown fields refused):

```json
{
  "title": "Winter Pack",
  "summary": "Ice, ingots and a drill.",
  "items": [{"item": "Ingot/Iron", "amount": 100}],
  "price": 5000,
  "cooldown": {"mode": "repeat", "seconds": 86400},
  "requiredRank": "player",
  "season": {
    "startUnixMs": 1797724800000, "endUnixMs": 1798934400000,
    "revealLeadSeconds": 259200, "graceSeconds": 86400, "yearly": true
  },
  "enabled": true,
  "iconPng": "<base64>",
  "prefab": null
}
```

| Field | Rule |
|---|---|
| `title` | 1–48 characters, no control or invisible characters, no leading or trailing space. |
| `summary` | Up to 200 characters, same rule. |
| `items` | 1–24 stacks of `Type/Subtype` (no `MyObjectBuilder_` prefix), 1–1,000,000 each, no repeats. The node refuses a claim with `unknown-item` if its game lacks the item. |
| `price` | Space Credits taken from the player's own account, 0 (free) to 10^12. |
| `cooldown` | `{"mode": "once"}`, or `{"mode": "repeat", "seconds": 0-31,536,000}`. Counted from the last delivered claim. |
| `requiredRank` | `player`, `moderator`, `admin` or `owner`: the minimum base level of the player's rank. Default `player`. |
| `season` | Optional. UTC Unix ms. `revealLeadSeconds` defaults to 3 days (shown "coming soon"), `graceSeconds` to 1 day (still claimable after the end); each at most 30 days. `yearly` repeats on the same UTC month, day and time (29 Feb is 28 Feb in a common year). |
| `enabled` | Default true. A disabled kit is hidden from everyone. |
| `iconPng` | Optional base64 PNG, at most 64x64 and 16 KiB. |
| `prefab` | Reserved: grid prefabs are not delivered yet, so it must be absent or null. |

**Season phases.** All boundaries are half-open, in UTC:

| Phase | From | Until | Claimable |
|---|---|---|---|
| hidden | | start − lead | no |
| coming-soon | start − lead | start | no |
| open | start | end | yes |
| grace | end | end + grace | yes |
| hidden | end + grace | | no |

A yearly window keeps its length. Its lead, length and grace together must fit in 330 days, and it has no occurrence before its first year.

**Suggested editor:**
- a list with an "Enabled" toggle;
- a form with the fields above, with a UTC date picker (show the operator's local time beside it);
- a preview of the phase "now";
- a claims tab filtered by player or kit, with "Settle" for `reserved` claims older than a few minutes.

Every catalog change is audited (`kits.edit`, `kits.delete`; actor `operator`).

### The player panel contract (L7)

- **The snapshot.** Slot `heimdall.kits.v1.catalog` = `Func<string steamId, IDictionary<string, object>>`, on the game thread. It never blocks and never calls the Controller. It returns:

  ```
  {schema: "heimdall.kits.v1", state: "ready" | "loading", revision, nowUnixMs, syncedAtUnixMs, balance, rank, kits: [tile]}
  ```

  - `loading` means the node has no sync for that player yet. It syncs within a few seconds; ask again.
  - `nowUnixMs` is the Controller's clock, carried forward.
  - `balance` is null when the node can't read it.
- **The icon.** Slot `heimdall.kits.v1.thumb` = `Func<string kitId, byte[]>`: a PNG of at most 64x64 and 16 KiB, or null.
- **A tile:**

  ```
  {id, revision, title, summary, items: [{item, amount}], price, cooldown, requiredRank, state, nextClaimAtUnixMs, season, hasIcon}
  ```

  - `state` is one of `available`, `unaffordable` (from the node's balance), `coming-soon`, `cooldown`, `claimed` (a once-only kit), `locked` (rank) or `pending` (a claim being delivered).
  - `season` is null, or `{state: "coming-soon" | "open" | "grace", opensAtUnixMs, closesAtUnixMs, claimableUntilUnixMs?}`.
  - Hidden and disabled kits are left out, and there are at most 40 tiles.
- **Claim** through invoke: `kits.claim` with `[kitId, revision]`, passing the tile's revision so a kit changed since the panel drew it is refused (`kit-changed`), never charged at a new price.
  - The callback's `status` is `ok` (delivered) or `failed` with `reason`: one of `kit-changed`, `unknown-kit`, `not-in-season`, `not-yet-open`, `rank-too-low`, `claim-pending`, `already-claimed`, `cooldown`, `insufficient-credits`, `inventory-full`, `player-absent`, `unknown-item`, `delivery-failed-refunded`, `controller-unreachable`, `busy`.
  - `text` is the player's sentence.
  - After any claim, read the snapshot again: the node re-syncs within a second.
- **Invoke guard.** An invoked name must parse back to itself (`invoke-name-mismatch` otherwise), and `kit` / `kits` are reserved plugin words.

### Node routes

| Route | What |
|---|---|
| `POST /v1/kits/sync {catalogRevision, players: [steamId]}` | At most 256 players. The reply is `{catalogRevision, nowUnixMs, catalog: [{id, revision, items, iconPng}] or null when unchanged, players: {steamId: {rank, base, kits: [tile]}}}`. The node syncs every 15 s while anyone is online, and at once after a claim or a new player. |
| `POST /v1/kits/claims` | Reserve. Replies `201 {state: "reserved", claim, replayed: false}`, `200 {... replayed: true}`, or `200 {state: "refused", reason, nextClaimAtUnixMs}`. |
| `POST /v1/kits/claims/{claimId}/outcome` | Only from the claim's own node. Allowed transitions: reserved → delivered or cancelled, and delivered → rolled-back. A resend of the same state is a no-op; anything else is `409 outcome-conflict`. |
| `GET /v1/kits/reconcile` | `{claims: [claim]}`: this node's claims from earlier sessions. |

**Audit.** Besides the command's own `kits.claim` row, the log gets one row per resolution: `kits.delivered`, `kits.cancelled` (the reason), `kits.rolled-back`. Each row has the target kit, the subject player, and the arguments `[claimId, price]`. The claims log keeps its newest 200,000 resolved claims; open claims are never pruned.

### Files

| Side | Files |
|---|---|
| Controller | `commands_kits.rs` (model, validation, seasons, player state); `commands_store_kits.rs` (v9 tables, reserve, outcome, reconcile, sync, log); `commands_http_kits.rs` (routes) |
| Plugin | `KitBook.cs` (engine-free: `KitClaimer`, `KitOutcomeBook`, `KitCatalog`); `CommandWorker.Kits.cs`; `CommandsPlugin.Kits.cs` (Keen glue, slots, lab verbs) |
| Tests | `commands_kits` and `commands_store` unit tests; `verification/HeimdallKitsTests.cs` |

## 18. PvE protection (L5-10)

Owner-approved 29 Nov 2026. Off by default.

**The rule.** Inside PvE, no player's thing damages another player's thing: characters, grids, blocks, turrets, hand weapons, ship guns, missiles and warheads, grinding (and so hacking), and collisions and ramming.
- **A player** is an identity bound to a Steam ID that Keen doesn't mark as an NPC. Everything else counts as NPC: pirates, NPC factions, and unowned or abandoned grids. NPCs may damage players, and players may damage, grind and salvage NPC and unowned things.
- **The same identity, or two players in the same faction,** stay vanilla.
- **Untouched:** anything with no player as its cause. That covers meteors, falls, voxels and deformation of the terrain, suffocation, low pressure, radiation and temperature. A hit whose attacker can't be resolved stays vanilla.
- **Where it counts:** the target's position decides. A turret outside a zone shooting into it is stopped, and a player inside a zone hitting something outside it isn't.

**The setting** (`PUT /v1/commands/settings/pve`, operator, audited as `settings.put`, no schema change):

```json
{
  "cluster": false,
  "nodes": ["alpha"],
  "zones": [{"id": "spawn", "name": "Spawn", "node": "beta", "enabled": true,
             "x": 1000.0, "y": 0.0, "z": -250.0, "radius": 500.0}],
  "turretFilter": true
}
```

| Field | Rule |
|---|---|
| `cluster` | The whole cluster is PvE |
| `nodes` | Up to 64 node names, PvE everywhere on that node |
| `zones` | Up to 64 spheres. `id` is `[a-z0-9_-]{1,32}` and unique in the cluster. `node` is the node it's on. `enabled` defaults to true. Coordinates are world metres (up to 10⁹), `radius` is 1 to 10⁷ m, and the edge counts as inside. `name` is up to 64 characters, for display |
| `turretFilter` | Default true. In PvE, a player's turret doesn't pick another player's character or grid as a target. The damage rule holds either way |

Unknown fields and out-of-range values are `400 invalid-settings`.

**What each node gets.** `GET /v1/commands/settings` from a node carries `pveHere`, the PvE that node enforces:
- `{schema: "heimdall.pve.v1", node, whole, scope, zones, turretFilter}`;
- `scope` is `off`, `cluster`, `node` or `zones`;
- `zones` holds only its own enabled zones.

The operator sees the stored `pve` and no `pveHere`.

**Status.** `GET /v1/pve/status?node=&x=&y=&z=` (operator or node) returns `{pve, scope, zone?, node}`.
- A node may ask only about itself, and `node` may be left out; naming another node is `403 wrong-node`.
- The operator must name the node: `400 invalid-node` otherwise.
- The position is all three coordinates or none (`400 invalid-position`). Without one, only the cluster and node scopes answer.

In game, the slot `heimdall.pve.v1.status` (`Func<double, double, double, string>`) answers `off`, `cluster`, `node` or `zone:<id>` for a world position on this node. It's for L7's panel badge.

**On the node** (`Heimdall.Native.Commands`):
- **The damage handler.** `MyDamageSystem.RegisterBeforeDamageHandler(10, …)` zeroes `info.Amount`.
  - Keen sorts handlers by ascending priority, so Destination's parked-character handler (priority 0) runs first. Both only ever lower a hit to 0, so the order changes nothing; it's proven live.
  - Keen can't unregister a handler, so it's registered once per process and does nothing while PvE is off.
- **Attribution,** from `info.AttackerId`. Keen's own call sites set it to:

  | Attacker | Its identity |
  |---|---|
  | A block (turret, gun, launcher, warhead, ship grinder or drill) | the block's `OwnerId`, else its grid's big owner |
  | A grid (collision) | its big owner |
  | A character | its identity (the ID module owner, so a parked or uncontrolled character still counts) |
  | A hand tool or hand gun (`IMyHandheldGunObject`) | its holder (`OwnerIdentityId`) |
  | A missile | its launcher, else the missile's owner. Keen passes the launcher's entity for missile hits. An entity closed in this frame is still resolved (a warhead's own blast). One already removed from the world can't be, so its hit stays vanilla: for example a missile landing after its launcher's grid was destroyed |
  | An identity ID passed directly | used as it is |

  Who owns the target, and when a weapon counts as its builder's rather than its owner's: section 22 (L9-01, L5-15).
- **The turret filter** is a postfix on `MyLargeTurretTargetingSystem.IsValidTarget(MyEntity)`, Keen's per-candidate test for large turrets. It only turns a yes into a no. It's installed on the same engine-fingerprint gate as the chat patch, and reported as `pve-patch`.
- **Cost.** With PvE off, the handler reads one field and returns.
  - With PvE on, it resolves two owners (dictionary lookups in Keen), checks the identity cache and does a distance test per zone.
  - The cache holds each identity's player flag and faction. It is cleared on any faction change, any player joining or leaving, each settings refresh, and after 60 s. Owners aren't cached, so an ownership change needs nothing.
  - The node reports `pve-stats` every 30 s while there are hits: hits, owners resolved, blocked, average and maximum ns per hit, and turret checks. Measured numbers are in `reports/L5-10.md`.
- **Events:** `pve-hook`, `pve-patch`, `pve-config` (each scope change, from and to), `pve-stats`.

**Not covered.** The custom turret controller and AI blocks use Keen's grid targeting (`MyGridTargeting`), which the filter doesn't patch, so they may still aim at a player in PvE. Their hits still do nothing.

| Side | Files |
|---|---|
| Controller | `commands_pve.rs` (setting, validation, `for_node`, `status`); `commands_settings.rs` (`pve` key); `commands_store.rs` (`pveHere`, `pve_status`); `commands_http.rs` (`/v1/pve/status`) |
| Plugin | `PveRules.cs` (engine-free: `PveSettings`, `PveIdentityCache`, `PveRules`, `PveStats`); `CommandsPlugin.Pve.cs` (handler, attribution, slot, lab verbs); `PvePatch.cs` (turret filter) |
| Tests | `commands_pve` unit tests; `commands_routes` `l5_10_pve_…`; `verification/HeimdallPveTests.cs`; live `verification/Test-PveLive.ps1` |

## 19. Panel switches from the Controller (L5-11)

The supervisor strips `HEIMDALL_*` environment variables, so on real installs the panel's Fix and Games switches come from the Controller's settings instead.

- **The setting.** L7's route `PUT /v1/panel/settings` stores the switches in `command_settings`, as `{"fixEnabled": bool, "gamesEnabled": bool, "spawn": {x, y, z} | null, "keepLimitHours": number | null}` (the last two from L7-07b): key `panel:<node>` for one server, and key `panel` for the cluster-wide default. There's no schema change.
- **What a node gets.** A node's `GET /v1/commands/settings` carries `panel`, taken from its own `panel:<node>` row, else the `panel` row, else no key (the plugin then uses its defaults). The value is served as stored, and an unreadable row is served as its raw text, so the plugin keeps its last good value. The operator's view has no `panel` key (`CommandStore::panel_for`).
- **On the node,** `PanelSettings.Parse` (in `Automation.cs`) reads the key:
  - a missing or null key gives the defaults, `fixEnabled: true` and `gamesEnabled: false`;
  - a missing field takes its default. A missing or null `spawn` or `keepLimitHours` means unset. `spawn` must be exactly `{x, y, z}` with three finite numbers; `keepLimitHours` must be a whole number from 0 to 168, and a stored value over 168 is read as 168 (L7-10);
  - a key that isn't an object, or a known field of the wrong shape keeps the last good value (all four fields together). A field this build doesn't know is ignored, so L7 can add fields without a Commands change (the defaults if there was none). A bad write never flips a switch, and the node reports `panel-settings-invalid` once;
  - a failed settings fetch keeps everything, as for every setting.
- **The slot.** `heimdall.commands.v1.panel` is a `Func<IDictionary<string, object>>`. Each call returns a fresh `{fixEnabled, gamesEnabled, spawn, keepLimitHours}`: the switches are bools, `spawn` is a `double[3]` or null, and `keepLimitHours` is a double or null. It's read-only, never throws, and gives the defaults before the first answer.
- **Change signal.** There's no push signal: read the slot when needed (it's a field read). The node reports `panel-settings` (from, to) on each change. Settings refresh on the worker's usual cycle.
- **Tests.** Offline in `verification/HeimdallPanelSettingsTests.cs` (missing key, good values, every bad shape, last-good chaining, the slot's shape), and the route test `l5_11_panel_switches_are_served_per_node_then_cluster_then_omitted` (node row, cluster row, neither, the operator's view, an unreadable row).

## 20. Retries after a 504 (L5-13)

A route answers `504 store-timeout` after 3 s, but its store work keeps running and may still commit. A client that retries must not be able to apply a write twice.

- **Node plugin.** It retries timeouts, 408, 429 and 5xx up to 3 times, with the same bytes. Every L5 write it sends lands once:
  - `authorize` and `outcome` replay by request ID;
  - a kit claim's ID is its request ID;
  - a kit outcome is a state machine on the claim;
  - presence and extensions replace the node's list;
  - each respawn event is audited under its own key (`respawn:` plus 32 hex digits, from all its fields and its node time, in `command_audit.request_id`). A resent or re-batched event therefore lands once.
- **Operator resolve** (`POST /v1/kits/claims/{claim}/resolve`). A resend of the same state returns the same claim, with no second change or audit row. A different state is still `409 outcome-conflict`.
- **Desktop and supervisor.** They don't retry; on `store-timeout`, re-read the state before trying again. Operator writes are keyed by their subject or setting, so a manual resend changes nothing more than a duplicate audit row. Kit catalog writes are revision-checked: a resend after a commit gets 409 or 404.
- **Proof:** the route test `l5_13_retried_money_and_item_writes_take_effect_once` forces each money and item route past the production deadline, then checks for exactly one effect. See `reports/L5-13.md`.

## 21. The node's outbox and stale reserves (L5-14)

**The outbox.** A write the Controller didn't acknowledge (all three tries uncertain) is kept in `commands-outbox.json`, next to the bridge credential.
- It is re-sent with its exact bytes on later passes and after a restart, until it's accepted or refused.
- After a failure, the next try waits 30 s.
- At most 512 entries, each kept 7 days at most. A dropped entry is reported as `outbox-dropped` (`why`: `full` or `expired`).
- Other events: `outbox-kept`, `outbox-sent`, `outbox-respawn-carried`.

What it carries:

| Write | How a resend is safe |
|---|---|
| Command outcomes (`POST /v1/commands/outcome`) | By request ID |
| A respawn report's unsent events | Carried into the next fresh report (its points are always current). Each event has its own audit key (section 20) |
| Kit outcomes | Already kept in `kit-outcomes.json` (section 17) |

**Not kept:** ban, mute and rank-change outcomes. Their outcome is what records them, and the node acts (and tells the admin) on that answer, so a late record would be a ban the node never applied.

**Stale reserves.** `GET /v1/kits/reconcile` also lists this node's own current-session claims that are still `reserved` 10 minutes (`STALE_RESERVE_MS`) after they were made, each marked `"stale": true`. This happens when the node gave up on the reserve's reply, or its outcome was lost.
- The node asks every 5 minutes, and answers each claim from its world marker:
  - marker present: `delivered`;
  - no marker: `cancelled`, reason `reserve-expired`. This releases the claim, so the player can claim again.
- A claim whose reserve reply the node is still handling is skipped (`in-flight`).
- The operator's resolve stays as the override.

## 22. After the security review (L5-15)

L9's review (`reports/L9-01.md`) found three things in Commands and PvE for L5. All three are fixed.

### PvE: who built it (L9-01 #9)

**The rule, in plain words:**
- **A block you hit** belongs to its owner.
  - A block with no owner (armor, or a block set to Nobody) belongs to the player who built it, as long as that player still owns at least one block on that grid.
  - Otherwise it belongs to the grid's main owners.
- **A weapon** (a turret, warhead, grinder, drill, missile, or a ship ramming) counts as its owner's.
  - When the weapon is owned by the very player it hits, it counts as its builder's instead. For a ramming ship, that's whoever built most of it.
  - A weapon owned by no one counts as no one's, so it's blocked (L9-01), unless the player it hits is its only main builder (L9-03: a tie isn't enough).
- **Giving a ship.** Use vanilla's grid transfer, which moves the builder too and which the receiver accepts. The ship is then fully the receiver's. A ship handed over by ownership alone still counts as the giver's against the receiver's things, unless the two share a faction.
- **Building on someone else's ship.** Inside PvE you can't, unless you share a faction with its owner (L5-15b, below). Armor that was welded there before stays its builder's while the builder owns a block there; giving those blocks to the ship's owner makes it theirs.

**What it closes:**

| Trick | Before | Now |
|---|---|---|
| Build a warhead or ram, hand its ownership to the victim, set it off or ram | "the victim's own": vanilla, so it did damage | the builder's: blocked |
| Weld a Nobody warhead onto the victim's grid | it resolved to the grid owner, the victim: did damage | the builder's: blocked |
| Weld more blocks onto the victim's grid than the victim owns there, then shoot or grind their armor | the welder was the only big owner, so the armor was "the attacker's own" | the armor is its builder's (the victim, who still owns blocks there): blocked |
| A tie in owned blocks | the grid counted as the attacker's own (L9-01) | the armor is its builder's: blocked |

**What stays vanilla:** your own weapon on your own things; a weapon built by your faction-mate; NPC-built weapons; voxels and meteors; and targets owned by no one, such as an armor-only grid nobody owns.

**How.**
- **The rules are engine-free, in `PveRules.cs`:**
  - `UnownedBlockIdentities(builtBy, gridOwners, bigOwners)`;
  - `WeaponIdentities(owner, builders, victims)`;
  - `MainBuilders`.
- **The node reads:**
  - `MySlimBlock.BuiltBy` for a target, plus the grid's `SmallOwners` (every identity owning a block) and `BigOwners`;
  - `MyCubeBlock.BuiltBy` for a weapon block (a missile uses its launcher's);
  - for a ramming grid, the builders of most of its blocks. These are counted once per grid and kept 10 s (`PveBuilderCache`, at most 256 grids, evicting the oldest), and only when the ram's owner is the player hit or no one.
- **A count that fails** (the grid changed on another thread) leaves the owner rule, as any handler error leaves the hit vanilla.
- **The turret filter is unchanged.** It may let a turret aim at a grid where its owner outnumbers the victim; the hits themselves still do nothing.

**Known limits:**
- A real gift moves the builder. If the receiver rams within 10 s of accepting it, the old builder may still be counted for those 10 s.
- The lab spawns its grids with every block built by their owner. Real grids record the welder of each block.

### One author can't crowd the command inbox (L9-01 #10)

`!` chat from players goes into one inbox shared by everyone (128 messages). Each author may now have at most 4 messages waiting, and a burst of 8 that refills at 1 per second. A person typing never hits this.

When a message is refused, the author is told "Too many commands at once…" and `chat-rate-limited` is reported (`why`: `queued` or `rate`, plus `dropped`). Both happen at most once per author per 10 s, so a flood can't flood the report either. The console isn't limited. The panel's own requests were already one open request per actor (section 16).

Engine-free: `ChatRateGate` in `CommandLine.cs`.

### The cooldown starts on accept (L9-01 #15)

See section 2: `Cooldowns.TryStart` checks and starts in one step when the command is accepted. `Release` gives the cooldown back when the command doesn't run. A release for an older start never clears a newer one. Internal jobs (the scheduler and votes) don't go through accept and have their own cooldowns (section 9).

### An OFFLINE-mode world is reported (L5-16, L9-05)

In a world whose `OnlineMode` is OFFLINE (its `Sandbox.sbc`, even when the server cfg says otherwise), Keen ranks every player Owner, so Keen's and mods' admin checks pass for anyone. Heimdall's own ranks come from the Controller and aren't affected, and the PvE build exemption ignores Keen admins there.

At session load the Commands plugin checks `MySession.OnlineMode`. When it is OFFLINE, the plugin:
- writes a loud line to the console and Keen log;
- reports `node-warning` (`code`: `world-offline-mode`) in its own report;
- posts it to the Controller.

**The Controller route:** `POST /v1/commands/node-warning` (node credential only; body `{code, detail}`; `code` from a fixed list, for now only `world-offline-mode`; `detail` at most 512 characters with no control characters).
- It records one audit row per node, session and code (`command` = `node.warning`), which the app's audit view shows.
- A resend answers `replayed`.
- If the Controller can't be reached, the post waits in the node's outbox (section 21).
- The plugin refuses nothing; L4's host refuses an offline cfg.

### Kit markers stay bounded (L9-02 #4)

Each delivered kit leaves one world variable, `heimdall.kit.<claimId>` = the delivery time, so a restart can tell "applied" from "never applied" (section 17).
- **Before:** the markers were pruned by age (7 days), and only once, at load. A world that never restarts kept every marker, and a busy week kept them all.
- **Now:** they're pruned at load and every hour, by age (7 days) and by count (the newest 4096 kept).
  - The count bound never removes a marker younger than **72 hours** (L9-03 HIGH). After a restart the Controller lists this node's delivered claims for 48 hours, and a delivered claim with no marker reconciles to `rolled-back`, which would let the kit be claimed again. So the cap is soft: on a server with more than 4096 claims in 72 hours the count grows past it, and `kits-markers` reports `overCap`.
  - Other variables, and markers whose value isn't a time, are left alone.
  - `kits-markers` is reported at load and whenever something is pruned.
- **Engine-free:** `KitClaimer.MarkersToPrune`. Tested with 90 days of 1,200 claims a day (108,000 in all) on one world that never restarts: at most 4,096 markers plus 2 other variables at any time. Also with L9's repro, 3,000 claims a day for 10 days and then a restart: none of the 6,000 delivered claims the Controller lists reconciles to `rolled-back` (with a 1-hour floor, 1,904 did).

### No building onto another player's grid in PvE (L5-15b, L9-03 #2)

Inside PvE scope, a player can't place blocks on, or weld a projection onto, a grid whose main owner is another player, unless they share a faction with that owner. This is the same spirit as "no grinding other players' grids". Before, a griefer could weld lights or armor onto someone's ship (walling in connectors, doors or thrusters), and the ship's owner couldn't remove it in PvE.
- **A grid's players** are its main owners, or, for a grid no one owns (an all-armor base), its main builders (L5-16).
- **Still allowed:**
  - your own grid (you are one of its main owners);
  - a faction-mate's grid;
  - NPC grids, and grids no one owns or built (derelicts with no builder);
  - anything outside PvE;
  - Keen admins, on an online world only. In an OFFLINE-mode world Keen ranks every player Owner, so that exemption let everyone build; it was found live in the L5-15 re-run and fixed in L5-16;
  - anything the server itself raises (scripts and mods), except a ship welder building a projection. There Keen names the welder's builder (`BuildInternal`'s `builtBy`), and that player is checked (L5-16).
- **The refused player is told:** "PvE area: you can't build on another player's grid unless you share a faction." The notice is sent at most once per 10 s, together with one `pve-build-refused` report line (player, identity, grid, owner, `how`: `place`, `area` or `projection`, `heldBack`).
- **How:** Heimdall prefixes on Keen's server-side build requests:
  - `MyCubeGrid.BuildBlocksRequest`;
  - `BuildBlocksAreaRequest`;
  - `PasteBlocksToGridServer_Implementation` (a clipboard paste onto a grid, L5-16);
  - `MyProjectorBase.BuildInternal`.

  They're reported as `pve-build-patch` (`installed:6`, with the two merge prefixes below). The requester is the event's network sender (`MyEventContext`), never a field of the request. A dropped request builds nothing and uses up nothing. The zone test uses the grid's position.
- **Engine-free:** `PveRules.BuildRefused`, `NoticeLimiter`. The lab verb `build <grid> <identity> <x> <y> <z>` raises the real request as a client.

**Merges (L5-15c, L9-03's side doors).** Two other ways added blocks to another player's grid without a build request:
- a new static block placed against someone's base, which Keen merges into it;
- a merge block docked onto someone's exposed merge block.

Inside PvE (either grid in scope), two grids now don't merge when both have players and any player on either side is neither a player on the other side nor in the same faction as one (L9-04).
- A grid's players are everyone who owns a block on it (main and minor owners, so a ship where Ada kept one light after giving the rest to Bo still counts Ada), or its main builders when no one owns any block (a lone armor block).
- The placed block stays a separate grid; merge blocks stay apart.
- NPC grids and unowned, unbuilt grids merge as before.
- **How:** prefixes on `MyCubeGrid.MergeGrid_Static` and `MergeGrid_MergeBlock`. They return null, which both of Keen's callers take as "not merged": `MyCubeGrid.DetectMerge` after a placement, and `MyShipMergeBlock.UpdateBeforeSimulation10`.
  - A merge has no network sender, so it's decided by the grids.
  - The players on both sides are told "PvE area: grids of players in different factions can't merge." at most once per 10 s per pair, with one `pve-merge-refused` report line.
- **Engine-free:** `PveMerge.Refused`.
- **Lab verbs:**
  - `merge-static <grid> <identity> <x> <y> <z>` places a one-block static grid and runs Keen's `DetectMerge`;
  - `merge-block <gridA> <gridB> <x> <y> <z>` calls Keen's `MergeGrid_MergeBlock`.
- **Closed in L5-16:** ship welders building another player's projection; paste onto a grid; all-armor bases. The lab verbs `weld-projection <projector> <identity>` and `paste <grid> <identity>` drive Keen's own methods.

### The forged-author check, live

The lab injection `chat-from` (`HEIMDALL_COMMANDS_LAB_INJECT` only; `text` = `<networkSender> <message>`) sets Keen's own event context with `MyEventContext.Set`, as its network layer does for a client's event, then raises the real chat handler. A message whose author isn't the sender is dropped (`chat-author-forged`); one whose author is the sender runs. Test-PveLive.ps1 checks this, the chat limit and the cooldown before its PvE sections.

| Side | Files |
|---|---|
| Plugin | `PveRules.cs`, `CommandsPlugin.Pve.cs` (attribution, lab verbs `give`, `builder`, `own`, `weigh`, spawn `armorBy=` and `extra=`); `CommandLine.cs` (`Cooldowns`, `ChatRateGate`); `CommandsPlugin.cs` (inbox, accept, execute); `CommandWorker.cs` (`CommandJob.CooldownUntil`); `KitBook.cs` and `CommandsPlugin.Kits.cs` (markers); `CommandsPlugin.SliceB.cs` (`chat-from`); `PvePatch.cs` (build prefixes) |
| Tests | `verification/HeimdallL515Tests.cs`; live `verification/Test-PveLive.ps1` (chat checks and section 8b) |


## 23. Welcome page and first-join tutorial (L5-18, 0.2.0)

The server side of the player panel's Welcome page and guided tour (POST-RELEASE §0b). L7 builds the panel pages and the client mod.

**The owner's switch.** The `join` setting has a new `welcome` key: `first` (the default), `every` or `off`. It says when the panel opens its Welcome page, which shows the message of the day (the owner's "Rules and welcome text") above the server-rules rows. Any value other than these three is refused (`invalid-settings`). An older stored `join` row that has no `welcome` key reads as `first`. In the app it is **Settings > Server rules > Welcome page in the player panel**. The chat MOTD on join (`join.motd`) is unchanged and separate, because players without the client mod only see chat.

**Keen's own MOTD.** While `welcome` is not `off`, the Commands plugin blanks Keen's `MessageOfTheDay` and `MessageOfTheDayUrl` in memory, so players don't see the text twice. Setting `off`, or unloading the plugin, puts the original back. **L5-18b (L9-13 #17):** the original can never be lost. Before the first blank, the plugin writes it to `keen-motd.txt` beside its other state files, and if that write fails nothing is blanked. Every 30 s while blanked, it reads Keen's cfg (`GetFilePath`). Only a blank that Heimdall caused is undone; the owner's own edits stand. While a world runs, Keen saves the cfg from memory (on every ban, and once for the dedicated ID), and memory is blank while Heimdall blanks it. So a blank cfg is Heimdall's when it is exactly what Keen's `Save` would write from memory now (made in a temp file to compare). Then the owner's text is put back and the cfg is saved again (`keen-motd-repaired`). A blank in any other form is the owner's: it stays blank, the sidecar is dropped and nothing more is held (`keen-motd-owner-blanked`). New non-blank text, in the cfg or set in memory, replaces the held original and the sidecar (`keen-motd-owner-changed`). One case can't be told apart: an owner who empties it by hand in Keen's own form (`<MessageOfTheDay />`) while a world runs gets it back. To empty it for good, set `welcome` to `off`, or edit the cfg while the server is stopped. With `welcome` `off`, nothing is blanked or held, so an owner's blank stays blank. After a crash, the next start finds the sidecar, which also holds the plugin's last heartbeat (every 30 s). A blank cfg written no later than 60 s after that heartbeat was Keen's save of Heimdall's blank, and the text is restored in memory and in the cfg. A blank written later was the owner's edit after the crash, and it stays (`keen-motd-recovered`, `restored` = `cfg`, `memory`, `owner-blank` or `kept`). The world save holds no MOTD. Keen reads the MOTD when it answers a respawn request (`MySpaceRespawnComponent.RespawnRequest_Implementation`, `MOTDData.Construct`), so blanking just the outgoing message would need a patch, and Heimdall patches nothing. This happens once the settings have loaded, so a player who joins in the first seconds after a start may still see Keen's text.

**First join, per cluster.** Each player has one row in `welcome.db` beside `authority.db`, kept apart from the authority schema chain (application id `HRWL`, schema 1).

| Route | Caller | Body / answer |
|---|---|---|
| `POST /v1/welcome/join` | node | `{steamId, joinId}` → `{schema: "heimdall.welcome.v1", firstJoin, steamId, firstSeenUnixMs, firstNode, lastSeenUnixMs, lastNode, joins, tutorial, tutorialUnixMs}` |
| `PUT /v1/welcome/players/{steamId}/tutorial` | node or operator | `{state: "new" \| "done" \| "never"}` → the row; 404 `unknown-player` before any join |
| `GET /v1/welcome/players/{steamId}` | node or operator | the row, or 404 `unknown-player` |

**L5-18b (L9-13 #15).** A node may read or change only a player whose last join it reported. Anyone else's is 403 `not-your-player`. The operator may touch any row.
| `DELETE /v1/welcome/players/{steamId}` | operator | forget the player; their next join is a first join again |

- `joinId` is 32 hex characters, and the plugin makes a new one per join.
- The first report for a Steam ID anywhere in the cluster answers `firstJoin: true`. A retry with the same `joinId` gets the same answer, so a lost reply never costs the welcome. Any later `joinId` answers `false`.
- A tutorial flag needs a join first, so no route creates a row except the join. The plugin holds a flag until its join is answered.
- **L5-18b (L9-13 #16):** at most 200,000 rows. When a new player arrives, players unseen for 400 days are forgotten first. If the database is still full, the player seen longest ago goes, and they get the Welcome page once more if they come back. A Steam ID with a leading zero is refused (400), so `007` and `7` can't be two rows.
- Players who joined before 0.2.0 have no row, so they get the Welcome page once on their first join after the upgrade.

**Slots for the panel** (`CommandsPlugin.Welcome.cs`). Both are safe to call on the game thread and never block.

- `heimdall.welcome.v1.state` = `Func<string, IDictionary<string, object>>`, Steam ID to snapshot. Returns null for a bad ID. Fields:
  - `schema` `heimdall.welcome.v1`;
  - `state` `loading | ready | unavailable`;
  - `mode`;
  - `showWelcome`: ready and (`every`, or `first` and firstJoin);
  - `firstJoin`;
  - `offerTutorial`: ready, firstJoin, and tutorial `new`;
  - `tutorial`;
  - `motd` (up to 1024 characters);
  - `firstSeenUnixMs`, `atUnixMs`.

  The plugin reports each join to the Controller and retries every 5 s. With no answer after 10 minutes, or with a refusal, the state is `unavailable` and shows nothing. Asking about a player this node has no join for (the plugin reloaded) reports one now, and the snapshot reads `loading`.
- `heimdall.welcome.v1.tutorial` = `Func<string, string, bool>`, Steam ID and `new | done | never`. Returns true when the change is queued. The plugin sends it until the Controller answers, and the newest change wins. Skip sends nothing; "Don't show again" sends `never`; finishing the tour sends `done`.

| Side | Files |
|---|---|
| Controller | `commands_welcome.rs` (store), `commands_http_welcome.rs` (routes), `commands_settings.rs` (`join.welcome`) |
| Plugin | `Welcome.cs` (engine-free rules and book), `CommandWorker.Welcome.cs`, `CommandsPlugin.Welcome.cs`, `Automation.cs` (`JoinWelcome`) |
| App | `desktop/src/app/settings.rs` (`RulesForm.welcome`), `ui/settings.slint` |
| Tests | `cargo test -p heimdall-controller --lib welcome`; `verification/HeimdallWelcomeTests.cs` (in `Test-Commands.ps1`; with `-Controller`, against the real routes) |


## 24. Staff tools in the panel, by rank (L5-19, 0.2.0)

**Server side built (L5-19, 1 Dec 2026; L5-20 closed L9-14 #6–#8 the same day; offline-proven, not yet run live).** The contract was agreed with L7 on 1 Dec 2026; L7 builds the Admin page. Where the build settled something the contract left open, 24.5 says so.

The Admin page is built from what the player's rank may do. Nothing is hard-coded in the panel. The list the panel gets is only for convenience: every run is checked again by Commands and the Controller.

### 24.1 Who decides

- **The Controller decides with `commands::decide`.** It is the same function `/v1/commands/authorize` uses. So a custom rank's `grants` and `denies`, the operator's `extensions` overrides (level, disabled), and `ext.*` plugin commands with `MinimumRank` all count.
- **New route `GET /v1/commands/capabilities/{steamId}`.** Node only. Extension commands are the calling node's own registrations, as in `authorize`. It answers:

  ```json
  {"schema": "heimdall.command-capabilities.v1", "subject": "7656...", "rank": "helper", "base": "player",
   "banned": false, "staff": true,
   "commands": [{"name": "kick", "level": "moderator", "targetsPlayer": true, "reason": "granted"}],
   "ranks": ["player", "helper"]}
  ```

  - `commands` lists only the commands `decide` allows (target `None`), in catalogue order, then `ext.*` by name.
  - `ranks` is what `!promote` and `!demote` could set, filtered by `rank_change`'s caller rules: below your own rank, and no grant you lack yourself. The target-specific rules (`no-change`, not a promotion or demotion) are left to the run.
  - A banned actor gets `commands: []`.
- **Custom ranks and targets (L5-22, from L2-30 #3).** A rank's target protection follows its level for the command it runs, not only its base.
  - Before L5-22, a rank based on player could never kick, mute or teleport anyone: every target's base was at least `player`, so the target always "outranked" it. That included the `helper` in the example above.
  - Now a command held through a grant runs at one step above the rank's base, capped at the command's own level. A player-based `helper` with `kick` or `mute` acts as a moderator for it. A moderator-based rank granted `ban` acts as an admin for `ban`.
  - The target is refused (`target-outranks`) when its base is at or above that level. It is also refused when it has the same base and may run the same command itself (a peer: helper to helper).
  - Built-in ranks and commands a rank holds through its base level are unchanged. Owners stay exempt.
- **Who sees the page.** `staff` is true when at least one allowed command has a level of `moderator` or higher. For an `ext.*` command that is the operator's override level, if any. So a custom player-based rank that grants `kick` sees the page with that one tool. Rank names never decide it.

### 24.2 Slot `heimdall.staff.v1.caps`: what the actor may run

`Func<string, IDictionary<string, object>>`: Steam ID in, snapshot out. It runs on the game thread, never blocks, and returns null for a bad ID. The plugin fetches the route above and caches one entry per actor.

- **Refresh.** An entry older than 30 s is fetched again on the next call, and the old one is served meanwhile. An actor's entry is dropped after any of their staff runs, and for everyone after a `promote` or `demote`.
- **Fields:**
  - `schema` `heimdall.staff.caps.v1`;
  - `state` `loading | ready | unavailable`. `unavailable` means no answer for 60 s, or a refusal, and the page then shows nothing;
  - `rank`, `base`;
  - `staff` (bool, see 24.1);
  - `ranks` (list of strings);
  - `atUnixMs`;
  - `commands`: a list with one dictionary per allowed command:

| Key | Type | Meaning |
|---|---|---|
| `name` | string | wire name: `kick`, `grids.delete`, `ext.panel.inspect` |
| `title` | string | the catalogue `summary` (plain words) |
| `usage` | string | the chat usage, for a tooltip |
| `level` | string | `player`, `moderator`, `admin` or `owner` (effective level) |
| `staff` | bool | level is moderator or higher |
| `runnable` | bool | `heimdall.staff.v1.run` accepts it (24.4). False for commands with their own page: `help`, `motd`, `players`, `vote`, `backup.*`, `kits.*` |
| `targetsPlayer` | bool | acts on another player. Target protection applies: an equal or higher rank is refused unless you are an owner (for a granted command, see 24.1) |
| `confirm` | bool | destructive: the panel must ask "Are you sure?" and send `confirmed: true`. A guard against slips only, not a safety check (24.5) |
| `args` | list | the form, in order (24.3). Empty means no arguments |

### 24.3 Argument kinds

Each `args` entry is `{name, kind, label, required, min?, max?, maxChars?, choices?}`. (Kind `item` replaces the earlier `itemType`.)

| `kind` | Panel control | Value sent | Server check |
|---|---|---|---|
| `player` | picker of players online in the cluster | Steam ID (string) | must be online on this node for `tp` and `give` (else `player-not-here`); the others accept any |
| `steamId` | the online picker plus a typed Steam ID (offline allowed) | Steam ID (string) | `CommandParser.IsSteamId` |
| `minutes` | number | integer | `min`..`max` |
| `reason` | one-line text | string | ≤ `maxChars` (200) |
| `text` | one-line text | string | ≤ `maxChars` (200) |
| `entity` | grid picker (from `ext.panel.playergrids` or `grids.list`), or a typed entity ID | integer as string | decimal `long` |
| `item` | pick from `choices` (owner list); optionally "Search all items" via `heimdall.staff.v1.items` | string `Type/Subtype` | must be a physical item definition in this world |
| `amount` | number | integer | `min`..`max` |
| `rank` | choice from caps `ranks` | string | `rank_change` again at run time |
| `choice` | fixed choices | one of `choices` | must be in `choices` |
| `words` | one-line text | string, split on spaces | chat's argument limits |

- In every text value, a quote, a backslash or a control character is refused (`invalid-arg`). The panel never builds chat text: Commands turns the named values into chat's argument list itself.

**Built-in forms.** This table lives in Commands (`StaffForms`), not in the Controller.

| Command | `args` | `confirm` |
|---|---|---|
| `kick` | `player`* , `reason` | yes |
| `ban` | `steamId`* , `reason` | yes |
| `unban` | `steamId`* | no |
| `mute` | `steamId`* , `minutes` (chat's bounds), `reason` | no |
| `unmute` | `steamId`* | no |
| `tp` | `player`* , `choice` `mode` = `to` (go to them) or `here` (bring them to you) | no |
| `grids.list` | `steamId` (optional owner) | no |
| `grids.stop` | `entity`* | no |
| `grids.delete` | `entity`* | yes |
| `say` | `text`* | no |
| `save` | — | no |
| `give` | `player`* , `item`* , `amount` (1..chat's max) | yes |
| `promote`, `demote` | `steamId`* , `rank` | yes |

\* required. `tp <x> <y> <z>` has no panel form.

- `commands` lists **every** command the rank may run, player ones included (`help`, `motd`, `vote`, `kits.*`, `backup.*`, with `runnable: false`). The panel's Commands page (its `!help`) draws from the same list.
- **Items for `give` (settled by L0: both).**
  - **The main picker** needs no typing. The `item` arg carries `choices`: the owner's list from a new settings key `staff` `{"giveItems": ["Component/SteelPlate", ...]}`. It holds up to 64 `Type/Subtype` ids that the Controller checks for shape, and entries the world doesn't define are dropped. The default is a short built-in set of common components, ingots and ores. `PUT /v1/commands/settings/staff` sets it until the app gets an editor (L3). The panel labels each id by its subtype split into words.
  - **Extra:** "Search all items", shown only if the panel's text input works. The panel searches with a third slot, `heimdall.staff.v1.items` = `Func<string, IList<IDictionary<string, object>>>`. It takes the typed text, is safe on the game thread, and never blocks: the definitions are indexed once at load. It returns up to 20 of the game's physical item definitions (components, ingots, ores, tools, bottles and so on, mods included) whose display name or subtype contains the text, ignoring case. Each is `{id: "Component/SteelPlate", name: "Steel Plate"}`, best match first. An empty or 1-character query returns an empty list, and a bad call returns null. `run` checks the `item` value again against the same index (`invalid-arg`).
- Groups (Moderation, Grids, Players, Server, Plugin commands) are worked out by the panel from the name, so caps has no group field. The four `ext.panel.*` staff commands are left out of Plugin commands.

**`ext.*` forms (SDK, L8).** `CommandInfo` gains two optional properties:

- `Args`: a list of `CommandArg {Name, Kind, Label, Required, Min, Max, MaxChars, Choices}` with the kinds above.
- `Confirm` (bool).

The node keeps them in its own registration and never sends them to the Controller, so `/v1/commands/extensions` does not change. When the first argument's kind is `player` or `steamId`, the command is `targetsPlayer`. The node then works out that Steam ID itself and sends it as the authorize `targetSubject`, on every path (chat, §16 invoke, staff), so `decide`'s target protection applies to plugin commands too (L5-20, see 24.5). A plugin with no `Args` gets one optional `words` argument and `confirm: false`. The four `ext.panel.*` staff commands from L7-05 get `Args` declared when L7 builds.

### 24.4 Slot `heimdall.staff.v1.run`: run one command

`Func<IDictionary<string, object>, bool>`, game thread. It returns false only when the queue is full or the plugin is unloading. The request:

| Key | Type | |
|---|---|---|
| `actorSteamId` | ulong | from the secure message's `sender`, never from the payload (as in §16) |
| `command` | string | a wire name |
| `args` | `IDictionary<string, object>` | arg name to value |
| `confirmed` | bool | required true for a `confirm` command |
| `callback` | `Action<IDictionary<string, object>>` | exactly one answer |

**How a run goes.** Commands takes the form from its own table, never from the client. It checks the `args` against that form and builds chat's argument list. Then it runs **the same path as §16 invoke**: the `InvokeBroker` queue (one open request per actor, at most 64 in all), the parser and its limits, the cooldown, the resolve, then `POST /v1/commands/authorize`. That is the same `decide`, the same target protection (with `targetSubject`) and the same audit row, with `origin: "panel-staff"`. Then the handler runs and the outcome is posted.

**The answer.** It has the same keys as §16: `requestId`, `status`, `text`, `reason`, `rank`, `cooldownSeconds`, plus `command`.

- `text` is always one plain sentence for the player:
  - for `ok` and `failed`, the command's own chat reply (for example "Kicked Bob.");
  - for `denied`, the reason in words (for example "Your rank can't do that." or "Bob's rank is equal to or above yours.").
- **New refusals**, each with `status` `refused`:
  - `not-runnable`: not in the built-in table and not `ext.*`;
  - `confirm-required`;
  - `invalid-arg`: the answer also has `arg`, the field's name;
  - `player-not-here`.
- Every other status and reason is §16's.

**After a run.** The actor's caps entry is dropped. After `promote` or `demote`, every entry is dropped.

### 24.5 As built (L5-19)

- **Route.** `GET /v1/commands/capabilities/{steamId}` answers 403 to the operator and 400 `invalid-subject` for anything but a Steam ID (`console`, `scheduler`, `vote`, a leading zero). The answer also carries `staff`. `ranks` is empty unless the actor may run `promote` or `demote`. `commands::capabilities` builds it from `decide`, and `commands::may_give_rank` is the caller half of `rank_change`, now shared by both.
- **Plugin commands and targets (L5-20, L9-14 #6).** In `authorize`, an `ext.*` command with a `targetSubject` counts as `targetsPlayer`, so a target of equal or higher rank is refused (`target-outranks`).
  - **The node works the target out itself, on every path:** chat (`!panel goto <id>`), the §16 invoke slot (the Admin page's Teleport button) and the staff slot. It reads the command's own declared form (`StaffForms.ExtensionTarget`), never anything the caller sends.
  - When the first declared field is `player` or `steamId`, the first argument is the target. A Steam ID is used as it is. For kind `player`, a name is looked up among the players online on this node.
  - A target that can't be worked out is refused before the Controller is asked: a name nobody online has, a name two players share, or a non-Steam-ID for kind `steamId`. So protection can't be dodged by naming the player another way.
  - So `ext.panel.goto` and `ext.panel.playergrids` are protected from chat, the Teleport button and the staff page alike. A plugin command with no declared form (one optional `words` field) names no target, so it has no target protection: a plugin that acts on a player should declare `Args`.
  - The §16 invoke slot still never passes a caller's `targetSubject` through, and an `origin` of `panel-staff` there becomes `sdk`. Staff runs go through `InvokeBroker.OfferStaff`, which only Commands' own slot reaches.
- **`confirm` is a guard against slips, not a safety check (L9-14 #8).** `confirmed` comes from the client, so a modified client can skip the "Are you sure?" dialog. Nothing relies on it for safety: every run, destructive or not, is still decided by the Controller's `decide` for that actor (rank, grants, target protection) and written to the audit log with `origin=panel-staff`.
- **`staff.giveItems` is a picker, not a limit (L9-14 #7).** The list only chooses which items the `give` form offers first. A rank allowed to run `give` can give **any** item this world defines: through "Search all items", or with `!give` in chat, as before. The run checks only that the item exists here and that the amount is in range. To keep a rank from giving items, don't grant it `give`. `give` has no target protection, so staff can give items to themselves, as with chat `!give`.
- **`staff` setting.** `PUT /v1/commands/settings/staff` `{"giveItems": [...]}`: at most 64 ids. Each id is `Type/Subtype` made of `[A-Za-z0-9_.-]`, with a type that starts with a letter, at most 96 characters, and no spaces. Duplicates are dropped and the owner's order is kept. The default is 30 common components, ingots and ores. It is served in `GET /v1/commands/settings` as `staff`. The node drops ids its world does not define. An older Controller with no `staff` key gets the same built-in list.
- **Caps cache.** An entry older than 30 s is fetched again while the old answer is served. After a run, the actor's entry is marked stale, not deleted, so the page keeps its tools while the refresh is in flight; after `promote` or `demote`, every entry is. A refusal from the Controller, or no first answer within 60 s, gives `unavailable`, and `commands` is empty. At most 256 actors are cached, least recently read first out.
- **Checks the contract left open:**
  - `player-not-here` applies to every `player` field, so `kick` too. `steamId` fields accept anyone.
  - Plugin forms are positional: an empty optional field followed by a filled one is `invalid-arg` (on the empty one). `mute` is the one built-in exception, because chat reads a missing minutes value as "until lifted".
  - Without minutes, a `mute` reason that starts with a number is `invalid-arg` `reason`, because chat would read that number as minutes.
  - `words` splits on spaces and must be a form's last field. A run may carry at most 16 words in all (chat's limit).
  - Unknown keys in `args` are `invalid-arg`, with that key as `arg`.
  - A refusal before the Controller is asked answers at once, with `requestId` `""` and, for `invalid-arg`, `arg`.
  - `actorSteamId` may be a `ulong` or a decimal string.
  - **Status of the first answer (L5-21, found live by L7).** Commands the Controller commits itself answer `ok` when committed, or `failed` with reason `not-committed`: `ban`, `unban`, `mute`, `unmute`, `promote`, `demote`. Commands whose first reply only says they started answer `ok` with the step as `reason`: `save` and `vote.restart` (`started`), `grids.delete` (`archiving`). The confirmation follows later as a chat line. Before this, all of these reached the panel (and any §16 invoke caller) as `failed`, even when they worked. A plugin handler that times out answers `failed` / `handler-timeout`.
- **Plain words for `denied`** (`StaffForms.DeniedText`):
  - `rank-too-low`, `denied-by-rank`: "Your rank can't do that."
  - `target-outranks`: "Bob's rank is equal to or above yours."
  - `actor-banned`, `disabled-by-operator`: each has its own sentence.
  - The rank-change reasons (`rank-above-caller`, `owner-by-operator-only`, `no-change`, `not-a-promotion`, `not-a-demotion`, `already-highest`, `already-lowest`, `unknown-rank`): one sentence each.
  - Anything else: "Not allowed."
- **SDK.**
  - `CommandInfo.Args` (`IList<CommandArg>`) and `CommandInfo.Confirm` are sent to Commands as plain values (`args`, `confirm`) and are never posted to the Controller.
  - A declaration that breaks a rule is ignored as a whole, and the command keeps the default form: one optional `words` field.
  - The rules: at most 8 fields; names `[a-z][a-zA-Z0-9]{0,23}`, unique; a known kind; a label of 1 to 48 characters; `min` and `max` only on `minutes` and `amount`; `maxChars` 1 to 200 only on the text kinds; `choices` exactly when the kind is `choice`, 1 to 32 single words; `words` last.
- **Item search.** The order is: exact display name, exact subtype, name prefix, subtype prefix, then contained in the name, then in the subtype. Ties are sorted by name.

**Files (as built).**
- Controller: `commands.rs` (`capabilities`, `may_give_rank`), `commands_store.rs` (`capabilities`, the extension target), `commands_ext.rs` (`Registry::of_node`), `commands_http.rs` (the route), `commands_settings.rs` (`staff`).
- Commands: `StaffForms.cs` (the table, checks and words), `StaffBook.cs` (`StaffItems`, `StaffBook`, `StaffCaps`), `CommandWorker.Staff.cs` (the fetch), `CommandsPlugin.Staff.cs` (the three slots), `InvokeBroker.cs` (`OfferStaff`), `SdkHost.cs` (declared forms), `Automation.cs` (`GiveItems`).
- SDK: `CommandArg`, `CommandInfo.Args`, `CommandInfo.Confirm`.
- Tests: Rust `capabilities_follow_decide`, `staff_give_items_are_checked_and_deduplicated`, and the route test `l5_19_capabilities_follow_decide_and_plugin_targets_are_protected`; C# `verification/HeimdallStaffTests.cs`.

**Files (planned, superseded by the list above).** Controller: `commands_http.rs` (capabilities route), `commands.rs` (a `capabilities` helper with tests). Commands: `StaffForms.cs` (engine-free table and checks), `CommandsPlugin.Staff.cs` (slots and cache), `InvokeBroker.cs` (a second allow-list for `origin` `panel-staff`). SDK: `CommandArg`, `CommandInfo.Args` and `CommandInfo.Confirm`. Tests: Rust `capabilities_follow_decide` (custom grant and deny, a disabled extension, banned), and `verification/HeimdallStaffTests.cs` (forms, every refusal, confirm, the plain-words map; with `-Controller`, against the real route).

## 25. Concealed grids (L5-23, with L4's concealment)

L4's concealment plugin publishes the in-process slot `heimdall.conceal.v1` (`docs/CONCEALMENT.md` §5.1). These are Commands' call sites, as agreed in CONCEALMENT.md §5.2. `ConcealSlot.cs` wraps the slot.

- **No slot, no change.** Commands reads the slot again on every use, because plugin load order varies. When it is absent (concealment off or not loaded), every command behaves exactly as before.
- **`!grids list`** marks each concealed grid `concealed` and adds a count to the first line ("12 grid(s), 3 concealed"). It reads `isConcealed` only and never reveals. The outcome detail gains `;concealed=<n>` when the slot is present.
- **`!grids stop`** on a concealed grid answers "<name> is already stopped (concealed).", status `ok`, detail `already-stopped-concealed;grid=<id>`. It does not reveal: a concealed group is already at rest.
- **`!grids delete`** takes a lease **without reveal** on the grid's group (holder `commands`, reason `grids-delete`) before it calls the archiver. The lease is `Extensions.DeadlineSeconds` + 60 s (360 s), so it outlasts the archive deadline. It is released on a refusal, on the archive timeout and after the grids close (closing the grids ends it anyway). A leased group never conceals, so the archive and the close see the group as it is. If the slot is present but the lease is refused (token 0), nothing is deleted: "Concealment could not hold that grid group; nothing was deleted.", reason `conceal-lease-failed`. Audit lines: `conceal-leased` (with `concealed` true or false at the time) and `conceal-released`.
- **`!tp`** is an instant arrival. Just before placing the character, it calls `revealNear` at the destination with the plugin's `revealDistance`. While that is still 0 (the plugin has not read the world), it skips the reveal: nothing conceals in the first minutes after a start. Refusals (in a seat, no character) come first and reveal nothing.
- **The staff page** runs the same commands through `heimdall.staff.v1.run`, so its stop, delete and list forms follow the same rules.
- **Not in Commands:** `ext.panel.inspect` (read `isConcealed` only) and `!panel goto` (`revealNear` before placement) live in the panel plugin (L7).
- **No player command reaches the slot.** Only the call sites above use it, and only `!tp` reveals.

Tests: `verification/HeimdallConcealSlotTests.cs` (14 checks in `Test-Commands.ps1`, with fake delegates of the slot's exact types). **Offline only;** the live checks are in `reports/L5-23.md`.
