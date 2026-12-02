# Heimdall Rust workspace

The workspace pins Rust 1.100.0. The first binary is `heimdall-host`.
Its `inspect` command canonicalizes a native dedicated-server installation
and a separate writable instance. It locates the native executable and
instance config, rejects overlapping roots and refuses files that resolve
outside their declared root. The Windows lab supervisor loads a versioned
instance spec, starts the native server, and verifies the selected world
through the engine log and authenticated loopback status. It observes a
completed save snapshot and a changed checkpoint before requesting shutdown.

## Build and verify

Install Rust with rustup (`rust-toolchain.toml` pins the version). From the
repository root in PowerShell:

```powershell
$cargo = 'cargo'
$manifest = 'heimdall/rust/Cargo.toml'
& $cargo fmt --manifest-path $manifest --all --check
& $cargo clippy --manifest-path $manifest --workspace --all-targets --locked -- -D warnings
& $cargo test --manifest-path $manifest --workspace --locked
& $cargo build --manifest-path $manifest --workspace --release --locked
```

Run the built command against a native lab instance:

```powershell
& "$env:CARGO_TARGET_DIR/release/heimdall-host.exe" inspect '.tmp/direct-native-api-04/runtime' '.tmp/direct-native-api-04/instance'
```

Run the lifecycle verifier on a fresh private copy:

```powershell
& verification/Test-RustHost.ps1 -RunName <fresh-name> -HostBinary "$env:CARGO_TARGET_DIR/release/heimdall-host.exe"
```

The version 1 spec names the node, native install, writable instance and
expected world. Relative install and instance roots are resolved against the
spec file. The world path is relative to the instance.

```toml
schema = 1
node_id = "native-lab"
install = "runtime"
instance = "instance"
world = "Saves/Green Station"
```

`check` validates this spec and the native config. `run` owns the child until
shutdown. In a separate terminal, `status` queries the recorded Windows child
identity and `stop` queues a local request for the owning supervisor. The
cfg's game bind (`IP`) may be any IPv4 address the server can listen on:
`0.0.0.0` (every network card, so players can join from other PCs; what
Start-Heimdall's `-Public` writes) or `127.0.0.1` (this PC only, the default).
The native API must be enabled and bound to `RemoteApiIP` `127.0.0.1`, since
it runs admin commands; anything else is refused (L4-23). The Steam, game and
native API ports must be distinct. The native API key stays in the dedicated
configuration.

The cfg's `<SessionSettings><OnlineMode>` must be exactly `PUBLIC`, `PRIVATE`
or `FRIENDS`. Anything else is refused, including a missing `OnlineMode` or
`SessionSettings`, because Keen's default is `OFFLINE`, and Keen treats every
connection in an offline world as Owner (admin menu, spawn, delete). The message
reads "Offline mode gives every player full admin powers. Set OnlineMode to
PUBLIC, PRIVATE or FRIENDS", followed by the cfg's path and what it holds. A lab
spec can set `allow_offline = true` to run one anyway. The verification scripts
that boot offline worlds through the host set it.

A spec without `runtime_root` runs Keen straight from its install, whose code
files are not sealed. `supervise` prints
`warning=no-runtime-seal node=<node>` for each such instance at start.
Start-Heimdall's servers always have `runtime_root`.

`check-set <spec> ...` also checks a group for duplicate node IDs and ports,
and for writable roots that intersect another node's instance or install.
Shared read-only installs are allowed. The check does not reserve the ports.

`heimdall-supervisor.active` reserves the instance. A normal verified stop
clears it. A crash or ambiguous stop leaves it held. `status` inspects PID,
creation time and executable path, without clearing the reservation or
adopting a process. A process may also exist while the instance is unreserved
if it was started outside Heimdall. Use R02 in the
execution backlog for recovery and multi-instance work.

`health` checks the recorded child identity and authenticated native readiness.
The two-node verifier checks both copied worlds, restarts alpha while beta
continues on its original process, and saves beta independently.

```powershell
& verification/Test-RustHostIsolation.ps1 -RunName <fresh-name> -HostBinary "$env:CARGO_TARGET_DIR/release/heimdall-host.exe"
```

### Multi-instance supervisor

`supervise <supervisor.toml>` runs N instance specs under one process. Each
instance has its own worker thread and lifecycle: `idle`, `started`,
`loading`, `ready`, `saving`, `stopping`, `exited` and `faulted`. Operations
on one instance are serialized on its worker. `ctl <supervisor.toml>
status|start|stop|restart [node]` and `ctl … shutdown` talk to it over a
loopback port. Each request carries a 256-bit token that the supervisor
writes to `<state_dir>/control.json` (`{port, pid, token}`, plus `api` with
the `[api] listen` address when the HTTP operator API is on).
`<state_dir>/status.json` holds the
latest snapshot. `check-supervisor` validates a config without starting
anything.

```toml
schema = 1
state_dir = "state"
control_port = 27390
run_retention = 10            # heimdall-run-* directories kept per instance

[timeouts]                    # seconds
ready_seconds = 120
save_seconds = 60
stop_seconds = 60

[restart]                     # crash restart: bounded exponential backoff
on_crash = true
backoff_initial_seconds = 10  # n-th crash in the window waits initial·2^(n-1)
backoff_max_seconds = 300
crash_window_seconds = 900
crash_limit = 3               # this many crashes in the window → faulted
announce_seconds = [30, 10]   # countdown said before an operator or vote restart
announce_message = "Server restart in {time}. The world will be saved first."
act_on_votes = true           # act on the Controller's !vote restart request

[watchdog]                    # tick watchdog
mode = "warn"                 # off | warn | restart
tick_timeout_seconds = 60
interval_seconds = 5

[logs]                        # optional
dir = "logs"                  # rotate each live *.log here; incidents in logs/incidents
max_kb = 10240                # rotate past this size (also each boot's stdout/stderr)
keep = 3                      # rotated copies kept: name.1.log … name.3.log

[[instance]]
spec = "alpha/instance.toml"

[[instance]]
spec = "beta/instance.toml"
watchdog_mode = "restart"     # per-instance override
[instance.schedule]           # scheduled restart with chat countdown
every_seconds = 21600         # after each ready; and/or daily_utc = ["04:00"]
countdown_seconds = [600, 300, 60, 10]
message = "Server restart in {time}. The world will be saved first."
```

The child is started suspended inside a Windows Job Object and resumed only
after it is assigned to the job. The job sets
`DIE_ON_UNHANDLED_EXCEPTION`. It deliberately does **not** set
`KILL_ON_JOB_CLOSE`: if the supervisor dies, Keen keeps running and the
reservation stays held. A restarted supervisor adopts the child after
re-checking its PID, creation time and image path. The watchdog uses two
signals. One is the simulation clock (`TotalTime` from `GET /v1/server`),
which advances only when the game thread ticks. The other is whether the
Remote API answers at all. Keen serves `/v1/server` from its HTTP thread, so
an answered request alone does not prove the game thread is alive. A hung
game thread cannot save, so in `restart` mode the job is terminated and the
event counts as a crash. Scheduled restarts announce the countdown through
`POST /v1/session/chat`, then run the verified save and stop, then relaunch.

**Backup before a scheduled restart (0.2.0, `heimdall/docs/BACKUP-SCHEDULES.md` §4).**
With `[bridge]`, when a **scheduled** restart's countdown starts (its first
announcement, or the restart itself with no countdown), the supervisor reads
the server's effective `beforeRestart` (`GET /v1/backup/settings?node=`). If it
is on, it calls `POST /v1/backup/capture-all?node=<node>&trigger=before-restart&wait=<s>`
with `wait` = the time left until the restart (at most 300 s) and a client
timeout of `wait + 10` s. This runs on its own thread: **it never blocks or
delays the restart**, which runs at its time whatever the backup does. Operator,
vote and update restarts never back up first. One line is logged when the
outcome arrives, `event=restart-backup outcome=<succeeded|failed|timeout|skipped|error> job=<id or -> detail="…"`,
and `status.json` shows it as `last_restart_backup` (`outcome`, `job`,
`detail`, `at_unix`). `skipped` covers `beforeRestart` off, `capture-all-running`,
`backup-plugin-absent`, no `[bridge]`, and a Controller without the routes;
`timeout` covers a job still running when the wait ran out; `error` covers a
Controller that is down or refuses.

