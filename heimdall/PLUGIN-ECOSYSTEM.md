# Heimdall plugin ecosystem (L5 slice C / L8)

This is the decision record for how Heimdall relates to Pulsar and
Magnetar, and to Keen's own `-plugin` switch, and the reference for
`Heimdall.Sdk`, the small SDK that third-party plugin authors build against.

Claim labels: **live** means proven on a real Keen dedicated server in this
lab (`reports/L5-03.md`), **offline** means proven by tests without Keen, and
**planned** means designed but not built. Statements about third-party
projects (Pulsar, Magnetar) come from their public
descriptions. We have **not** checked them against their source, and they are
marked *(public description)*.

## 1. Decisions

| # | Decision | Status |
|---|---|---|
| D1 | Heimdall servers load plugins with **Keen's own `-plugin`** (`VRage.Plugins.IPlugin`). There is no plugin loader of our own. | live (slices A to C) |
| D2 | **One `-plugin` switch lists every plugin path.** Keen reads only the first `-plugin` (found by L4-04), so `-plugin a.dll b.dll` and never `-plugin a.dll -plugin b.dll`. L4's supervisor builds the list. | live |
| D3 | Third-party server plugins target **`Heimdall.Sdk`** (net48, BCL only) plus Keen's assemblies. They never reference a Heimdall plugin assembly, and no Heimdall plugin references theirs. | live (sample), offline (rules) |
| D5 | Heimdall needs neither Pulsar nor Magnetar. A Heimdall plugin is an ordinary Keen `IPlugin`, so it should also load under a loader that honours `IPlugin`, but that is unverified. | decided; compatibility planned |
| D6 | Client-side mods and client plugins are out of scope, except where L1's F0 (client redirect) forces a decision for the owner. | decided |
| D7 | **Ranks and the audit log cannot be bypassed through the SDK.** Every SDK command goes through Commands' parse and cooldown, then the Controller's authorize, which writes the audit row, then the handler, then the audited outcome. The SDK has no API that skips any step. | live |
| D8 | **No game-thread network I/O.** The SDK does no I/O of any kind. The host's Controller calls run on its worker thread. Handlers and subscribers run on the game thread and must not block. | live (host), offline (SDK) |

## 2. Where plugins come from

