# Keeping your Heimdall install safe

This page is for the server owner. It explains, in plain words:
- what Heimdall exposes, and to whom;
- where its secrets live;
- what players can and can't do;
- what to keep private;
- what is still being fixed.

It reflects the security review of the release in `reports/L5-07.md`.

## What is exposed

**By default, nothing leaves your PC.** Everything Heimdall runs listens only on `127.0.0.1` (your own PC):
- the Controller, the supervisor's control ports, and the app's connection to them;
- your game servers;
- the game's Remote API.

From another computer, nothing is reachable until you open it.

**When you open a server to players** (`.\Start-Heimdall.ps1 -Public`, manual §1), open only that server's **two game ports, both UDP**, in your router and firewall. Start-Heimdall prints them, and `-OpenFirewall` makes Windows Firewall rules for exactly these. Each server has three ports, set in its `SpaceEngineers-Dedicated.cfg`: `SteamPort`, `ServerPort` (SteamPort + 1, the game port players join) and `RemoteApiPort` (SteamPort + 2). With the default ports:

| Server | Open these (for players, UDP) | Never open these |
|---|---|---|
| alpha | 27300 (Steam), 27301 (game) | 27302 (the game's Remote API) |
| beta | 27310 (Steam), 27311 (game) | 27312 |
| more servers | each further server adds 10: 27320 and 27321 for the third | 27322, and so on |
| Heimdall itself | none | 27380 (the Controller), 27390 (the supervisor's control port), 27391 (the app's connection to the supervisor) |

If you moved the ports with `-BasePort`, each server's third port (game port + 1) is its Remote API: never open it, and never open the Heimdall range (BasePort + 80 to + 91). The Remote API always stays on this PC: Heimdall refuses to start a server whose `RemoteApiIP` isn't `127.0.0.1`.

**Web pages can't control Heimdall.** The Controller and the supervisor refuse any request that comes from a web browser, and they only answer to the names `127.0.0.1` and `localhost`. So a page you visit can't send them commands, even though it runs on the same PC.

## Where the secrets live

All of these are in your Heimdall folder. Treat them like passwords: never post them, never put them in a screenshot or a support message.

| File | What it is |
|---|---|
| `data\operator.token` | Your operator password. Whoever has it controls the whole cluster: ranks, bans, backups, transfers, updates. |
| `data\state\supervisor\control.json` | The supervisor's control password (start, stop, kill, updates). |
| `data\servers\<name>\instance\SpaceEngineers-Dedicated.cfg` | Contains that server's Remote API key. |
| `data\servers\<name>\instance\heimdall\bridge-credential.json` | That server's login to the Controller. Made fresh every time the server starts, and withdrawn when it stops. |
| `data\state\authority.db` | The Controller's database: ranks, bans, mutes, the audit log, chat, transfers. |

**Change the operator token** if you think anyone has seen it. In your Heimdall folder:

```powershell
.\Stop-Heimdall.ps1
```

```powershell
$b = New-Object byte[] 32; [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b); [IO.File]::WriteAllText("$PWD\data\operator.token", (-join ($b | ForEach-Object { $_.ToString('x2') })))
```

```powershell
.\Start-Heimdall.ps1
```

The old token stops working at once. The file keeps its protection, and the app picks up the new one automatically.

The control password in `control.json` is made new every time the supervisor starts, so a restart replaces it. A server's bridge credential is replaced on every server start.

## The Heimdall folder is protected

**The first start makes the Heimdall folder private** before it writes any secret: only you, SYSTEM and Administrators can change it, and that covers `data`, and each server's copy of the game program even if it is elsewhere. `operator.token` and each server's `.cfg` are stricter still: only you and SYSTEM. So no other account on your PC can swap Heimdall's programs or plugins and have them run as you.

**Every start checks it again.** If another account has been given the right to change Heimdall's files, `Start-Heimdall.ps1` refuses to start and lists them. To put the protection back, stop Heimdall and run:

```powershell
.\Start-Heimdall.ps1 -RepairPermissions
```

It also warns if another account could rename a folder that contains Heimdall. A folder under your user folder (for example `C:\Users\<you>\Heimdall`) avoids that.

## What a player can and can't do

**A player can:**
- use the chat commands their rank allows (`!help` lists them);
- list and restore their **own** backups;
- vote;
- chat. With cross-server chat on, their global chat also shows on the other servers.

**A player can't:**
- **use a command above their rank.** Ranks are decided by the Controller, not the game server, and every command, allowed or refused, is in the audit log;
- **promote anyone to their own rank or higher,** or ban, mute or kick someone of their own rank or higher;
- **restore someone else's grid,** or a backup that isn't verified;
- **respawn in someone else's medbay without the current owner's say-so.** Writing the `[Heimdall.Respawn]` line in Custom Data grants nothing unless the block's current owner saves it from their own client. The permission ends the moment the block changes hands, so taking over a ship can't open a door for the old owner's allies;
- **see what other players type as commands.** Commands are never shown in chat, and replies are private;
- **fake a line from another server.** Text from other servers is shown as one plain line, with hidden direction characters removed;
- **reach Heimdall's programs at all.** Players only ever talk to the game.

**A player can restore each backup only once.** Asking again for the same backup answers *already restored for you* and spawns nothing, even if the first copy was changed or ground away since. There is also one restore every 10 minutes per player, and a backup can't be restored while a copy of it is still in the world. So `!backup restore` can't be used to copy ships ([manual section 4](OPERATOR-MANUAL.md#4-backups-and-restore)).

**Plugins are fully trusted.** A plugin runs inside the game server with full access to it. Heimdall's rank check and audit log apply to the commands plugins add, but a plugin's own code can do anything the server can. Only install plugins you trust ([`PLUGIN-ECOSYSTEM.md`](../PLUGIN-ECOSYSTEM.md)).

**Game servers are trusted too.** The Controller believes each game server about which player typed a command. A game server that has been taken over, for example through a malicious plugin, could therefore act as any player, including an admin. The same goes for the game running on your account: it could read your operator token. Keep the PC itself safe. Don't run Heimdall on a PC other people can log on to, unless its folder stays protected as above.

In detail, a game server's login to the Controller lets it:
- **post chat under any player's name.** The Controller checks the text (length, no hidden or control characters) and that the player isn't muted, but it can't check who typed it. A taken-over server could post a line that looks like another player's on every server.
- **write any player's cluster identity and faction records** (name, look, reputation, faction membership). These are what other servers use when that player arrives. A taken-over server could change them for any player, within the registry's limits on size and number of rows.
- **run commands as any player** (above), within that player's rank.

What it can't do with that login:
- act as another game server;
- move a grid or character it doesn't own;
- change ranks, bans or settings except through a command the named player's rank allows;
- reach your operator token through the Controller.

Fixing this needs a proof from the player's own game client, which Space Engineers doesn't give a server. So it is a design limit, not a bug. It is why you should only install plugins you trust, on every server.

## What to keep private

- **The files in "Where the secrets live"**, and the whole `data` folder.
- **Logs are not secret, but they are personal.** They hold your folder paths, and the game servers' logs and Heimdall's per-server report (`commands.ndjson`) hold **players' Steam IDs** and the commands they ran. Players' chat text is not written to Heimdall's reports.
- **Asking for help:** send the incident report (`data\logs\incidents\<time>-<server>.md`) and the server's console output. Don't send the whole `data` folder, `operator.token`, `control.json`, any `.cfg` or `bridge-credential.json`. If you send logs, mention that they contain players' Steam IDs.

## What is still being fixed

The security review found these. Each is with the lane that owns it (`reports/L5-07.md` has the details):
- **`control.json`** is protected like the rest of the folder (you, SYSTEM and Administrators), not yet as strictly as `operator.token` (you and SYSTEM only).
- **Busy-local-PC limits, supervisor side:** another program on your PC could make the supervisor's control ports slow to answer for a while, by holding connections open. This can't come from the internet, and it can't change anything. The Controller is fixed: it now closes idle connections, refuses requests with a body from anyone without a valid password before reading the body, and serves at most 64 connections at once.
- **The app checking it is talking to Heimdall** before sending your token. This matters only if someone else uses your PC.
- **Lab-only test parts** still in the release (the `spawn` plugin and lab switches). They are switched off by the supervisor, but they will be removed.

None of these can be reached from outside your PC while you keep the Heimdall ports closed (see "What is exposed").