**View and sync distance (0.2.0, L4-27).** The owner sets both per server or
for the whole cluster in the app, which the Controller stores with a revision
and an audit (`GET/PUT /v1/world/distance[?node=]`, `GET /v1/world/distance/audit`).
A server's own value wins over the cluster value; with neither, Heimdall writes
nothing and the server keeps the values in its own files. View distance is
1,000–50,000 m and sync distance 1,000–20,000 m (whole metres). Saving warns,
without refusing, above 20,000 m view or 10,000 m sync, or when sync is larger
than view. A change takes effect at the server's **next start**. With
`[bridge]`, just before each start the supervisor reads the effective value
(`GET /v1/world/distance?node=`) and writes `<ViewDistance>` and
`<SyncDistance>` into the server's cfg `<SessionSettings>` and into the world's
`<Settings>` in `Sandbox_config.sbc` and `Sandbox.sbc`. Keen loads a world with
the world's own settings, so the cfg alone would not change a saved world.
Nothing else in those files changes. A file is rewritten (atomically) only when
a value differs. It logs `event=distance-<applied|unchanged|kept|failed|skipped> view=… sync=… source=… files=… detail=…`
and reports it to the Controller (`applied` in the `GET ?node=` answer).
`status.json` shows it as `distance`. **A start is never held:** with no
Controller answer (`skipped`) the files are left as they are, and a file the
host can't edit (`failed`, named in `detail`) is left as it is while the
others are written. The panel's **Server rules** page shows both values the
server is running with.

With `[bridge]`, every Keen boot is enrolled with the Controller
(`heimdall/BRIDGE-CHANNEL.md`). Enrollment fails closed: if it fails, Keen
still starts, but without a bridge file, and `status.json` shows
`bridge = "unavailable: <reason>"`.

```toml
[bridge]
controller = "127.0.0.1:27380"        # loopback Controller listener
operator_token_file = "operator.token" # relative to supervisor.toml; read at each launch

[[instance]]
spec = "alpha/instance.toml"
world_id = "0000000000000000000000000000a4a4"  # optional; else SHA-1("heimdall-world\n<node>\n<world name>")[..16]
```

This follows `heimdall/BRIDGE-CHANNEL.md` §Host integration.

**Enrollment.** At each launch the supervisor mints a fresh, never-reused
128-bit boot session and calls `POST /v1/nodes/enroll` with
`{node, world, session}`. `node` must be canonical lowercase `[a-z0-9_-]`. A
lost reply, a timeout or `409 session-already-enrolled` is answered with a
**new** session, never a retry of the same one, for four sessions at most. A
busy Controller (no answer, `503`, or `504` when its store write outlasts the
request) gets a pause of 1, 2, then 4 s before the next session. Any other
refusal fails closed at once.

**File.** The reply is written as `heimdall.bridge-credential.v1` to
`<instance root>\heimdall\bridge-credential.json`:
- fields: `controller`, `cluster`, `node`, `world`, `session`, `sequence`, `credential`;
- UTF-8 without BOM, at most 4 KiB, written atomically;
- with its own protected DACL: full control for the supervisor's account and `SYSTEM`, nothing inherited.