| Source | Heimdall's position |
|---|---|
| **Keen `-plugin`** | **Supported, and the only loader.** Assemblies implementing `VRage.Plugins.IPlugin` get `Init(game)`, `Update()` every frame and `Dispose()`. Dependencies (`0Harmony.dll`, `Heimdall.Sdk.dll`) sit beside the plugin and are resolved from its folder (live). |
| **Pulsar** *(public description: the client-side plugin loader that followed "Plugin Loader")* | **Out of scope:** it loads client plugins. |
| **Magnetar** *(public description: Pulsar's counterpart for the dedicated server)* | **Not required.** Heimdall plugins are plain `IPlugin`s. Planned: one boot under Magnetar to confirm that Commands and the SDK sample load there, with one plugin list. Until then, "works under Magnetar" is unverified. |
| **Workshop mods** (ModAPI scripts) | **Unchanged.** They run in Keen's mod sandbox and are not plugins. Heimdall neither adds nor removes them. |

## 3. The SDK at a glance

`heimdall/src/Heimdall.Sdk` (assembly `Heimdall.Sdk.dll`, version 1.0.0, net48,
no references beyond the BCL, XML documentation generated).

```csharp
using Heimdall.Sdk;

public sealed class MyPlugin : VRage.Plugins.IPlugin
{
    private IDisposable _hello, _events;

    public void Init(object game)
    {
        _hello = HeimdallCommands.Register(
            new CommandInfo("myplugin", "hello") { Usage = "!myplugin hello [name]", MinimumRank = HeimdallRank.Player },
            ctx => ctx.Reply("Hello " + (ctx.Arguments.Count > 0 ? ctx.Arguments[0] : ctx.Actor)));
        _events = HeimdallEvents.Subscribe(e => { if (e.Kind == HeimdallEventKinds.PlayerJoined) { /* ... */ } });
    }

    public void Update() { }
    public void Dispose() { _hello.Dispose(); _events.Dispose(); }
}
```

| API | What it does | Threading |
|---|---|---|
| `HeimdallCommands.Register(CommandInfo, Action<CommandContext>)` → `IDisposable` | Adds `!<plugin> <name>`, wire name `ext.<plugin>.<name>`. Plugin and name match `[a-z][a-z0-9-]{0,23}`. The plugin word may not be a built-in one (`grids`, `backup`, `help`…). The minimum rank is player, moderator or admin. Usage ≤ 128 characters, summary ≤ 256, cooldown 0–3,600 s, at most 64 commands per server. It throws `ArgumentException` on bad input or a duplicate. | Any thread; memory only. |
| `CommandContext` | `RequestId`, `Command`, `Actor`, `ActorSteamId`, `ActorIdentityId`, `Rank`, `Arguments` (read-only). Call `Reply(text, detail)` or `Fail(text, detail)` **exactly once**, from any thread, within 300 s. Later calls return `false`. | The handler runs on the game thread inside Commands' guard. An exception fails the command with `handler-exception:<Type>`. |
| `HeimdallCommands.HostPresent` | True while Commands is loaded. | Any. |
| `HeimdallCluster.Current` → `ClusterSnapshot` | `Node`, `Controller` (`reachable`, `unreachable`, `no-bridge` or `no-host`), `Sectors` and `LocalSectors` (from the Controller atlas), `LocalPlayers`, `Presence`, `AtUnixMs`, `SectorsAtUnixMs`. Never null. | Any; an immutable snapshot, no I/O. |
| `HeimdallEvents.Subscribe(Action<HeimdallEvent>)` → `IDisposable` | Delivers events of every kind in §4.3. | Game thread, in a bounded batch per frame. Each subscriber gets its own copy, inside its own guard. |
| `HeimdallEvents.Publish(source, kind, fields)` | Publishes your own event (`<plugin>.<event>`). It never blocks; it returns false without a host. | Any. |

**Cluster presence is `local-only` today.** The Controller atlas does not yet
attribute players to sectors (`presence.state = unavailable`), so the SDK
reports only this server's players and says so. It will fill cluster-wide
presence when the Controller has a source (planned with L1's slice F
identity registry).

## 4. The wire (for hosts and for anyone auditing the SDK)

Neither side has an assembly reference to the other. Every value that
crosses is a BCL type held in AppDomain data slots. Load order therefore does
not matter, a missing host just means "not available", and two copies of
`Heimdall.Sdk.dll` loaded from different folders still interoperate. Commands
compiles the same `SdkWire.cs` as a linked source.

| Slot | Value | Written by |
|---|---|---|
| `heimdall.sdk.v1.commands` | `List<IDictionary<string,object>>` (definitions; lock the list) | SDK (`Register` / `Dispose`) |
| `heimdall.commands.handler.v1:<wireName>` | `Action<IDictionary<string,object>, Action<IDictionary<string,object>>>` (the COMMANDS.md §10 handler contract) | SDK |
| `heimdall.sdk.v1.subscribers` | `List<Action<IDictionary<string,object>>>` (lock the list) | SDK (`Subscribe`) |
| `heimdall.sdk.v1.publish` | `Action<IDictionary<string,object>>`: enqueue, never blocks | host (Commands) |
| `heimdall.sdk.v1.cluster` | `IDictionary<string,object>`, schema `heimdall.sdk.cluster.v1`, replaced whole | host, every 5 s |
| `heimdall.sdk.v1.host` | `string`: the host version | host |
| `heimdall.sdk.v1.invoke` | `Func<IDictionary<string,object>, bool>`: run an SDK command for a player with no chat reply (§4.5; COMMANDS.md §16) | host (Commands) |

Shared lists are created under `lock (AppDomain.CurrentDomain)`, the one
object every copy can see.

### 4.1 Command path (D7)

1. **Register.** The SDK puts a definition in the commands slot and sets the
   handler slot. Nothing else happens.
2. **Pick up.** Each second the host's tick re-reads the definitions and
   validates them again by the same rules. An invalid definition planted
   straight into the slot (for example level `owner`) is skipped and
   reported. When the set changes, the host gives the registration to its
   worker.
3. **Register with the Controller.** The worker sends
   `POST /v1/commands/extensions` (node credential, schema
   `heimdall.command-extensions.v1`) now and again with every refresh (30 s).
   The Controller keeps the set **in memory per node**. After a Controller
   restart, a node's SDK commands are `unknown-command` (fail closed) until
   its next post.
4. **Chat.** `!sample hello Ada` parses as `ext.sample.hello`; built-in
   commands win over extensions. The plugin's cooldown is applied, then the
   worker asks `POST /v1/commands/authorize`. The Controller resolves the
   command against **the calling node's own registration**, applies the
   operator's `extensions` setting (§4.2), decides by rank, and writes the
   audit row in the same transaction. A denied command never reaches the
   plugin.
5. **Run and record.** On allow, the tick calls the handler (game thread,
   guarded). `Reply` or `Fail` posts the outcome (`succeeded` or `failed`
   with the plugin's detail), and the reply goes privately to the actor. With
   no callback after 300 s the outcome is `failed` / `handler-timeout`.

### 4.2 The operator has the last word

`PUT /v1/commands/settings/extensions` takes
`{"levels": {"ext.sample.hello": "admin"}, "disabled": ["ext.sample.events"]}`.
- A level here overrides the plugin's declared level; `owner` makes the
  command owner-only.
- A disabled command is still authorized and audited, as `denied` with reason
  `disabled-by-operator`.
- Custom ranks may grant or deny SDK commands by wire name. Names are checked
  by shape only, because the plugin may not be loaded yet.

`GET /v1/commands/catalog` lists every node's registrations under
`extensions`, with `level`, `effectiveLevel` and `disabled`, which gives L3 a
screen to show.

### 4.3 Events

Schema `heimdall.sdk.event.v1`. Every event carries `kind`, `source` and
`atUnixMs`. The host queue holds 256 events; when it is full, the oldest is
dropped and counted.

| Kind | Fields | Published by | Status |
|---|---|---|---|
| `command.completed` | `requestId, command, actor, outcome, detail` | Commands, for every audited outcome (built-in and SDK) | live |
| `player.joined` | `steamId, name` | Commands | live |
| `player.left` | `steamId` | Commands (slice E) | offline; live with a real client leave |
| `cleanup.grids-deleted` | `requestId, entityIds, detail, durable` | Commands (`!grids delete`, once the save shows the grids absent) | offline; live once L2's archiver is registered |
| `backup.command-completed` | `requestId, command, actor, ok, detail` | Commands (`!backup …` outcomes) | offline; live once L2's handlers are registered |
| `backup.archived` | `archiveId, reason, entityIds, ownerSteamIds, bytes, requestId` | **L2** (Backup plugin) | planned, requested (shape: COMMANDS.md section 13) |
| `cleanup.run` | `jobId, mode, matched, archived, removed, skipped, durable, detail` | **L2** (unattended cleanup) | planned, requested (shape: COMMANDS.md section 13) |
| `transfer` | `transferId, direction, peerNode, outcome, entityIds, gridNames, playerSteamIds, detail` | **L1** (Destination and Fence plugins) | planned, requested (shape: COMMANDS.md section 13) |

To publish, L1 and L2 need one call each, with no reference to the SDK:
`(AppDomain.CurrentDomain.GetData("heimdall.sdk.v1.publish") as Action<IDictionary<string,object>>)?.Invoke(fields)`.

### 4.4 Versioning

The `v1` slot names never change meaning. New fields and new event kinds are
added in place; readers ignore what they do not know. A breaking change gets
`v2` slots, published **beside** `v1` for at least one release.

### 4.5 Invoke: running an SDK command from a UI (L7)

The in-game player panel (`Heimdall.Native.Panel`) runs its actions as
ordinary SDK commands, so ranks, the operator's overrides, cooldowns and the
audit log apply exactly as in chat. It calls the host's invoke slot instead
of typing chat:

```
var invoke = AppDomain.CurrentDomain.GetData("heimdall.sdk.v1.invoke") as Func<IDictionary<string, object>, bool>;
invoke(new Dictionary<string, object> {
    { "actorSteamId", sender.ToString() },   // the NETWORK sender of the message, never a payload field
    { "command", "ext.panel.profile" }, { "arguments", new[] { "123" } }, { "origin", "panel" },
    { "callback", (Action<IDictionary<string, object>>)OnDone } });
```

- The host trusts `actorSteamId` exactly as it trusts a chat author, so the
  caller must take it from the engine's secure message handler (`sender`).
- `ext.*`, plus the kit built-ins `kits.list` and `kits.claim`; every other built-in is answered `refused`. Arguments must not hold a
  quote or a backslash, and chat's limits apply (16 arguments, 256 characters).
- One request per actor at a time (a second is answered `busy` at once), and
  at most 64 open in total, kept apart from chat's inbox.
- Exactly one callback per request, on the game thread: `requestId` (the
  audit row's key; empty when refused before the Controller), `status` (`ok`,
  `failed`, `denied`, `unavailable`, `cooldown`, `busy`, `refused`), `text`,
  `reason`, `rank`, `cooldownSeconds`. A callback that throws is caught and
  reported.
- The Controller records `origin` as the audit row's `detail`
  (`origin=panel`) while no outcome detail replaces it.
- The operator's `extensions` setting may give any SDK command its own
  cooldown: `{"cooldownSeconds": {"ext.panel.profile": 300}}` (0 to 3600;
  absent means the plugin's own). It applies to chat and invoke alike.

## 5. Security model

Plugins run **in the same process as the server, with full trust**. The SDK
cannot sandbox a malicious plugin; nothing in .NET Framework 4.8 can. What
Heimdall guarantees is narrower, and it is enforced:
- A command registered **through the SDK** runs only after the Controller
  authorized it, by the operator's ranks and overrides, and wrote the audit
  row. Its result is the audited outcome.
- A node can only change **its own** extension registration. One node cannot
  lower the rank another node's command needs.
- The SDK holds **no credential**. The bridge credential stays inside
  Commands' worker, and no slot exposes it.

The operator decides which plugins are installed. L4's plugin deployment
records their hashes. Install only plugins you trust.

## 6. Live proof

`verification/Test-CommandsLiveC.ps1` runs one Keen node with Commands and
the SDK sample, both in one `-plugin` list, beside the real Controller. It
covers:
- registration;
- player and moderator SDK commands through Keen's real player-chat path;
- a denied command;
- off-thread completion;
- the cluster snapshot;
- `!help`;
- an operator disable;
- the console path;
- every decision and outcome in the audit log.

Results are in `reports/L5-03.md`.