**Plugin pointer.** The plugin finds the file through
**`HEIMDALL_BRIDGE_FILE`** on the Keen process: a plain drive path, without
the `\\?\` prefix.

**Lifetime.** The file is deleted when that boot ends, whether by a clean
stop, a crash or a kill. An adopted boot keeps its existing enrollment and
file and is never re-enrolled. `status.json` also reports `started_unix`
(the Keen process's creation time, for uptime) and `atlas_host`, which comes
from an optional per-instance `atlas_host = "<id>"` in `supervisor.toml`.

Jobs are named `Local\Heimdall-<node>-<run>`. The child inherits a
query-only handle to its own job, which keeps the name alive while Keen
runs, so a restarted supervisor reopens the job and keeps Job Object
control of an adopted child.

**Logs.** Rotation is copy-then-truncate, every 5 s. That is safe only
because every writer appends: `heimdall-host launch <log> <program> [args…]`
starts a program with no console window (`CREATE_NO_WINDOW`, breaking away
from the caller's job where allowed), stdin closed, stdout and stderr opened
append-only on `<log>`, and prints `pid=<n>`. Start-Heimdall starts the
Controller, the supervisor and the desktop that way. Each Keen boot's
`stdout.txt` and `stderr.txt` are append-only too, and are capped with the same
limits. Without `[logs]`, nothing under a log folder is rotated, but each
boot's stdout and stderr are still capped at 10 MB × 3.

**Restarts are announced.** Every restart the supervisor starts itself is
said in chat first, then the world is saved: a schedule (`countdown_seconds`),
an update roll, an operator restart of a **ready** server (app, API or `ctl`,
using `[restart] announce_seconds`), and a passed `!vote restart`. A restart
already armed sooner is kept. If a late tick finds a restart due with nothing
said yet, it says the shortest mark and waits that long. Crash and watchdog
restarts are not announced (the game is gone or hung). With `[bridge]` and
`act_on_votes`, the supervisor polls L5's `GET /v1/commands/restart-request`
every 5 s: a request for a ready server arms an announced restart (event
`vote-restart-accepted`), one older than the server's current boot is already
done, and each is then cleared with `DELETE`.

**Restart lobby (L1-11).** With `[bridge]`, the supervisor tells the Controller about each server's boot. It sends `POST /v1/lobby/nodes/{node}/lifecycle` with `{"event", "boot"}` and the operator bearer. `boot` is the run folder name.
- `ready`: when the server reaches Ready (launch or adoption).
- `crashed`: an unexpected exit, a watchdog kill or a load timeout.
- `down`: a planned stop that is not followed by a restart.
- These three are best effort and sent in order on one thread per server, so a slow Controller never holds the worker.
- `draining`: when an announced countdown reaches 0, **before** the save. The reply `{"players", "waitSeconds"}` (`wait_seconds` is also accepted) is capped at 20 s. The supervisor then polls `GET /v1/lobby/nodes/{node}/drain` every second until `{"done":true}` or the wait runs out, and only then saves and stops. Any failure, or a 404 (lobby or player transfer off), means nothing to wait for. Logged as `event=lobby-draining players=… wait_seconds=… done=… waited_ms=…`.

**Incidents.** When an instance faults (crash loop, interrupted run, failed
adoption, held lock, configuration error), the supervisor writes
`<logs dir or state_dir>/incidents/<UTC yyyyMMdd-HHmmss>-<node>.md`. It
covers, in plain words: what happened, the last 25 lines of Keen's log, the
last lines of the boot's stderr and stdout, and what to do. `status.incident`
holds its path. An operator `start` that acknowledges the fault clears it.

### Atlas sun

The Controller's Atlas view can show one sun for the whole cluster (`--atlas-sun`, and `--lobby-sun` for an Atlas lobby). This used to come only from the lab Probe plugin; the deployed **Backup** plugin now produces it (`SunReport.cs`).

- **Supervisor:** with `sun_world = '<id>'` (top level, or per instance to override), every server with the `backup` plugin gets `HEIMDALL_BACKUP_SUN=<instance>\heimdall\sun.json` and `HEIMDALL_BACKUP_SUN_WORLD=<id>`. The ID is 1-64 of `[A-Za-z0-9_-]`, checked at load.
- **Plugin:** every 5 s it reads `MySector.SunProperties.SunDirectionNormalized` on the game thread and replaces `sun.json` off it with `{"worldId","observedAtUnixMs","direction":[x,y,z]}`. The Controller accepts it only when `worldId` matches the plan's world (or the lobby's) and the direction is a unit vector.
- **Start-Heimdall**, at every start, so existing installs get it too:
  - it adds `sun_world = '<cluster ID>'` to `supervisor.toml` and gives `sector-plan.json` the world `{"id": <cluster ID>, "name": <world name>}` if they lack them;
  - with more than one server, it passes `--atlas-sun` with the first server's `sun.json`;
  - if the owner writes `data\atlas-lobby.json` (`{"worldId","name","host":"<server>",...}`), it also passes `--atlas-lobby` and `--lobby-sun` with that server's `sun.json`, and sets that server's own `sun_world` to the lobby's world ID.

### CPU planner (cores and priority)

Off by default: Windows schedules every server, as Keen's default does. `[cpu] planner = "cpu-sets"` turns it on (`host/src/cpu.rs`):

- **Topology** from `GetLogicalProcessorInformationEx`: physical cores and SMT siblings, L3 (CCD) groups, NUMA nodes. CPU Set IDs from `GetSystemCpuSetInformation`.
- **Reserve:** the first `reserve_cores` (default 1) physical cores, both siblings, are left to Windows, the Controller and the supervisor. Asking for more than the PC has leaves one core for servers, with a warning.
- **Placement:**
  - Each server gets its own physical cores (both siblings), so no two servers' game threads share a core.
  - Servers are spread over the L3 groups in proportion to their cores, and each server stays inside one group.
  - The plan depends only on the topology, the instance order and the settings, so a restarted server gets the same cores.
- **Overcommit:** more servers than free cores means the first servers get one core each, the rest are `shared` (any free core), and `event=cpu-plan-warning` says so.
- **Apply:**
  - `cpu-sets` uses `SetProcessDefaultCpuSets`: a preference Windows can still override under pressure.
  - `affinity` uses `SetProcessAffinityMask`: a hard mask, opt-in, one processor group only.
  - `priority-only` sets only the priority class by role, with no CPU Sets and no reserved cores, so Windows still picks the cores. It exists to measure which half of the planner helps.
  - Priority class comes from the instance's `role`: `home` and `sector` are Above Normal, `lobby` and `standalone` (the default) are Normal. An optional `priority` overrides it with `below-normal`, `normal` or `above-normal`; High and Realtime are refused by the config parser.
  - It is applied after every launch and every adoption, logged as `event=cpu-applied plan="cores 1-4 (threads 2-9), above-normal"`, or `cpu-apply-failed` with the reason.
- **Reversible:** turn it off and restart a server; a new process starts with no CPU Sets and Normal priority.
- **Status** (`/v1/status`, `status.json`, `ctl status`):
  - `cpu` holds `{mode, role, priority, cores, threads, shared, summary, applied, error}`, or `null` when the planner is off.
  - `cpu_percent` is the Keen process's CPU use over the last watchdog interval, as a percent of the whole PC.
  - At the top level of the status, `cpu_plan` holds `{mode, available, topology, physical_cores, logical_processors, l3_groups, numa_nodes, reserved_cores, overcommitted, warnings}`. It describes the PC even when the planner is off, for a banner in the desktop.
  - `sim_speed` is reported next to them.
- **Tools:** `heimdall-host cpu <supervisor.toml>` prints the plan for this PC without starting anything. `heimdall-host cpu-check <pid>` prints the CPU Sets and priority a process has now.

### Plugin deployment

A per-instance `plugins = [...]` list loads Heimdall plugins into Keen. It needs a top-level `plugin_dir` naming the folder that holds the built DLLs; in a release bundle that is `plugins\`.

Before each launch the supervisor copies the needed DLLs into `<instance>\heimdall\plugins\` and verifies each by SHA-256. There is one folder, so every plugin resolves the same `Heimdall.Native.Shared.dll` and `0Harmony.dll`. The supervisor then passes a single `-plugin` followed by every plugin path (Keen's `MyPlugins.RegisterFromArgs` reads only the first `-plugin` switch) and sets each plugin's production environment, listed in `plugins.json` in the run folder. Inherited `HEIMDALL_*` variables are always removed first. A staging failure refuses the launch: a server never starts silently without the plugins it was configured with.

| `plugins` entry | Environment set |
|---|---|
| `commands` | `HEIMDALL_COMMANDS_ENGINE` = SHA-256 of the runtime's `DedicatedServer64\Sandbox.Game.dll` (lowercase hex), `HEIMDALL_COMMANDS_REPORT` |
| `backup` | `HEIMDALL_BACKUP_DIR` (`backup_dir`, default `<instance>\heimdall\backups`), `HEIMDALL_BACKUP_SCHEDULES` if `backup_schedules` is set, `HEIMDALL_BACKUP_OBSERVATION=<instance>\heimdall\cleanup-observation.json` (a read-only `heimdall.cleanup.observation` rewritten every 5 minutes; with the bridge only, as it carries the node and cluster ID; Start-Heimdall passes the first server's file to the Controller's `--cleanup-observation`) |
| `fence` | `HEIMDALL_FENCE_MODE=channel`, `HEIMDALL_FENCE_ENGINE`, `HEIMDALL_FENCE_CHANNEL=<instance>\heimdall\channel`, `HEIMDALL_FENCE_REPORT` |
| `destination` | `HEIMDALL_DEST_CHANNEL`, `HEIMDALL_DEST_NODE=<node>`, `HEIMDALL_DEST_REPORT` |
| `spawn` | `HEIMDALL_SPAWN_REPORT` (lab plugin, not for production) |
| `registry` | `HEIMDALL_REGISTRY_REPORT` (L1's faction and identity sync; needs `[bridge]`) |

**Third-party plugins.** `extra_plugins = ['path\Plugin.dll', ...]` loads other
plugins (Heimdall SDK or plain Space Engineers plugins) after Heimdall's own;
`extra_plugin_files` names DLLs they need beside them, which are staged but not
passed to `-plugin`. Relative paths are relative to `supervisor.toml`. Each must
exist and be a `.dll` when the config loads, file names must be unique and may
not shadow a Heimdall DLL (one folder holds them all), and each is copied and
SHA-256-verified before every launch like Heimdall's own. `plugins.json` lists
them under `extraPlugins`. An entry can pin its content:
`{ path = 'path\Plugin.dll', sha256 = '<64 hex>' }`. A pinned DLL is staged
only while it, and the staged copy, still have that hash. An instance with only
extras (no Heimdall plugins) is staged too. DLLs and temp files left in
`heimdall\plugins` from an earlier boot are deleted before each launch;
`plugins.json` lists them under `pruned`.

`HEIMDALL_BRIDGE_FILE` is added whenever the boot is enrolled. `status.json` lists the plugins loaded in each instance's current boot.

### Operator API

The desktop app controls the supervisor through loopback HTTP:

```toml
update_config = "update.toml"            # top-level key: enables the /v1/updates routes

[api]
listen = "127.0.0.1:27391"
operator_token_file = "operator.token"   # optional; defaults to [bridge] operator_token_file
```

Every request needs `Authorization: Bearer <operator token>`, the same file as the Controller's `--operator-token-file`. `Host` must be `127.0.0.1:<port>`, `localhost:<port>` or `[::1]:<port>`; anything else gets 421. A request with any `Origin` header is refused with 403, so a browser page can't drive the API. Bodies are JSON, at most 16 KiB. Responses are JSON with `Cache-Control: no-store`, and errors are `{"error": "<code>"}`.

| Method and path | Effect |
|---|---|
| `GET /v1/status` | `{"schema": "heimdall.supervisor-status.v1", "instances": [<status.json objects>], "roll": <roll>}` |
| `POST /v1/nodes/{node}/start` · `stop` · `restart` · `kill` | 202 `{"accepted", "node"}`. These are queued to that node's worker: `stop` and `restart` save first (proven on disk), and `kill` terminates without saving. Unknown node: 404. |
| `GET /v1/updates` | `{"schema": "heimdall.update-channel.v1", "channel": {current, currentBuild, previous, previousBuild, rejected[]}, "installs": [{name, path, build, role: current/previous/rejected/staged, sealed, canary}], "roll"}` |
| `POST /v1/updates/promote` `{"install": "<path>"}` | Promotes the install, which needs an intact seal and a passed canary. 200, or 409 `{"error": "refused", "detail"}`. |
| `POST /v1/updates/rollback` | Switches the channel back to `previous`. 200 or 409. |
| `POST /v1/updates/roll` `{"install", "countdownSeconds"?: [120, 60, 30, 10], "message"?}` | Starts a rolling update (below). 202, or 409 if one is already running. |
| `POST /v1/updates/roll` `{"install", "dryRun": true}` | Changes nothing. 200 `{dryRun, install, wouldRoll, refusal?, build?, current?, nodes: [{node, action: restart/skip/none, detail}]}`: every check the roll would make, and what it would do to each node. 409 only without an update config or while a roll runs. |
| `GET /v1/updates/roll` | `{state: idle/running/passed/failed, install, build, started_unix, finished_unix, nodes: [{node, result: pending/restarted/skipped/failed, detail}], detail}` |

The `{node}` status object carries these fields:
- identity and process: `node`, `state`, `since_unix`, `pid`, `started_unix`, `run`, `adopted`, `in_job`;
- reservation: `reservation_held`, `unclean`;
- launches and crashes: `launches`, `crashes_total`, `crashes_in_window`, `restart_in_seconds`, `last_exit`, `last_error`;
- watchdog and simulation: `watchdog_mode`, `watchdog`, `sim_clock`, `sim_speed`, `api_owner`;
- bridge and plugins: `bridge`, `plugins`, `atlas_host`;
- install: `install`, `runtime`, `build`;
- schedule: `next_scheduled_restart_unix`, `last_announcement`, `last_restart_backup`;
- `incident`: path of the plain-language report of the last fault, or `null`.

**Rolling update** (`POST /v1/updates/roll`, or `heimdall-host ctl <supervisor.toml> roll <install>`; add `--dry-run`, or `"dryRun": true`, to check and plan without acting):
1. Promote the install.
2. For each instance whose spec follows the update channel, in config order:
   - announce the restart in chat on the countdown;
   - restart it, with a verified save;
   - wait until it is ready on the promoted install.
3. A node that faults, comes back on another install or misses its deadline stops the roll. Nodes after it are not touched, and the channel stays promoted, so `rollback` and a restart undo it.
4. Nodes that aren't running are skipped; they pick up the install at their next start.

**Runtime pruning.** On each launch, an instance with `runtime_root` keeps only its two most recently launched runtimes, always including the one in use. Each `Content` junction is unlinked before its copy is deleted.

**Bridge revoke on stop.** At every boot end (stop, restart, crash, kill, shutdown, and the end of an adopted boot), the worker reads the boot's bridge file and calls L1's `POST /v1/nodes/{node}/revoke {"session"}` with the operator token. The credential gets 401 at once. Then it deletes the file. `status.bridge` reads `revoked; removed`. A failed revocation is logged as `bridge-revoke-failed` and shown as `revoke failed (...); removed`; the file is deleted anyway.

### Game updates: staged installs, canary and rollback

`heimdall-host update <verb> <update.toml>` manages versioned Keen installs.
It never writes into an install that a server uses.

```toml
schema = 1
steamcmd = 'C:\SE\steamcmd\steamcmd.exe'  # Authenticode: Valid, O=Valve Corp.
installs = 'C:\SE\installs'
channel = 'C:\SE\installs\channel.toml'
baseline = 'C:\SE\ds'
min_free_gb = 25
steamcmd_timeout_minutes = 120
require_drive = 'C'           # optional: every path on this drive
```

The paths may be on any local drive (`E:\Games\...`); a network path is
refused, because installs are about 9 GB and runtimes junction into them.
`require_drive` is this lab's own rule, kept in its configs and checked by
`verification/Test-RustHostUpdate.ps1`; an owner's `update.toml` leaves it out.

| Verb | Effect |
|---|---|
| `init` | Create the channel with `current = baseline`. |
| `seal <install>` | Record SHA-256 hashes of every file in an existing install (for example the baseline). |
| `check` | `+login anonymous +app_info_print 298740`. Prints the current and the public build. |
| `stage [--allow-same-build]` | `+force_install_dir <installs>\298740-staging-* +login anonymous +app_update 298740 validate`. Then checks the success line and the manifest build ID, renames the folder to `298740-<build>-<stamp>` and seals it. A failure removes the half-staged directory. |
| `verify <install>` | The install still matches its seal exactly. |
| `canary <install> <spec> [soak-s]` | Boots the spec's copied world on the candidate, from a materialized runtime. Waits for readiness, checks port ownership and that the simulation clock advances, saves and stops, then re-verifies the seal. Writes `installs\canary\<install>.json`. |
| `promote <install>` | Requires the install to match its seal in full (every file hashed) and a passed canary whose record holds the digest of that same seal (`seal_sha256`; an older record needs a new canary). Sets `previous = current` and `current = install`. A roll's dry run checks names and sizes only; the roll itself makes the full check. |
| `rollback` | Sets `current = previous` and marks the abandoned install as `rejected`. |

Every SteamCMD run checks the Authenticode signature first and again after any self-update. It uses anonymous login only, runs in a Job Object with a timeout, and keeps its TEMP and logs on D:.

An instance spec may use `install_channel = "<channel.toml>"` instead of `install`. Workers reload their spec at each launch, so `promote` or `rollback` followed by `ctl restart <node>` moves an instance to the other build.

Keen's embedded Steam client writes `DedicatedServer64\logs` and `config` next to its executable. So a spec should also set `runtime_root = "<dir>"`. Each install is then materialized once per instance into `<dir>\<install name>\`: a copy of `DedicatedServer64`, the top-level DLLs and the manifest, plus a `Content` junction to the sealed install. Keen runs from that copy. `status.json` reports `install`, `runtime` and `build`. Remove a runtime by unlinking its `Content` junction first (`cmd /c rmdir`).

**Runtime seal.** A runtime is sealed when it is made: `.heimdall-runtime-seal` records the SHA-256 of every code file (`.dll`, `.exe`, `.config`), after checking that they equal the install's. Before every launch, the runtime's code files must be exactly the sealed ones: none changed, added or missing. Logs and Steam's config files may change. A runtime that fails is refused with its path; delete it (unlink `Content` first) and the next launch makes a fresh copy. A runtime made before seals existed is sealed at its next launch if its code equals the install's, and refused otherwise. Start-Heimdall checks each server's `runtime_root` folder with its other guarded paths.

**A save counts only when it is on disk.** Keen reports a save before the snapshot reaches disk. So every stop, restart and canary waits for three things:
- the engine log shows `Session snapshot save - END` with no later `- START`;
- `Sandbox.sbc` has changed and is complete;
- `SANDBOX_0_0_0_.sbs` was rewritten after the save began and is complete.

The supervisor checks all of this twice, 500 ms apart. If the save is not proven, the stop is held and the world keeps running. This mirrors L1's `SaveEvidence`.

`cargo test -p heimdall-host` runs these paths offline against
`heimdall-fake-dedicated`. That binary is a stand-in for the Keen executable
that serves the same log lines and HMAC Remote API routes. It always runs
under its own name: test specs set `executable =
"DedicatedServer64/heimdall-fake-dedicated.exe"`, and the default is Keen's
`DedicatedServer64/SpaceEngineersDedicated.exe`. A process named
`SpaceEngineersDedicated` is therefore always real Keen. Tests stop every
stub by its image path when they finish. The live verifier is
`verification/Test-RustHostSupervisor.ps1`. Run it from the main checkout
root under the lab lock.

## Sector topology

`heimdall-sector` compiles the browser editor's versioned server plan into a
metre-based sector map. It validates bodies and sphere/box sectors, rejects
overlaps, assigns stable 1–255 node indexes in sorted node-ID order, selects
the lowest-ID sector owned by the host node as the root sector, and resolves a
world point to one sector. Touching boundaries are legal; routing uses the
lowest sector ID so the answer does not depend on JSON array order. `admit`
adds the pre-fence destination policy: stale topology, uncovered points,
unknown/offline/draining nodes, capacity, build and content mismatches refuse
before any source state is touched. A successful admission is not a
reservation until the caller persists it. R06.12 adds `Gate` and
`ReservationBook`: explicit allowed principals, source/destination sector
anchors, a documented Y-axis yaw transform, a bounded arrival bubble, and
refusals for wrong source, out-of-destination arrival, duplicate request,
capacity, occupancy and expiry. `reserve_admitted` runs destination admission
against the transformed arrival before touching the book, so topology, node,
capacity and build/content refusals leave it unchanged; an arrival that routes
to another sector is refused rather than silently reassigned.
`ReservationBook::snapshot` emits a versioned, serializable record; `restore`
reclaims expired entries and refuses the remaining set if a gate, permission,
arrival or overlap is invalid. A host must still store and enforce it.
`BoundaryTracker` observes one point per tick
and authorizes at most one crossing after the previous point was armed at
least a margin inside its sector. Hovering on a boundary does not oscillate,
and a high-speed step that skips sectors still yields one crossing. `import_report`
assigns a copied universe's entity IDs to sectors, reports orphans, duplicate
IDs and touching-boundary collisions, and proves every source row is accounted
for. It is a dry run; host-world import and rollback are not implemented. The
crate has no game or network calls and does not move a grid or grant write
authority. Run its tests with the workspace commands above; R06.10–R06.14's
pure policies are the backlog references.

## Legacy wire compatibility

`heimdall-wire` decodes and re-encodes the C# v1 frames for all seven message types. The
12-byte header carries `HRMN`, version 1, type, two zero flag bytes and a
little-endian payload length. The maximum frame payload is 8 MiB and the
maximum opaque grid body is 4 MiB. Grid bytes and valid UTF-8 text are borrowed
from the supplied frame. Exact 64-bit fixture values are recorded as decimal
strings so JSON tools preserve them.

Regenerate the corpus from a built `Heimdall.Protocol.dll` using PowerShell 7:

```powershell
& verification/Export-WireGolden.ps1 -ProtocolAssembly <path-to-Heimdall.Protocol.dll>
```

The fixtures cover C# field and rejection parity and exact re-encoded bytes.
A live exchange, handshake and authenticated transport remain separate gates.

## Transfer authority model

`heimdall-authority` evaluates pure transitions against a logical grid, cluster,
source and destination session, owner epoch and transfer attempt. The source
retains normal write authority until the verified fence. The destination
becomes the durable owner at grant, with normal writes held until exact save
evidence matches the staged payload and structural fingerprints. The model
cannot enforce the game-side fence or verify a receipt by itself. An activation
transition must be persisted before it can authorize an actual engine request.

## Rust Controller diagnostics

The Controller uses a versioned, cluster-bound SQLite authority database on
local disk. It commits snapshot changes and replay receipts in one transaction.
Only a newly committed activation returns permission to dispatch. Engine
evidence still has to arrive from the bridge.

Run a local diagnostic instance from the workspace root:

```powershell
$controller = "$env:CARGO_TARGET_DIR/release/heimdall-controller.exe"
& $controller serve 127.0.0.1:18788 .tmp/rust-dev/authority-demo.db 00000000000000000000000000000001
```

Open [Controller health](http://127.0.0.1:18788/health) or request
`GET /v1/authority/<32-hex-digit-logical-grid-id>` for an existing row. The
database starts empty. The diagnostic listener binds to loopback and provides
read-only operations. A bounded single database worker handles the reads.

Add `--sector-plan <plan.json> --sector-revision <n>` to expose
`GET /v1/sector` and `GET /v1/route?x=<m>&y=<m>&z=<m>`. The route response
names the sector, owner, node index and whether a touching boundary made the
answer contested. A Controller without a plan returns `404
sector-plan-unavailable`; an uncovered point returns `404 sector-uncovered`.
This is a read-only map projection. It does not admit a grid, reserve arrival
space or authorize a spawn. `GET /v1/atlas` is the additive Atlas projection:
stable world/sector/host IDs, hierarchy and General Sector, host-scoped sim
speed, explicit freshness, and a reserved relay-health extension. It returns
an empty topology rather than inventing a sector, and sector player counts stay
unavailable until a source can attribute players to sectors. The authority
database schema v3 can store a node's reservation snapshot behind a revision
guard and exposes it at `GET /v1/reservations/<node>`. There is still no HTTP
mutation route and no host enforcement.

`GET /v1/authority/<id>/activation` is the read-only activation grant the
destination bridge validates before it asks the engine to create a grid. It is
derived from the committed authority row and the retained payload: it reports
`granted` only at `ActivationStarted` with no hold and verified bytes, and it
names the canonical attempt key, both replicas and the payload/structure
digests. Every other phase, a hold, a released payload and an unknown grid are
`refused` with a reason. The projector never invents an identity and never
writes.

The cleanup checkpoint is committed, not asserted. When a destination save is
accepted, the store commits a `CleanupExpectation` derived from the attempt, the
removed source replica, the accepted destination replica and the staged
digests. `Retire` accepts only that value; an arbitrary first checkpoint, a
foreign attempt's checkpoint or a stale source session cannot retire the source
or release the staged bytes. The expectation survives reopen and the exact
retirement still replays once. This does not observe the source engine, so an
authenticated source-save observation remains a live requirement.

Payload staging takes a 4 MiB maximum per payload and a 64 MiB aggregate
logical staging limit in the lab. It rejects a mismatched SHA-256 before
making any state change. Ownership state, staging changes and replay receipts
commit together. Confirmed retirement releases staged bytes and retains the
receipt. The WAL and retained receipts have separate disk costs.

The first-party handshake policy checks cluster, node, instance, world, session generation, version range and engine fingerprint. An unfamiliar fingerprint can negotiate the health capability alone. Reply correlation rejects stale connections, duplicates and expiry and bounds requests in flight. The C# exchange, scoped transport and authentication remain open.

## Cleanup policy preview

`heimdall-controller` includes a read-only cleanup evaluator (`cleanup`) for
floating items, connected grid groups and grid backups. One policy evaluates
one `CleanupSnapshot` and returns a dry-run `CleanupPreview` with reason codes
for each match, exclusion, hold or deferral. A missing or stale required signal
holds every affected candidate. Grid removal requires a verified archive whose
manifest equals the group's; a backup only produces an archive action.
Schedules and a run registry keep the three jobs independent and reject
repeated or overlapping slots; F20 persists those definitions and claims in
the authority database and records each preview run (see below).

## Offline archive and restore preflight

`cleanup_archive` is a pure preflight over the evaluator's `ArchiveRecord`, the
authority's `Phase` and `Owner`, the current connected-group identity and the
loaded definition set. It neither reads nor writes an archive, game entity or
save. `preflight_archive` refuses a cleanup candidate when the cluster, subject,
member set or structural manifest changed after preview, when authority is not
`SourceOwns` or is in transfer, when the archive is missing, unverified,
recorded for another subject/manifest, corrupt against its payload SHA-256, or
when a required definition is not loaded. `preflight_restore` adds
`original-exists`, `placement-unverified` and `attempt-mismatch` refusals, so an
interrupted attempt can retry only after the adapter supplies a verified world
id and finite position. Every result carries explicit `archivePreserved` and
`ownershipPreserved` flags; the borrowed request is never modified.

The labelled fixture is
`verification/fixtures/cleanup-archive.f21.v1.json` (`fixtureMode: true`). Its
`engineChecksRequired` names the checks the offline path cannot perform: a
game-thread recomputation of members and manifest, the committed Controller
phase/owner, the native vault read and checksum, the loaded definition
inventory, and live restore placement/occupancy. F19's live observation is
still pending, so this fixture is not evidence of a live archive or restore.

```powershell
& $cargo test --manifest-path heimdall/rust/Cargo.toml -p heimdall-controller `
  --test cleanup_archive -- --nocapture
```

The sample output is a refusal with `code: "original-exists"` and both
preservation flags true. The smallest next step is a native bridge operation
that returns the vault receipt/payload digest plus a game-thread placement
receipt, then a live F19 observation to feed the same preflight. This slice adds
no HTTP route and no apply path.

## Read-only cleanup observation

`heimdall-controller` can read one node's versioned `heimdall.cleanup.observation`
file and expose it through the F17 evaluator:

```powershell
& $controller serve 127.0.0.1:18788 .tmp/rust-dev/authority-demo.db 00000000000000000000000000000001 `
  --cleanup-observation <node>/HeimdallProbe/cleanup-observation.json `
  --cleanup-policy <policy.json>
```

`GET /v1/cleanup/preview?at=<unix-ms>` returns a no-store
`heimdall.cleanup.preview` with the policy identity and revision, snapshot age
and staleness, counts and every candidate's match, exclusion or hold reasons.
The observation and policy files are read for each request, so a producer may
replace the snapshot between previews. The envelope cluster must match the
Controller's `cluster-id`; a mismatch is refused with `409
cleanup-cluster-mismatch`. The route is read-only and binds only to the
Controller's loopback listener.

The native probe writes the observation once (default after 240 updates) when
`HEIMDALL_PROBE_CLEANUP_REPORT` is set. It reports the source node/session/thread,
connected mechanical groups, ownership, power and occupancy, player positions,
floating items and explicit provider status. Limits default to 128 grids, 20,000
blocks, 256 items and 64 players; the report includes per-read cost, the limits,
the engine reads and a `truncated` flag. No verified Scrap Beacon adapter exists
on the pinned engine, so the producer reports `scrapyard-scrap-beacon` as
`unavailable` and emits no zones; a policy that requires that provider holds
every candidate. The evaluator skips no checks when a field is unknown or the
snapshot is stale; an unknown signal or reading produces a hold instead.

## Durable cleanup jobs and run history

The Controller's authority database is now schema v4. Four tables persist the
preview-only scheduler: `cleanup_policy_revisions` (immutable policy JSON keyed
by policy id and revision), `cleanup_jobs` (independent job definitions),
`cleanup_runs` (one row per scheduled slot, unique on job and slot) and
`cleanup_subject_claims` (subjects held by an unfinished run). The job file is
`verification/fixtures/cleanup-jobs.f20.v1.json`; its three schedules are
independent:

- floating items every 5 minutes;
- grid groups every 20 minutes;
- grid backups every 2 hours.

Import definitions on startup, or run one explicit scheduler tick against a
saved observation:

```powershell
& $controller serve 127.0.0.1:18788 .tmp/rust-dev/authority-demo.db 00000000000000000000000000000001 `
  --cleanup-jobs verification/fixtures/cleanup-jobs.f20.v1.json

& $controller tick .tmp/rust-dev/authority-demo.db 00000000000000000000000000000001 `
  verification/fixtures/cleanup-jobs.f20.v1.json `
  verification/fixtures/cleanup-observation.f20.v1.json `
  --now 1760200300000
```

`tick` imports the set, claims every job whose current slot is due, evaluates
the persisted policy revision against one observation, records counts and reason
counts, then finishes the runs. It never applies a preview and never writes to
the engine, an archive or a heimdall/demo process. The recorded run is evidence
for a later, separately authorized apply step.

### Catch-up behavior

Catch-up is **latest-slot-only**. A tick claims at most the most recent
scheduled slot for each job. If the Controller was down for five item intervals,
the next tick claims the current slot once and records `skippedSlots: 4` on the
run; it does not replay the four intermediate previews against a stale
observation. A job with no previous run records the earlier slots as skipped.
`schedule.missedSlots` in the contract counts slots between the most recent
claim and the current slot; after the current slot is claimed it returns to 0.
Old slots that were never claimed are not backfilled, and a duplicate claim for
the same `(jobId, scheduledAtUnixMs)` returns `duplicate`.

A started run pins its policy revision. Editing the job to revision 2 while a
revision-1 run is active leaves that run on revision 1 and lets the next slot
use revision 2. Runs also claim their matched subjects; a later overlapping job
(even a backup) evaluates with those claims and returns
`deferred-overlapping-run` for the shared subjects until the first run finishes
or is abandoned. Active claims and all history survive restart. An active claim
survives restart too and blocks a newer slot until it is completed or abandoned;
this slice has no automatic stale-claim expiry, so a crashed active run needs an
explicit recovery action before that job advances.

### Read-only contract

`GET /v1/cleanup/jobs?at=<unix-ms>` returns no-store
`heimdall.cleanup.jobs` schema 1. `dryRun` is always true and `catchUp` declares
`latest-slot-only` with `backfill: false`. Each job reports its policy identity,
kind, enabled state, interval and next run, plus `activeRun`, `lastOutcome` and
up to ten `recentRuns`. A run exposes state, scheduled and claimed times,
`skippedSlots`, snapshot age/staleness, source node/session, counts and a
`reasonCounts` map. The route has no mutation counterpart and does not read an
engine.

```json
{
  "contract": "heimdall.cleanup.jobs",
  "schemaVersion": 1,
  "dryRun": true,
  "catchUp": { "mode": "latest-slot-only", "backfill": false },
  "jobs": [
    {
      "jobId": "job-f20-grids",
      "policyRevision": 1,
      "kind": "grid-groups",
      "schedule": { "nextRunAtUnixMs": 1760201200000, "missedSlots": 0 },
      "activeRun": null,
      "lastOutcome": {
        "state": "completed",
        "counts": { "evaluated": 6, "matched": 0, "deferred": 6 },
        "reasonCounts": { "deferred-overlapping-run": 6 }
      }
    }
  ]
}
```
