# Heimdall operator manual

This manual is for the person who runs the servers. You don't need to write code. It is organised by task: find the job you want to do and follow it.

**What Heimdall is.** Heimdall runs several Space Engineers dedicated servers as one cluster. It has four parts:
- **Your servers**: ordinary Keen dedicated servers.
- **The supervisor** (`heimdall-host`): starts, stops, restarts and updates them.
- **The Controller** (`heimdall-controller`): the cluster's memory, holding ranks, bans, backups, chat, players and transfers.
- **The Heimdall app** (`heimdall-desktop`): your window onto all of it.

**How to read this manual.** Everything described here works today unless it says otherwise. Where something is only partly proven, or not built yet, the section says so in a **Not yet** or **Note** line. Those lines are there so you are never surprised. Details for each area are in the linked documents.

**Before you open a server to other players, read [`SECURITY.md`](SECURITY.md).** It covers which ports to open and which never to open, where your passwords are, and one folder setting to make once.

## Contents

1. [Install and first start](#1-install-and-first-start)
2. [The app, page by page](#2-the-app-page-by-page)
3. [Servers: start, stop, restart, updates](#3-servers-start-stop-restart-updates)
4. [Backups and restore](#4-backups-and-restore)
5. [Cleanup](#5-cleanup)
6. [Players and factions](#6-players-and-factions)
7. [Chat and mutes](#7-chat-and-mutes)
8. [Ranks, bans and every command](#8-ranks-bans-and-every-command)
9. [Plugins](#9-plugins)
10. [Transfers and the holds review](#10-transfers-and-the-holds-review)
11. [Troubleshooting](#11-troubleshooting)
12. [Talking to the Controller directly](#12-talking-to-the-controller-directly)
13. [Moving your existing world into Heimdall](#13-moving-your-existing-world-into-heimdall)

---

## 1. Install and first start

**You need:**
- Windows 10 or 11.
- **Space Engineers Dedicated Server**, installed through Steam. Its folder must contain `DedicatedServer64\SpaceEngineersDedicated.exe` and `Content`. Heimdall never writes into that folder.
- A **world save** folder, the one that contains `Sandbox.sbc`.
- Free disk space, for **each server**: three times your world's size, plus the size of the dedicated server's `DedicatedServer64` folder; then 0.5 GB on top. Start-Heimdall checks this first and stops with *Not enough free space on X:* (saying how much it needs) rather than run out half way.
- Free ports **27300–27312** for two servers (each extra server uses the next ten: gamma 27320–27322, and so on) and **27380–27391** for Heimdall. You can move both ranges, see below.

**Install:**
1. Unzip `Heimdall-<version>.zip` into a new, empty folder.
2. Open PowerShell in that folder. If Windows refuses to run the scripts, first run:

   ```powershell
   Set-ExecutionPolicy -Scope Process Bypass
   ```

3. First start: tell Heimdall where the dedicated server is and which world to copy. **Not sure where they are?** Run `.\Start-Heimdall.ps1` with nothing after it: it lists the dedicated server installs and the worlds it finds on this PC. If a path is wrong, it says what's wrong and what to give instead.

   ```powershell
   .\Start-Heimdall.ps1 -DedicatedServer "C:\SteamLibrary\steamapps\common\SpaceEngineersDedicatedServer" -World "C:\Saves\My World"
   ```

**What the first start does:**
- Makes two servers, **alpha** and **beta**, each with its own copy of your world. `-Servers <1-8>` at the first start makes a different number (alpha, beta, gamma ...).
- Creates the `data\` folder with your operator password, `data\operator.token`. Treat it like a password.
- Starts everything and opens the app on the **Servers** page.

It waits up to six minutes and then says either:
- *Heimdall is running: all 2 servers are ready.*, or
- *Not every server is ready yet. Check the Servers page, or the logs.*

**Every start after that:**

```powershell
.\Start-Heimdall.ps1
```

**Stop everything** (each server saves first; see [section 3](#3-servers-start-stop-restart-updates)):

```powershell
.\Stop-Heimdall.ps1
```

**Options for `Start-Heimdall.ps1`:**
- `-BasePort <n>` moves every port. Server k (counting from 0) uses n+10k to n+10k+2, and Heimdall uses n+80 to n+91. The default is 27300, so the Controller is on 27380.
- `-Servers <1-8>` (first start only; default 2) sets how many servers to make.
- `-DataRoot` puts `data\` elsewhere.
- `-NoDesktop` starts without the app.
- `-PublicHost <name or IP>` is the address your players type to join (no port). It is saved as `public_host` in `data\supervisor.toml` and used when player transfer or the restart lobby sends a player to another server. Without it, this PC's LAN address is used, which only works for players on your network.
- `-RepairPermissions` makes the Heimdall folders private to you again (Heimdall must be stopped). Start-Heimdall tells you when to use it.

**Letting friends join.** By default the servers are **local only** (they listen on `127.0.0.1`), and Start-Heimdall's summary says so. To let players join from other PCs or the internet:
1. Stop Heimdall: `.\Stop-Heimdall.ps1`.
2. Run `.\Start-Heimdall.ps1 -Public`. Every server's `IP` becomes `0.0.0.0` (all network cards) and its `OnlineMode` becomes `PUBLIC`. The Remote API stays on `127.0.0.1`; Heimdall refuses to start a server whose `RemoteApiIP` is anything else.
3. On your router, forward the ports Start-Heimdall prints: for each server, its **game port and Steam port, both UDP** (alpha: UDP 27301 and 27300; beta: UDP 27311 and 27310 with the default `-BasePort`). Never forward the Remote API port (game port + 1) or Heimdall's own ports (BasePort + 80 to + 91). See SECURITY.md.
4. Windows Firewall: add `-OpenFirewall` to have Start-Heimdall make inbound rules for exactly those UDP ports, in the group "Heimdall (Space Engineers servers)". It needs PowerShell opened with **Run as administrator** and asks before changing anything; without admin it prints the commands to run instead. To remove the rules: `Remove-NetFirewallRule -Group 'Heimdall (Space Engineers servers)'`.
   - **The rules apply on every network profile** (Domain, Private and Public), so those UDP ports are also open when this PC is on a network Windows calls Public, such as café or hotel Wi-Fi. Run your servers on a network you trust, or remove the rules (or use `-LocalOnly`) before taking the PC elsewhere.
   - The rules are for the ports, not for one program: each server runs from its own copy of the game that changes with every game update, so a rule tied to the program would stop working after an update.

`-LocalOnly` puts every server back on this PC only (`127.0.0.1`, `PRIVATE`), and offers to remove the firewall rules `-OpenFirewall` made (as administrator, after you type `yes`; otherwise it prints the one command to run). Every start also puts a server's `RemoteApiIP` back to `127.0.0.1` if it was changed. `-MaxPlayers <n>` (1 to 64, default 16) sets how many players each server allows. All three work at the first start or any later start with Heimdall stopped. To open just one server, edit `IP` in `data\servers\<name>\instance\SpaceEngineers-Dedicated.cfg` instead.

**Where things are:**

| Folder | What is in it |
|---|---|
| `data\servers\<name>\instance\` | That server's world, its config and its Keen logs |
| `data\servers\<name>\instance\heimdall\backups\` | That server's grid backups |
| `data\supervisor.toml` | Which servers run, their plugins, restart schedules |
| `data\logs\` | Heimdall's own logs, and `incidents\`: a plain-words report for each server that stopped |
| `data\operator.token` | Your operator password, used by the app and by section 12 |

**Start Heimdall when you log on (optional).** Run `.\Install-HeimdallAutostart.ps1` once. From then on Heimdall starts a minute after you log on to Windows, with no window, so nothing pops up over a game. Run `.\Start-Heimdall.ps1` whenever you want the app; Heimdall is already running, so it just opens the app. `.\Uninstall-HeimdallAutostart.ps1` turns autostart off. What autostart printed is in `data\logs\autostart.log`.

**Logs don't fill your disk.** Each log is capped at 10 MB, with at most 3 older copies, and only the last 5 starts are kept. The limits are under `[logs]` in `data\supervisor.toml`.

The step-by-step quick start shipped in the zip is [`QUICKSTART.md`](../dist/bundle/QUICKSTART.md). The checks to run once after installing are in [`OWNER-TESTS.md`](../dist/bundle/OWNER-TESTS.md).

> **Note: game updates need a local drive.** The first start makes the update channel for game updates (section 3) wherever Space Engineers is installed, on any local drive (C:, D:, E: and so on). If it can't, for example because the game is on a network share, your servers still run and only game updates are switched off. You'll see *Game updates are off: the update channel could not be made.*, and `data\logs\update-init.log.err` says why.

## 2. The app, page by page

`Start-Heimdall.ps1` opens the app and connects it for you; there is nothing to set up. The top bar shows the connection:
- **Live**: connected.
- **Offline · retrying**: the Controller isn't answering right now. An amber banner says how old the data on screen is.
- **Offline**: the app never reached the Controller. It shows a welcome with what to do.

Every action reports back in a short message at the bottom (a "toast"). **Stop** and **Kill** ask first. **Restart** doesn't ask: it saves first, but it does disconnect the players on that server. In those questions, **Cancel** is selected, and Escape cancels.

**Tabs along the top:**

| Page | What it shows | What you can do there |
|---|---|---|
| **Sector map** | Your universe, its sectors, which server runs each sector, players and sim speed | Show or hide boundaries; open **Transfers** for a sector |
| **Standalone worlds** | A lobby world, if you configured one | Open it on the map |
| **Servers** | One card per server: state, uptime, crashes, sim speed, game build, plugins, restart schedule | **Start**, **Stop**, **Restart**, **Kill**, **Refresh** ([section 3](#3-servers-start-stop-restart-updates)) |
| **Players** | **Online now** (everyone on every server), **Factions** (with members and relations), **People** (look a player up by Steam ID, and everyone the cluster knows) and **Chat** (the cluster's global chat, live, and the muted players) | **Mute** and **Unmute** a player, from **Online now** or **Chat**; the rest is read only ([sections 6](#6-players-and-factions) and [7](#7-chat-and-mutes)) |

**Toolbar along the bottom:**

| Page | What it is for |
|---|---|
| **Server setup** | Plan a new server: name, port, universe, mod list (search, order, paste Workshop IDs). It exports a plan file; it doesn't change a running server. |
| **Universe editor** | Draw planets, moons and sectors in a plan file. Nothing is written until you choose **Save**. |
| **Maintenance** | **Backups**, **Cleanup**, **Transfers & holds**, **Admin** (ranks, bans, audit log, plugin commands), **Server updates**. See sections 3, 4, 5, 8, 9 and 10. |
| **Settings** | **Kits** (make and edit kits, section 6), **Block refresh**, **Restart lobby**, **Server rules** (the message of the day and the welcome message), **Player panel** (the panel switches, section 9), **Arcade prizes** (the weekly prize switch, section 9), **Backups** (whole-server backups: back up now, the schedule, before restarts, how long to keep them; section 4) |
| **Guide** | Twelve short how-tos inside the app |

**What the words on screen mean:**
- **Unavailable**: Heimdall doesn't know this yet, so it shows nothing rather than guessing. For example, the player count is *Unavailable* until the servers have reported their players. It is never shown as zero.
- **Not available yet** (amber, on a Maintenance section): that feature isn't switched on in this install. The line says what's missing, for example "no backup vault".
- **Needs the operator token**: the app was started without your password file. Start it through `Start-Heimdall.ps1`.
- **Busy writing to disk, so nothing was changed**: try again in a moment.
- **May or may not have been saved… Refresh**: the Controller took too long to answer. Choose Refresh to see what happened before you try again.

> **Not yet:**
> - Server setup and the Universe editor make plan files only. The one exception is a world you import: **Create cluster from this world** turns it into your servers' worlds ([section 13](#13-moving-your-existing-world-into-heimdall)).

## 3. Servers: start, stop, restart, updates

**Start, stop, restart, kill.** Use the **Servers** page. Buttons appear only when they make sense: **Start** when a server is stopped or faulted, **Stop** and **Restart** while it runs, **Kill** whenever there is a process.

- **Stop** and **Restart** always save first, and Heimdall checks the save really reached disk before it stops the server. If the save can't be proven, the stop is **held**: the server keeps running, nothing is lost, and the card shows why.
- **Kill** ends the server at once **without saving**, and it stays down. It asks you once first (**Kill <server> without saving**). Use it only for a server that is stuck.
- **A crashed server is restarted automatically**, after 10 s, then 20 s, then 40 s, up to 5 minutes. After three crashes in 15 minutes it stops trying and shows **faulted**. Heimdall writes a plain-words report to `data\logs\incidents\<time>-<server>.md`: what happened, the last lines of the server's logs, and what to do. When you've dealt with it, press **Start**; that also clears the report from the page.

**Stop or start everything:** `.\Stop-Heimdall.ps1` saves and stops every server, then closes the app and the Controller. Run `.\Start-Heimdall.ps1` to bring it all back. If Heimdall is already running, a second start refuses and tells you to stop first.

**Scheduled restarts.** In `data\supervisor.toml`, under a server's `[[instance]]` block:

```toml
[instance.schedule]
daily_utc = ["04:00"]                 # and/or every_seconds = 21600
countdown_seconds = [600, 300, 60, 10]
message = "Server restart in {time}. The world will be saved first."
```

Players see the countdown in global chat. Then the server saves (verified), stops and comes back. A scheduled restart is never counted as a crash. Restart Heimdall after you edit the file.

**Game updates.** Heimdall never updates the game behind your back, and never on a plain start. An update has four steps:
1. **Stage**: download the new build to a separate folder.
2. **Canary**: test it on a copy of your world: it boots, the clock runs, it saves, it stops cleanly.
3. **Promote**: make it the build your servers use.
4. **Roll out**: restart the servers one by one, each with a countdown, each on the new build.

Promote, Roll out and Roll back are on **Maintenance → Server updates**. Staging and the canary are commands; the exact commands are in [`OWNER-TESTS.md`](../dist/bundle/OWNER-TESTS.md) test 6. You need Valve's `steamcmd.exe` in `data\steamcmd\`.

If a server doesn't come back during a roll-out, the roll-out stops there, and the servers after it are untouched. **Roll back** switches back to the previous build, then you restart.

> **Note:**
> - Stage, canary, promote and roll back have been proven on a real server, but only with the same build, since no newer one existed yet.
> - The full roll-out has been tested, but not yet run on real servers.
> - There is no automatic roll-back: when a roll-out stops, you choose what to do.

Details: [`rust/README.md`](../rust/README.md) (supervisor, operator API, updates) and `HOST-UPDATE-DESIGN.md`. That design also describes parts that are not built yet.

## 4. Backups and restore

**What is backed up.** A backup is one **grid group**: a ship or station, with everything attached to it by connectors, rotors, pistons and hinges. A "whole-server backup" is one such backup for every player's grid group on the server. Neither is a copy of the world file; for that, copy the world folder while the server is stopped.

**When backups are made:**

| When | Status |
|---|---|
| Before every cleanup removal (section 5) | always, automatic (player grids only) |
| Before every `!grids delete` | always, automatic. The delete only goes ahead if the backup is verified and matches exactly. |
| **Back up now** (0.2.0) | when you press it: **Settings → Backups** |
| **On a schedule** (0.2.0) | off by default. Every N hours, or at set times each day: **Settings → Backups** |
| **Before each scheduled restart** (0.2.0) | off by default. Switched on in **Settings → Backups** |
| When you start a one-grid backup job | through the Controller ([`BACKUP-JOBS.md`](../BACKUP-JOBS.md)) |
| Older per-faction or per-player schedules (0.1) | off by default, set up through the Controller (BACKUP-JOBS.md). They keep their own keep rules. |

Backups are kept in each server's `heimdall\backups\vault\`. A backup only counts once it is completely written and verified.

**Two rules that always apply:**
- **Only player grids are backed up.** That means only a grid group with at least one grid a player owns or built (the test is in section 5, "Only player ships are backed up"). NPC grids, pirates, encounters and unowned grids are never backed up. When Heimdall can't tell who owns a grid, it backs it up, to be safe.
- **Economy trade stations are never touched.** No backup, cleanup or restore ever acts on an NPC faction's trade station. A player's ship docked to one is still that player's ship, and is backed up on its own.

### Whole-server backups (0.2.0): Settings → Backups

Open **Settings → Backups**. Pick a server at the top, or **All servers**.

**Back up now.** This backs up every player's ship and station on that server at once. With **All servers** chosen, the button is **Back up all servers now**, and it starts one backup per server, side by side. The status shows when each is done. While a server's backup is running, it can't be started again: the button waits, and the app says one is already running. Some grids are skipped, and the status counts each kind:
- **A ship with a pilot in the seat.** It is moving, so its backup could be torn. It is backed up next time.
- **A ship that hasn't changed** since its last whole-server backup. That one is still good, and skipping it keeps an idle server from filling the disk.
- **NPC, trade station and unowned grids.** They are never backed up (above).
- **Projections (holograms).** They aren't real grids.

A grid that fails to back up is counted ("some failed"), and the rest go on. Backing up never changes the world and never saves it.

**The schedule.** Choose one:
- **Off** (the default).
- **Every N hours**, 1 to 168. Counted from when the last scheduled backup started, not from midnight.
- **Daily**, at up to 8 times, written `HH:MM` in **UTC** (like scheduled restarts). The app also shows them in your own time.

A saved change takes effect within 30 seconds, with no restart. A server that is stopped when its backup is due is skipped and tried again shortly after. If the Controller itself was down when one was due, the missed backup runs once when it comes back, not once for each missed time.

**Before each scheduled restart.** When this is on, the server is backed up during its restart countdown.
- It happens only for a **scheduled** restart. It doesn't happen for a crash restart, a restart you start by hand, or an update.
- **The restart never waits for it** past the countdown, and it waits at most 5 minutes. If the backup is slow, fails, or the Controller can't be reached, the restart goes ahead on time anyway. **Settings → Backups** shows the backup it made, marked *(before a scheduled restart)*; the supervisor log (`data\logs\supervisor-*.log`) has a `restart-backup outcome=` line for every attempt, including skipped or failed ones.
- It needs the `backup` plugin on that server.

**With cleanup.** This is always on, and the switch is only there so you can see it: a cleanup always backs up a player's grid before removing it (section 5).

**How long to keep whole-server backups.** These rules apply only to whole-server backups.

| Setting | Range | Default | Meaning |
|---|---|---|---|
| **Per ship** | 1 to 100 | 5 | keep this many backups of each ship; older ones go |
| **Days** | 0 to 365 | 14 | backups older than this go. 0 means no age limit |
| **Vault cap, GiB** | 0 to 10000 | 0 (no cap) | when the server's whole backup folder is bigger than this, the oldest whole-server backups go first, until it fits |

The rules run after every whole-server backup, and once a day on their own. Even when a rule says a backup should go, Heimdall **always keeps**:
- each ship's **newest** good backup. "Ship" means each grid on its own, so docking and undocking don't make extra backups that can never be removed;
- the backups the current run just made;
- a backup that hasn't been verified yet;
- a backup that is being restored, waiting to be restored, or was restored from;
- the backup of a ship that moved to another server, or that its owner took apart or merged away. Staff may still need it.

**They never touch** manual one-grid backups, cleanup backups, Fix ship backups or the older 0.1 schedules' backups. Those are kept until you remove them.

**"Over the vault cap".** Sometimes the folder is still bigger than the cap after every backup the rules may delete is gone. Everything left is a backup Heimdall always keeps (the list above). The status then shows **Over the vault cap**, and nothing more is deleted. To fix it, raise the cap, or keep fewer backups per ship. The cap counts everything in the folder, including the manual, cleanup and Fix ship backups the rules never remove.

**One setting for every server, or one per server.** With **All servers** chosen, **Save for all servers** sets the default every server uses. With one server chosen, **Save for this server** gives that server its own settings, which win over the default. The line under the buttons says which one a server is using. **Use the All servers settings** removes a server's own settings, and it goes back to the default.

**Cleanup exemptions keep grids from cleanup only.** A grid that a cleanup policy exempts (section 5) is still backed up by whole-server backups if a player owns it.

**Restoring a whole-server backup** works like any other backup: find it in **Maintenance → Backups** and restore it (below). Each ship is its own backup, so you restore ships one at a time.

> **Note:**
> - Back up now (from the app and through the Controller), the keep rules, docking and undocking, and a trade station with docked ships have all been run on a real dedicated server, but with no players online. The "pilot in the seat" skip and a playtest with several players are still to come.

**Restoring, as a player or moderator, in game:**
- `!backup list`: your own backups, newest first, up to 20. Moderators and above can add a player name or Steam ID to see someone else's.
- `!backup restore <id>`: brings back **your own** grid, near you.
  - **Once per backup.** Asking again for the same backup answers *already restored for you* and spawns nothing, even if the copy was changed or ground away since.
  - **One restore every 10 minutes** per player, across all their backups.
- Admins and owners can restore **any** backup, at its original spot. Add `here` to restore it near yourself. These rules don't limit them, but they can't restore while a copy is still in the world either.
- Moderators can restore **any player's** backup, near themselves. The two rules above still apply to them. They can restore another player's Fix ship backup (below), but not one of their own: for their own ships they count as a player.

**Three things a player can't restore, so backups can't be used to copy ships:**
- **A Fix ship backup.** Fix ship takes a backup before it reloads the ship. Only staff (moderators and up) can restore that backup. Otherwise a player could fix a ship, grind it down for parts, restore it and repeat. The player is told: "Ships fixed with Fix ship can only be restored by staff."
- **A ship a player took apart.** The server keeps count, even across restarts, of how much of an archived ship **any player** grinds off: its owner, a friend, an alt account or an enemy, by hand or with a ship grinder (whoever built or owns the grinder). So an enemy grinding 10% of your ship off also makes its backup staff-only: ask a moderator, who can restore it. If, since a backup was taken, that reaches 10% of the ship (by block count, or by what the blocks are worth, so grinding off only the reactors and thrusters counts) and the ship is later gone, however it finally disappears, a player can't restore that backup; staff (moderators and up) still can. The player is told: "This ship was taken apart by a player, so only staff can restore it." You can change the 10% (see "Every owner switch" below). Grinding before a backup was taken (a refit) never counts against it. Pieces a ship splits into count as the ship.
- **A ship merged into another grid.** When a merge joins an archived ship into any other grid, whoever owns that grid, the ship's blocks live on there, so a player can't restore it. The player is told: "This ship was taken apart or merged by its owner, so it can't be restored." An admin still can.
- A ship lost any other way (destroyed by weapons, NPCs or a collision, removed by cleanup, lost to a crash or a bug, ground by an NPC or by something with no owner) **can** still be restored by its owner. That is what player backups are for.

**Restoring from the app:** **Maintenance → Backups**. Search by owner, subject, schedule or cleanup run, choose **Inspect**, then **Restore…**. Choose **original** (exactly where it was) or **forced** (where it was if clear, otherwise the nearest clear spot), then confirm.

**What restore refuses, so nothing is ever duplicated:**
- The original grid is still in the world.
- A copy from an earlier restore of that backup is still in the world, **even if it has been changed since** (`copy-exists`). Early versions counted a copy only while it was unchanged, so grinding one block off it let a second restore through; that is fixed.
- The same grid has already been restored. Asking twice spawns nothing the second time.
- A player (not an admin) asks for a backup that was already restored once (`player-restore-used`), or restored another backup less than 10 minutes ago (`player-cooldown`).
- A player (not staff) asks for a Fix ship backup (`player-restore-fix-archive`).
- A player (not staff) asks for a ship that players took apart (`player-removal`; staff can restore it).
- A player or moderator asks for a ship that moved to another server, or that was merged into another grid (`original-departed`; the job shows `departedSource`: `transfer`, `migration` or `removed-by-owner`).
- There's no clear space.
- The backup needs blocks or mods the server doesn't have.
- The backup is damaged.

Each refusal is shown in the job's outcome (see [section 11](#11-troubleshooting)).

> **Note:**
> - Restoring near a player has never been tested with a real player in game (the player test, `CLIENT-TEST-L2.md`, is waiting to be run).
> - **Maintenance → Backups** lists the backups of the servers `Start-Heimdall.ps1` set up, because it tells the Controller where each server's backup vault is.

## 5. Cleanup

Cleanup removes abandoned grids that match rules you write in a policy file. The rules can test:
- owner: unowned, owned, NPC-owned, or chosen owners;
- power: powered or unpowered;
- size: smallest and largest block count;
- age, and how long a grid has been idle;
- distance from players;
- protected zones.

**The safety rules:**
- **Always back up first.** A policy that doesn't say `archiveBeforeRemoval: true` is refused (`archive-first-required`). Every removed grid has a verified backup, which you can restore (section 4).
- **When in doubt, do nothing.** If Heimdall can't tell something, the grid is **held** (left alone). Examples: whether a player is near, who owns the grid, whether the data is fresh.
- **Check again right before removing.** A grid is skipped if, at that moment:
  - someone is seated in it;
  - it is moving between servers;
  - its owner or a faction member is online;
  - a player is in range;
  - it has changed since the plan was made.
- **At most 1–50 removals per run** (default 10). The run ends with a save that must reach disk.
- **Economy trade stations are never removed**, whatever the policy says. They are always held (`economy-station`).
- **Exemptions (0.2.0): NPC grids you always keep.** A policy can list NPC faction tags (`exemptFactions`) and NPC grid names (`exemptGridNames`) in its `filters`, for example `"exemptFactions": ["SPRT"], "exemptGridNames": ["Trade Hub*", "*Outpost*"]`. Each policy has its own lists.
  - **In the app:** **Maintenance → Cleanup**, after choosing a policy file, has **Grids to keep**: **NPC faction tags** and **Grid names to keep, one per line**. What you type there is used by the **Dry run** and **Apply…** you start from that page; **Save as…** writes it into a policy file. The read-only **Cleanup preview** and unattended cleanup use the Controller's own policy file (`data\cleanup-policy.json` for the preview), so edit that file to change them.
  - **Only NPC grids can be kept this way.** An NPC's grid is kept when it belongs to a listed NPC faction, or has a listed name. Players choose their own ships' names and can make a faction with any tag, so **a player's grid is never kept by an exemption**, whatever its name or tag. A listed tag that a player faction uses is ignored. The job's result lists it under `exemptTagsIgnored` (the app doesn't spell it out yet).
  - **Only that grid is kept,** with whatever is built onto it with rotors, pistons and hinges. A ship docked to it or landed on it is judged on its own.
  - Names can use `*` for "anything" and `?` for "one character", for example `Trade Hub*`. Capital letters don't matter, and the pattern must match the whole name.
  - Heimdall checks again right before removing, so an NPC grid renamed to a kept name in the meantime is kept.
  - Up to 100 of each. A tag is 1 to 8 characters, a name pattern 1 to 64. Refused: a pattern with no real letter in it (`*`, `?*`, `??`) and an entry that starts or ends with a space.
- **Only player ships are backed up.** A grid no player owns (a pirate, an encounter, an NPC faction's grid, or one with no owner) can still be removed by a policy that matches it, but it is **not backed up first**, so it can't be restored. A grid is a player's when one of its main owners has a Steam account, or when a player built any of its blocks. When Heimdall can't tell (for example the owner's player record was deleted by Keen's cleanup), it is treated as a player's and backed up. A grid group with any player-owned part counts as a player's and is backed up.

**Running a cleanup.** Use **Maintenance → Cleanup**. Pick the server and the policy file, then:
- **Dry run**: shows what would go, and changes nothing.
- **Apply…**: confirm **Archive and remove**.

The read-only **Cleanup preview** above it shows the candidates and why each is kept or held.

**Unattended cleanup** (on a schedule) is off unless the Controller is started with the unattended-cleanup settings in [`BACKUP-JOBS.md`](../BACKUP-JOBS.md). Each scheduled run is an apply with the same safety rules.

> **Note:**
> - Only grids can be cleaned up. Floating items show in the preview but nothing removes them yet. Heimdall's cleanup removes grids only; for floating objects, turn on Keen's trash removal in the world settings.
> - With a distance-from-players rule, an **empty server holds every grid**, because no player positions have been seen. That's the "when in doubt" rule.
> - The "someone seated / owner online / faction online" checks have not been tested with real connected players yet.
> - `Start-Heimdall.ps1` switches the **Cleanup preview** on for the first server (`alpha`) with the policy in `data\cleanup-policy.json`: every 5 minutes the `backup` plugin lists that server's grids, read only. The preview never removes anything. Unattended cleanup stays off (see above).

## 6. Players and factions

**Who is online, across the whole cluster.** Each server tells the Controller who is on it every 15 seconds, and straight away when someone joins or leaves. The Controller knows each player's Steam ID, name, faction tag, server, and when they joined.
- **Players → Online now** lists everyone, on every server, with their server, faction tag and how long they've been on, and **Mute** or **Unmute** for each. The **Sector map** shows the total and the count per server. In game, `!players` lists who's on that server.
- A server that stops reporting drops out after 45 seconds, so its players stop being counted.
- Right after the Controller starts, the count is held back (the Controller reports it as "warming") until every server has reported, so you never see a false zero. The app shows it as **Updating…**.

**Factions.** **Players → Factions** lists every faction, with **Show members** and their relations in plain words. **People → Look up** finds a player by Steam ID. These pages are read only.

**Keeping factions the same on every server.** The Registry plugin (`registry`, on every server by default) keeps player factions in step across servers: tag, name, description, members and ranks, and relations. It also keeps each player's identity in step (name, colour, model). The Controller is in charge: if two servers change the same faction at once, the first change wins and the other is put back. NPC factions aren't synced.

**Letting another faction respawn in a medbay.** Off by default. Turn it on with the `respawn` setting (`PUT /v1/commands/settings/respawn`, section 12; [`COMMANDS.md`](../COMMANDS.md) §15 has every field). The block's owner then writes a line like `[Heimdall.Respawn] allow=BLU,GRN` in the medical room's or survival kit's Custom Data. Only the owner's own save counts, or a faction leader's if you allow that. The permission ends by itself when the block changes owner or share mode, the owner leaves their faction, the block is ground down, merged or damaged, or someone else changes the Custom Data. A line left behind grants nothing to the next owner. Each respawn is followed by a cooldown (120 s by default). `GET /v1/respawn/points` lists every shared point on every server, and `DELETE /v1/respawn/points/<server>/<block>` revokes one. Grants, revokes and shared respawns are all in the audit log as `respawn.*`.

**Kits.** A kit is a bundle of items that players claim from the Heimdall panel in game, or with `!kits claim <id>`. Kits are free, or cost the player's own Space Credits. Each kit has:
- a cooldown: once ever, or again after a set time;
- a lowest rank that may claim it;
- optionally, a season. It shows as "coming soon" 3 days before it opens, and stays claimable for 1 day after it closes. A season can repeat every year. Times are UTC.

**Making and editing kits:** in the app, **Settings → Kits**. **New kit** opens the editor: an ID (used by `!kits claim`, fixed once saved), title, summary, items (one per line, like `Ingot/Iron 100`), price, how often (**Repeat** every so many hours, or **Once**), the lowest rank, an optional season, and **Enabled**. Each kit in the list has **Edit**, **Turn off** (or **Turn on**) and **Delete…**. The same can be done with the `/v1/kits/catalog` routes ([`COMMANDS.md`](../COMMANDS.md) §17 has every field). `GET /v1/kits/claims` is the claims log.
- **A claim is all or nothing.** The credits come off and the items go in together. If the server crashes before its next save, the claim is undone after the restart: nothing charged, nothing given, and the player may claim again.
- **Every claim is audited** as `kits.*`.
- **A claim stuck "reserved"** (a server that never came back) can be settled with `POST /v1/kits/claims/<id>/resolve`.

**PvE protection.** Off by default. With it on, players can't hurt each other's characters, ships or stations: weapons, turrets, missiles, warheads, grinding and ramming all do nothing between two players. Exceptions:
- Players in the same faction play as normal.
- Pirates, NPC factions and unowned or abandoned grids are fair game, and NPCs can still hurt players.
- Meteors, falls and the environment are unchanged.

Set it with `PUT /v1/commands/settings/pve` ([`COMMANDS.md`](../COMMANDS.md) §18). It can cover the whole cluster (`cluster`), whole servers (`nodes`), or spheres you place on one server (`zones`, each with a centre and radius in metres). Every change is in the audit log as `settings.put`. In PvE, players' turrets also stop aiming at other players. `GET /v1/pve/status?node=<server>&x=&y=&z=` tells you whether a spot is in PvE.

> **Not yet:**
> - The app has no PvE switch yet (L3); use the setting above. In game, the player panel shows a green badge ("PvE: whole cluster", "PvE: this server" or "PvE zone: <id>") where PvE applies.
> - The app has no page for shared respawn points yet; use the routes above.
> - Kits can't deliver ships or other grids yet, only items.
> - Moving a player's live session from one server to another isn't built. Moving the character a player left behind exists, but it's switched off by default (section 10).

Details: `CLUSTER-REGISTRY.md`, and [`COMMANDS.md`](../COMMANDS.md) §14 (presence).

## 7. Chat and mutes

**Cross-server chat.** When it's on, a player's global chat on one server also appears on every other server, with the server's name in front, like `[alpha] Ada`. Commands (anything starting with `!`) are never shared, and never shown to other players. Nothing is shown twice, even after a server restarts. A server that was down catches up on what it missed.

**Turning it on.** It is **off** in a new install. There's no switch in the app yet; turn it on once with the command in [section 12](#12-talking-to-the-controller-directly):

```powershell
Invoke-RestMethod -Method Put -Uri "$c/v1/commands/settings/chat" -Headers $h -ContentType application/json -Body '{"bus": true, "prefix": "[{node}]"}'
```

The servers pick the change up within 30 seconds. `prefix` is what goes before a remote player's name, at most 32 characters; `{node}` becomes the server's name.

**Watching chat.** **Players → Chat** shows the cluster's chat live. Each message has **Mute** (or **Unmute** if its author is muted), and **Muted players** below it lists every mute in force, with **Unmute**.

**Mutes.** A mute stops a player's **global chat on every server**. Commands still work.
- In game, moderator or above: `!mute <player|steamId> [minutes] [reason]`, for example `!mute Griefer 30 spamming`. Leave out the minutes for a mute that lasts until lifted; the most is 43,200 minutes (30 days). Lift it with `!unmute <player|steamId>`.
- You can't mute someone of your own rank or higher.
- A muted player's message isn't sent anywhere, and they get a private notice.
- A mute made on one server reaches the others within about 10 seconds.
- **In the app:** **Mute** on **Players → Online now** or **Players → Chat**. Choose how long (**1 hour**, **1 day** or **Until unmuted**) and give a reason (it goes in the audit log), then confirm. **Unmute** asks once too. For another length, use `!mute` or section 12.

Details: [`COMMANDS.md`](../COMMANDS.md) §12.

## 8. Ranks, bans and every command

**Ranks**, lowest to highest: **player** (everyone, by default), **moderator**, **admin**, **owner**. You can also make your own ranks: a base rank, plus extra commands it may use, or commands it may not.

- **Give someone a rank:** **Maintenance → Admin**. Enter their Steam ID and the rank, then **Assign rank**. **Remove rank** puts them back to player.
- **The owner rank** isn't in the app's list, and `!promote` refuses it. Give it once through the Controller (section 12's first line sets `$c` and `$h`):

  ```powershell
  Invoke-RestMethod -Method Put -Uri "$c/v1/commands/subjects/7656119XXXXXXXXXX/rank" -Headers $h -ContentType application/json -Body '{"rank": "owner"}'
  ```

- **Your own rank** (here `helper`) is made through the Controller too; the app has no form for it yet. Once made, it is in the app's rank list and you assign it as above:

  ```powershell
  Invoke-RestMethod -Method Put -Uri "$c/v1/commands/ranks/helper" -Headers $h -ContentType application/json -Body '{"base": "moderator", "grants": ["give"], "denies": ["tp"]}'
  ```

  The base is `player`, `moderator` or `admin`. Grants and denies are command names such as `say`, `kick`, `tp`, `grids.list`. `DELETE /v1/commands/ranks/<name>` removes a rank nobody holds.
  - **Base a staff rank on moderator, not player.** Staff can't act on anyone of their own rank or above, and a rank based on player counts as a player. So a player-based rank with `kick`, `mute` or `tp` granted is refused (`target-outranks`) against every player.
- **In game:** `!promote <player|steamId> [rank]` and `!demote`. Moderators and up can use them, but never to raise someone to their own rank or above.
- **The server console** (Keen's Remote API chat) is a "player" until you give it a rank. In **Admin**, type `console` in place of a Steam ID.

**Staff tools in the player panel.** Staff (moderators and up, or a rank you gave a staff command) get an **Admin** page in the in-game panel. It shows only the commands their rank may use. Every button is checked again by the server, exactly like the chat command, and goes in the audit log.
- **"Are you sure?"** Kick, ban, delete grids, give, promote and demote ask first. This only guards against slips. The real check is the rank, every time.
- **Protected players.** Staff can't act on anyone of their own rank or above, from the panel or from chat. A rank you made from **player** with an extra staff command (say a "helper" who may `!mute`) can use it on plain players only, never on another helper, a moderator or anyone above. That includes teleporting to someone with `!panel goto` or the **Teleport** button.
- **The give list is a shortcut, not a limit.** You can choose which items the **give** tool offers first (up to 64; a default list of components, ingots and ores is built in). There's no switch in the app yet; use [section 12](#12-talking-to-the-controller-directly):

  ```powershell
  Invoke-RestMethod -Method Put -Uri "$c/v1/commands/settings/staff" -Headers $h -ContentType application/json -Body '{"giveItems": ["Component/SteelPlate", "Ingot/Iron"]}'
  ```

  Anyone whose rank may use `give` can still give **any** item, with the panel's **Search all items** or with `!give` in chat. To stop a rank giving items, don't let it use `give`.

**Bans** cover the whole cluster: a banned player is disconnected when they join any server.
- In the app: **Maintenance → Admin**, Steam ID and reason, then **Ban…**, or **Unban**. An app ban takes effect at the player's next join: someone already online stays on until they leave. To remove them now as well, `!kick` them or use `!ban` in game.
- In game: `!ban` (bans and disconnects at once) and `!unban`.

**The audit log.** **Maintenance → Admin** shows who ran what, when, on which server, and whether it was allowed. Every command, allowed or refused, is recorded, including ones from plugins.

**Every command.** Players type these in chat. Nobody else sees the command; only the sender gets the reply. `!help` lists what your rank may use; `!help <command>` shows one.

| Command | Lowest rank | Example | What it does |
|---|---|---|---|
| `!help [command]` | player | `!help backup restore` | Lists your commands, or explains one |
| `!motd` | player | `!motd` | Shows the message of the day |
| `!players` | player | `!players` | Who is online on this server |
| `!vote restart` / `day` / `yes` / `no` | player | `!vote day` | Start or answer a vote. Only online players count. A passed `day` vote sets daytime. A passed `restart` vote restarts the server: a 30-second countdown in chat, then it saves and restarts (see the Note below). |
| `!backup list [player]` | player | `!backup list` | Your backups (others' for moderator+) |
| `!backup restore <id> [here]` | player | `!backup restore j-42` | Restore your grid near you (any grid for admin+) |
| `!kick <player> [reason]` | moderator | `!kick Bob afk` | Disconnect a player |
| `!mute <player> [minutes] [reason]` | moderator | `!mute Bob 30 spam` | Mute global chat on every server |
| `!unmute <player>` | moderator | `!unmute Bob` | Lift a mute |
| `!tp <player>` / `!tp <player> here` / `!tp <x> <y> <z>` | moderator | `!tp Bob here` | Teleport yourself or a player |
| `!grids list [player]` | moderator | `!grids list Bob` | List grids |
| `!grids stop <id or name>` | moderator | `!grids stop Drifter` | Stop a grid and everything attached |
| `!say <text>` | moderator | `!say Event at 8pm` | A message from the server to everyone |
| `!promote <player> [rank]` / `!demote` | moderator | `!promote Ann moderator` | Change a rank (never to your own or above) |
| `!ban <player or steamId> [reason]` | admin | `!ban Bob griefing` | Ban from the whole cluster and disconnect |
| `!unban <steamId>` | admin | `!unban 7656119…` | Lift a ban |
| `!grids delete <id or name>` | admin | `!grids delete Wreck` | Back up (verified), then delete, then confirm it's gone |
| `!save` | admin | `!save` | Save, and confirm it reached disk |
| `!give <player> <Type/Subtype> [amount]` | admin | `!give Ann Ingot/Iron 500` | Put items in a player's inventory |

Short cooldowns stop command spam, for example 30 seconds for `!save`.

**Votes** run on one server at a time and count only the players online on that server. By default a vote lasts 60 seconds, passes when yes votes reach 60 % of the players online there (rounded up) and never fewer than 2, and the same kind of vote can't start again for 10 minutes. So **a player alone on a server can't pass a vote**. To change it, `PUT /v1/commands/settings/votes` (section 12; `COMMANDS.md` §9): fields you leave out go back to their defaults.

**Settings** (vote thresholds, auto-messages and scheduled saves, the message of the day, and the welcome message on join) are explained in [`COMMANDS.md`](../COMMANDS.md) §9. The message of the day and the welcome message are on **Settings → Server rules** in the app; the others are changed through section 12.

> **Note:** when a `!vote restart` passes, the server saves and the Controller records a restart request. The supervisor acts on it within about 5 seconds, because `act_on_votes = true` under `[restart]` in `data\supervisor.toml` is the default: players get the countdown from `announce_seconds` (30 s, then 10 s), the world is saved, and the server restarts. Set `act_on_votes = false` to have a passed vote only save. This has been proven in the supervisor's tests against a real Controller, but not yet on a live server with real players. The other mode, `restartMode: "exit"`, makes the server save and exit; it isn't proven together with the supervisor.
>
> **Note:** the in-game player commands have been proven on real servers with scripted chat. A test with a real game client is prepared but not run yet (`CLIENT-TEST-L5.md`).

A page you can paste into your Discord for players: [`PLAYER-COMMANDS.md`](PLAYER-COMMANDS.md).

## 9. Plugins

**Heimdall's own plugins** come in the zip, and the supervisor installs them for you on every start. You never copy DLLs by hand. To turn one off for a server, remove its name from that server's line in `data\supervisor.toml`, then stop and start Heimdall:

```toml
plugins = ["fence", "destination", "backup", "commands", "panel", "registry"]
```

| Plugin | What it does |
|---|---|
| `commands` | Chat commands, ranks, bans, mutes, cross-server chat, player presence |
| `backup` | Backups, restore, cleanup |
| `panel` | The in-game player panel (`!panel`). Needs `commands`, and players need the client mod (below) |
| `registry` | Factions and player identities kept the same on every server (section 6) |
| `fence`, `destination` | Moving grids between servers safely (section 10) |
| `spawn` | Lab use only; not in the default list, and never add it on a real server |
| `arcade` | Arcade tokens (`!arcade`). **Off unless you add it**; see "Arcade" below. Needs `commands` |

To check that the plugins loaded, search the newest `SpaceEngineersDedicated_*.log` in each server's instance folder for `Plugin Init`.

**Every owner switch, in one place.** What you can turn on or off, where, and what it is when you haven't touched it:

| Switch | Where you set it | Default | What it does |
|---|---|---|---|
| **Plugins per server** | `data\supervisor.toml`, that server's `[[instance]]`: `plugins = [...]` | `fence`, `destination`, `backup`, `commands`, `panel`, `registry` | Which of Heimdall's plugins that server loads. Remove a name to turn one off. Restart Heimdall after a change. |
| **Player panel: Fix ship** | the app: **Settings → Player panel** (or section 12, "Panel" rows) | on | Players can reload a stuck ship of theirs (a backup is taken first). Off: no **Fix** button, and `!panel fix` says "Fix ship is turned off on this server." It also needs the `backup` plugin: without it, the panel shows no **Fix** button either. |
| **Player panel: Games page** | the app: **Settings → Player panel** (or section 12) | off | Shows the **Games** page (arcade chips, read-only). Off: no **Games** page, and `!panel games` says "The arcade is not open on this server." |
| **Player panel: spawn point** | the app: **Settings → Player panel** (or section 12, with `"spawn": {"x": ..., "y": ..., "z": ...}`) | not set | Where **Teleport to spawn** takes players (world metres). Not set: the Teleport page says "This server has no spawn point to teleport to." |
| **Player panel: keep limit** | the app: **Settings → Player panel** (or section 12, with `"keepLimitHours": 24`) | no limit | How often a player may keep one respawn ship: a whole number of hours, 0 to 168 (one week). A larger value is refused: "The keep limit must be a whole number of hours from 0 to 168 (one week)." A value over 168 saved by an older version is read as 168, and the settings show a note until you save again. |
| **Backups: how much players may grind off** | each server's `heimdall\backups\backup-settings.json`: `{"ownerRemovalPercent": 10}` (create the file if it isn't there) | 10 | How much of an archived ship (by blocks, or by what they're worth) players may grind off after a backup was taken (the owner, friends and enemies together) before only staff can restore that backup, once the ship is gone. Higher is gentler on owners, lower is stricter against copying ships. A whole number from 1 to 100; anything else is read as 10. Restart that server after a change. The server's backup log says which value it uses (`owner-removal-share`). |
| **PvE** | the app (not yet: `PUT /v1/commands/settings/pve`, section 6) | off | Players can't hurt each other or each other's grids: everywhere, on chosen servers, or inside zones. The panel shows a green PvE badge where it applies. |
| **Heimdall client mod for every player** | `data\supervisor.toml`, at the top: `client_mod = <your Workshop ID>` | off | Every server adds the published Heimdall client mod to the world a joining player downloads, so every player gets it (and the panel) automatically. Moves no one by itself. Restart Heimdall after a change. |
| **Player transfer** | `data\supervisor.toml`, at the top: `player_transfer = true` and `client_mod = <your Workshop ID>` | off | Moves players between your servers: a ship with seated players, a logged-off player's parked character, and players crossing a boundary. Ordinary grid transfers work without it. Publish the client mod first (below): every player downloads it with the world. Every server's `plugins` must include `commands` (the default). Players are registered automatically and sent back to their home server if they join another one (section 10). Set `public_host` (or `.\Start-Heimdall.ps1 -PublicHost <address>`) so players outside your network can be sent home. Restart Heimdall after a change. |
| **Arrivals at once** (per server) | `data\supervisor.toml`, that server's `[[instance]]`: `max_arrivals = 1` to `16` | unset (2) | How many incoming transfers that server works on at the same time (each is one grid group, ship or character); the rest wait their turn. |
| **Arcade** | the Controller: `PUT /v1/arcade/settings/enabled` with `{"value": true}` (section 12; buying also needs `buying_enabled` and `home_nodes`) | off | Arcade tokens and the daily gift (`!arcade tokens`, `!arcade gift`). Off unless you add `"arcade"` to a server's `plugins` line; for turning it on and buying, see **Arcade (off by default)** below. Play money only. |

**When something is off, players are told plainly.** A page or command for a feature that is off, or not running on that server, says so ("Kits are not running on this server.", "The arcade is not running on this server.") and offers no button that would only fail.

**The panel's settings** (the four "Player panel" rows) are for the whole cluster, or for one server, where they win over the cluster's. A change takes effect when that server next starts, so restart it after you change one. Every change is in the audit log.

Environment variables (`HEIMDALL_PANEL_FIX`, `HEIMDALL_PANEL_GAMES`, `HEIMDALL_PANEL_SPAWN`, `HEIMDALL_PANEL_KEEP_LIMIT_HOURS`) do **not** work on a real install: the supervisor removes every `HEIMDALL_*` variable before it starts a server. They are only for the lab.

**Arcade (off by default).** Players get a free daily gift of tokens (`!arcade gift`). On your home servers they can also buy tokens with Space Credits and cash them out again (`!arcade buy 5`, `!arcade sell 5`). It is never real money. The Controller keeps the tokens in its own `arcade.db` beside `authority.db`. A server crash never loses or doubles credits: the next start puts them right.

To turn it on:

1. Add `"arcade"` to the server's line in `data\supervisor.toml`, for example `plugins = ["fence", "destination", "backup", "commands", "panel", "registry", "arcade"]`. Then stop and start Heimdall.
2. Switch it on at the Controller (section 12's first line sets `$c` and `$h`):

   ```powershell
   Invoke-RestMethod -Method Put -Uri "$c/v1/arcade/settings/enabled" -Headers $h -ContentType application/json -Body '{"value": true}'
   ```

   The daily gift now works on every server that has the plugin.
3. Optional: buying and cashing out. Name your home servers, confirm once that no real money is involved, then switch buying on:

   ```powershell
   Invoke-RestMethod -Method Put -Uri "$c/v1/arcade/settings/home_nodes" -Headers $h -ContentType application/json -Body '{"value": ["alpha"]}'
   Invoke-RestMethod -Method Post -Uri "$c/v1/arcade/no-real-money" -Headers $h -ContentType application/json -Body '{"confirm": true, "by": "owner"}'
   Invoke-RestMethod -Method Put -Uri "$c/v1/arcade/settings/buying_enabled" -Headers $h -ContentType application/json -Body '{"value": true}'
   ```

   The defaults are 1,000 SC to buy a token and 800 SC to cash one out. `Invoke-RestMethod -Uri "$c/v1/arcade/settings" -Headers $h` shows every setting.

To check it loaded, look for `Plugin Init: Heimdall.Native.Arcade` in the server's log, and `Heimdall.Arcade` lines after it. Then type `!arcade tokens` in game.

**Arcade games (each one off until you approve it).** Seven games come with the arcade plugin, all closed: Blackjack (`blackjack`), Klang Chess (`chess`), Snake (`snake`), Tower Drop (`tower_drop`), Uranium Rush (`uranium_rush`), Tower of Hanoi (`hanoi`) and Mine Sweep (`mines`). Approve each game you want, at the Controller:

```powershell
Invoke-RestMethod -Method Put -Uri "$c/v1/arcade/games/blackjack" -Headers $h -ContentType application/json -Body '{"approved": true, "by": "owner"}'
```

- Use another game's id (above) in place of `blackjack` for the others. `"approved": false` closes a game again.
- `"where": "home"`, `"lobby"` or `"both"` (the default) limits a game to your home servers or the lobby.
- For blackjack and chess wagers, `"minBet"` and `"maxBet"` set the stake range in tokens (blackjack defaults to 1–100), and `"turnSeconds"` sets the turn clock (default 60).
- `Invoke-RestMethod -Uri "$c/v1/arcade/games" -Headers $h` lists every game and its settings. Every change is in the audit.

Players type `!arcade games` to see what is open, `!arcade blackjack 5` to play a hand, `!arcade chess ai easy` to play the computer, `!arcade hanoi new` or `!arcade mines new easy` for the puzzles, `!arcade board` for the weekly boards, and `!arcade limit 50` or `!arcade exclude 7` to limit themselves. The house edge of blackjack is about 2 %.

> **Not yet:** Snake, Tower Drop and Uranium Rush have weekly boards, but the client mod has no screen to play them on, so players can't play them in this build and their boards stay empty. The panel's **Games** page lists at most six games, so it may leave Mine Sweep out; `!arcade games` lists all seven.

**Weekly prizes (off by default).** **Settings → Arcade prizes** has the **Weekly prizes** switch and a tick for each board. The boards always rank players; the switch decides whether a week pays out **when it closes** (Monday 00:00 in the cluster's time zone, UTC unless you changed `day_timezone`). A week that closes while prizes are off is never paid later. The default prizes are 50, 30 and 20 free tokens for 1st, 2nd and 3rd on Snake, Tower Drop, Uranium Rush, Tower of Hanoi and Mine Sweep; players tied on score share the place and split the prize. Prizes are play tokens, never cashable. The casino board (blackjack winnings) and the chess rating pay nothing.

**Publishing the client mod to Steam (once, about 15 minutes).** Players see the panel, and are moved between servers, through Heimdall's own small workshop mod. You publish it once from your PC; after that, servers hand it to joining players automatically, and nobody subscribes by hand.

1. Copy `client-mod\HeimdallClient` from your Heimdall folder to `%AppData%\SpaceEngineers\Mods\HeimdallClient`.
2. In Space Engineers, start a new offline world with the local mod **HeimdallClient**. Type `!panel`: the panel opens as a preview. If a script error box appears instead, don't publish; send the error text.
3. In the **Mods** screen, select **HeimdallClient**, click **Publish**, and choose **Public** with the tag `Script`.
4. Note the workshop ID (the number at the end of the item's URL), and keep the `%AppData%\SpaceEngineers\Mods\HeimdallClient` folder: re-publishing from it updates the same item.

The full steps, and what to do when something goes wrong, are in [`PUBLISHING.md`](../client-mod/PUBLISHING.md).

**Giving every player the mod (after you publish).** Add one line near the top of `data\supervisor.toml`, before the first `[section]`, then stop and start Heimdall:

```toml
client_mod = 1234567890   # your workshop ID from step 4
```

Set `client_mod` and every player downloads the Heimdall mod automatically: every server adds it to the world a joining player downloads (your world save isn't changed), so players get the panel without subscribing. It moves no one; player transfer stays off until you also turn it on below. `client_mod = 0` is refused.

**Turning player transfer on (after you publish).** Moving players between servers is off until you turn it on. Add two lines near the top of `data\supervisor.toml`, before the first `[section]`:

```toml
player_transfer = true
client_mod = 1234567890   # your workshop ID from step 4
```

Then stop and start Heimdall. Start-Heimdall prints "player transfer is on". Without `client_mod` the supervisor refuses to start and says why. To turn it off, delete the two lines and restart. See section 10 and [`PUBLISHING.md`](../client-mod/PUBLISHING.md) step 6.

**Plugins from other people.** Heimdall loads plugins written for Keen's own plugin interface (`IPlugin`), and the Heimdall SDK adds ranks, audited commands and events. [`PLUGIN-ECOSYSTEM.md`](../PLUGIN-ECOSYSTEM.md) explains how.

A plugin built on the SDK can add its own chat commands, like `!sample hello`. They go through the same rank check and audit log as Heimdall's own; a plugin can't skip them. In **Maintenance → Admin → Plugin commands** you can change the rank a plugin command needs (**Set level**), or turn it off (**Disable**). Your choice always wins over the plugin's.

**Adding a plugin from someone else.** In `data\supervisor.toml`, under that server's `[[instance]]`, add the plugin's DLL, and any DLLs it needs beside it:

```toml
extra_plugins = ['C:\SE plugins\Acme.Plugin.dll']
extra_plugin_files = ['C:\SE plugins\Acme.Helpers.dll']
```

The supervisor copies them into that server's `heimdall\plugins` folder, checks them before each start, and loads them after Heimdall's own. To accept only the exact file you checked, pin it: `extra_plugins = [{ path = 'C:\SE plugins\Acme.Plugin.dll', sha256 = '<the SHA-256 from Get-FileHash>' }]`; any other version is then refused. Stop and start Heimdall after a change.

> **Note:** `extra_plugins` has been proven in the supervisor's tests and with a real third-party plugin on a live lab server (Performance Improvements, below).

**Performance notes.** Performance Improvements 1.11.21 loads harmlessly beside Heimdall but disables itself on Keen build 26815074 (its code-change check); wait for a PI release that supports your game build.

## 10. Transfers and the holds review

**What a transfer is.** A grid moving from one server to another. It moves together with everything attached to it, and the owners carry over by Steam ID.

**The one rule that matters:** there is only ever **one** copy. The old server deletes its copy only after the new server's save of the grid has reached disk. A crash or restart on either side at any moment still ends with exactly one copy. During the move the grid is frozen: nobody can build on it, grind it, change its inventory, rename it or switch its blocks.

**Holds.** If anything during a move doesn't add up, Heimdall stops and waits for you instead of guessing. That's a **hold**. Examples:
- a save can't be proven;
- the grid's structure doesn't match;
- a connected grid went missing;
- the group changed during the move.

Nothing is lost while a transfer is held.

**Reviewing a hold:** **Maintenance → Transfers & holds**. Each hold says in plain words what went wrong, on which server and when. Choose one:
- **Release**: carry on. Use it when the save was only slow to prove.
- **Retry**: run the failed step once more.
- **Abandon**: cancel the move. The grid stays on its old server and is unfrozen. You can only abandon before the new server was told to take the grid; after that, Heimdall refuses, because the grid may already exist there.

You can add a note to each choice for the audit trail. If someone else resolved the hold first, Heimdall refuses and asks you to refresh.

> **Not yet:**
> - Transfers are started by an operator, or by a lab tool. Automatic moves, at sector borders, through gates, or by an in-game command, are not built.
> - The Release, Retry and Abandon buttons have been tested, but no hold has come up on a real server yet.
> - Moving players (a ship with seated players, a parked character, a player who crosses to another server) is off until you turn on `player_transfer` (section 9). The player reconnects to the new server through the client mod; a seamless, no-reconnect move isn't built (see `SEAMLESS-CLIENT-PLAN.md`).
> - Players are registered with the Controller automatically when they first join a server (that server becomes their home). You never register them by hand; the old manual steps still work and always win. A player who connects to another server is sent back to their home server automatically (or to the restart lobby while home is down). Each server's join address is filled in for you from `public_host` (start once with `.\Start-Heimdall.ps1 -PublicHost <the address players type>`) and that server's game port. Without `public_host`, this PC's LAN address is used, which only works for players on your network; the app shows a warning. A player whose game ignores the move (they removed the Heimdall client mod) is disconnected with a message saying where their character is; they can rejoin as soon as they install the mod. If a player already had an older character on the wrong server, it is kept and you get an alert (`stray-characters-kept`). It means **possible duplicate items: check that character by hand** and delete it if it duplicates what the player has at home. Moving players needs the `commands` plugin on every server (it is in the default list): it tells Heimdall who is online.
> - The Controller must run on the same PC as the servers. Spreading servers over several PCs needs encrypted connections, which aren't built.

Details: `BRIDGE-CHANNEL.md` (holds, the review, world IDs, known limits).

**Server identity.** The supervisor registers each server with the Controller every time it starts, and withdraws that registration when it stops. You only do it by hand if a server's bridge file has leaked; see BRIDGE-CHANNEL.md, "revoke".

## 11. Troubleshooting

**Starting Heimdall.** When something is wrong, `Start-Heimdall.ps1` stops and says, in plain words, what is wrong and what to give instead. The messages you are most likely to see:

| You see | What it means | What to do |
|---|---|---|
| A list of dedicated server installs and worlds | It's the first start and you didn't say which to use | Run it again with `-DedicatedServer` and `-World`, picking from the list |
| *… isn't a Space Engineers Dedicated Server folder* / *… is the Space Engineers game, not the Dedicated Server* / *… is the DedicatedServer64 folder* | Wrong folder for `-DedicatedServer` | Give the dedicated server's install folder (the one above `DedicatedServer64`) |
| *… has DedicatedServer64 but no Content folder* | The dedicated server install is incomplete | Verify the install in Steam |
| *… isn't a world save* / *… holds worlds, but isn't one itself* | Wrong folder for `-World` | Give the folder that contains `Sandbox.sbc`; it lists the worlds inside |
| *Not enough free space on X:* | The world copy won't fit | Free some space, or unpack Heimdall on another drive |
| *Port N is already used by another program* | Something else uses the port | `.\Start-Heimdall.ps1 -BasePort 28300` |
| *bin\heimdall-host.exe is missing* | The zip wasn't fully unpacked | Unpack the whole zip again, keeping its folders |
| *The Controller stopped* / *did not answer within 30 s* / *The supervisor stopped* | A Heimdall part couldn't start | Read the log file it names, in `data\logs` |
| *Heimdall is already running* | It's started already (perhaps by autostart) | `.\Stop-Heimdall.ps1` first, or just use the app |
| *Game updates are off: the update channel could not be made* | The update channel couldn't be made, for example because the game is on a network share | Servers run fine; only updates are off. `data\logs\update-init.log.err` says why (section 1, Note) |
**Servers:**

| You see | What it means | What to do |
|---|---|---|
| **faulted** | Three crashes in 15 minutes; Heimdall stopped retrying | Read the report in `data\logs\incidents\`, fix the cause, press **Start** |
| A stop that is **held**, or a save error on the card | The save couldn't be proven, so the server was kept running | Wait and try again; check the disk isn't full |
| **Not supervised** | This server isn't run by this PC's supervisor | Normal for servers on another PC |
| *Supervisor not answering · last known* | The supervisor is down; you're seeing its last snapshot | Run `.\Start-Heimdall.ps1` |

**The app:**

| You see | What it means | What to do |
|---|---|---|
| **Offline · retrying** | The Controller is down or restarting | Wait; if it lasts, run `.\Start-Heimdall.ps1` |
| **Not available yet** on a Maintenance section | That feature isn't switched on in this install | The line names what's missing (sections 4 and 5 list the known ones) |
| **Needs the operator token** | The app was started without your password file | Start it through `Start-Heimdall.ps1` |
| *Busy writing to disk, so nothing was changed* | The disk was busy | Try again |
| *May or may not have been saved… Refresh* | The Controller was slow to answer | Refresh first, then retry only if it didn't happen |

**In-game replies:**

| Reply | Meaning |
|---|---|
| *Denied: !x (rank-too-low, rank player)* | Your rank may not use that command |
| *Denied: … (target-outranks)* / *rank-above-caller* | You tried it on someone of your rank or higher |
| *Denied: … (actor-banned)* | You're banned |
| *Denied: … (disabled-by-operator)* | The owner turned that plugin command off |
| *Not run: the Heimdall Controller did not authorize it (…)* | The Controller couldn't be reached, so nothing was run (that's on purpose) |
| *… is on cooldown for N s* | Wait N seconds |
| *You are muted; your message was not sent.* | A moderator muted you |
| *There is no verified backup called X* / *That backup is not one of your grids* | Check the ID with `!backup list` |

**Backup, cleanup and update outcomes** you may see in job results:
- **Restore:** `restore-original-exists`, `restore-copy-exists`, `restore-player-restore-used`, `restore-player-cooldown`, `restore-player-restore-fix-archive`, `restore-player-removal`, `restore-original-departed`, `restore-placement-occupied`, `restore-no-clear-placement`, `restore-missing-definition`, `restore-archive-corrupt`. See section 4.
- **Cleanup:** `archive-first-required` (the policy must back up first), and holds like `presence-unavailable` (no player positions seen yet). See section 5.
- **Updates:** *already current*, *was rejected*, *has no canary record*, *canary did not pass*, *a rolling update is already running*. See section 3.

**Controller error codes** (section 12, or the app's toasts):
- `401 unauthenticated`: a wrong or missing token.
- `403 operator-required`: that needs the operator token.
- `409 stale-revision`: someone changed it first; refresh.
- `503 store-busy` / `504 store-timeout`: the disk was busy. Retrying the same request is safe.

More codes are in [`COMMANDS.md`](../COMMANDS.md) §7, [`BACKUP-JOBS.md`](../BACKUP-JOBS.md) and `BRIDGE-CHANNEL.md`.

## 12. Talking to the Controller directly

A few settings have no screen in the app yet: the chat switch, vote thresholds, auto-messages, PvE, shared respawn points and backup schedules. (Mutes, the message of the day, kits and the panel switches are in the app, but work here too.) You can change them by sending one command to the Controller from PowerShell, in your Heimdall folder. Your operator token is the password; never paste it anywhere public.

First, once per PowerShell window (27380 is the default; use your `-BasePort` + 80):

```powershell
$c = "http://127.0.0.1:27380"; $h = @{ Authorization = "Bearer " + (Get-Content .\data\operator.token -TotalCount 1).Trim() }
```

Then, for example:

| To | Command |
|---|---|
| Turn cross-server chat on | `Invoke-RestMethod -Method Put -Uri "$c/v1/commands/settings/chat" -Headers $h -ContentType application/json -Body '{"bus": true}'` |
| Set the message of the day | `Invoke-RestMethod -Method Put -Uri "$c/v1/commands/motd" -Headers $h -ContentType application/json -Body '{"motd": "Welcome!"}'` |
| See who is online, everywhere | `(Invoke-RestMethod -Uri "$c/v1/presence" -Headers $h).players` |
| List mutes | `(Invoke-RestMethod -Uri "$c/v1/commands/mutes" -Headers $h).mutes` |
| Mute someone for an hour | `Invoke-RestMethod -Method Put -Uri "$c/v1/commands/mutes/7656119XXXXXXXXXX" -Headers $h -ContentType application/json -Body ('{"reason": "spam", "expiresUnixMs": "' + ([DateTimeOffset]::UtcNow.AddHours(1).ToUnixTimeMilliseconds()) + '"}')` |
| Lift a mute | `Invoke-RestMethod -Method Delete -Uri "$c/v1/commands/mutes/7656119XXXXXXXXXX" -Headers $h` |
| Panel: turn the Games page on for every server | `Invoke-RestMethod -Method Put -Uri "$c/v1/panel/settings" -Headers $h -ContentType application/json -Body '{"fixEnabled": true, "gamesEnabled": true}'` |
| Panel: turn Fix ship off on one server (`alpha`) | `Invoke-RestMethod -Method Put -Uri "$c/v1/panel/settings?node=alpha" -Headers $h -ContentType application/json -Body '{"fixEnabled": false, "gamesEnabled": true}'` |
| Panel: set the spawn point and keep limit on one server | `Invoke-RestMethod -Method Put -Uri "$c/v1/panel/settings?node=alpha" -Headers $h -ContentType application/json -Body '{"fixEnabled": true, "gamesEnabled": false, "spawn": {"x": 10000, "y": 10000, "z": 10000}, "keepLimitHours": 24}'` |
| Arcade: turn it on | `Invoke-RestMethod -Method Put -Uri "$c/v1/arcade/settings/enabled" -Headers $h -ContentType application/json -Body '{"value": true}'` |
| Panel: what a server will use, and why | `Invoke-RestMethod -Uri "$c/v1/panel/settings?node=alpha" -Headers $h` (`source` is `node`, `cluster` or `default`) |
| Change vote rules | `Invoke-RestMethod -Method Put -Uri "$c/v1/commands/settings/votes" -Headers $h -ContentType application/json -Body '{"thresholdPercent": 60, "minimumVoters": 2}'` |

Every change is recorded in the audit log, with you as the operator. The full list of routes is in [`COMMANDS.md`](../COMMANDS.md) §7 and §14, and backup jobs and schedules are in [`BACKUP-JOBS.md`](../BACKUP-JOBS.md).

## 13. Moving your existing world into Heimdall

Use this when you already run **one** Space Engineers world, with several planets and player bases, and want Heimdall to spread it over your servers: each server keeps only what is inside its own sectors. Nothing you built is lost or doubled, and your original world is never changed.

**Before you start:**
- Heimdall is running (`Start-Heimdall.ps1`), and you have opened the app.
- Stop the old server for good, then **copy its world folder** (the one with `Sandbox.sbc`) somewhere outside Heimdall's `data\` folder, for example `C:\Worlds\My World copy`. Work from the copy.
- On the **Servers** page, stop every server.
- Plan for the time: each server loads the world three times, which takes a few minutes per server for a world with many planets.

**Step by step, in the Universe editor:**
1. Choose **Import existing world…**, then pick the copied folder. The editor proposes one sector per planet plus a space sector, and names a server for each. A world with no planets is split between your servers instead: a box of open space for each, with about the same number of blocks, and already set to your server names. On a small window the button is the **Import** icon.
2. Look the sectors over and change any you like. Nothing is written yet.
3. Choose **Create cluster…** (the **Cluster** icon on a small window). The panel shows:
   - **Servers**: for each server name in the plan, choose which of *your* servers runs those sectors. You can put several names on one server.
   - **Boundary straddlers**: a ship or base that crosses a sector edge. For each one, choose **Assign to** a sector, or **Keep in General**.
   - **Before you can create the cluster**: everything still in the way, in plain words. For example, a server that is still running, or a straddler you haven't decided.
   - The top line says **BALANCED** when every grid goes to exactly one server.
![The cluster panel: two servers, the straddler decided, ready to create](images/l6-create-cluster.png)

4. When the list is empty, choose **Create cluster from this world**, then confirm. The progress line shows each step. On each server, Heimdall:
   - sets the server's current world aside (it is kept for Undo, never deleted);
   - copies your world in;
   - takes a backup of every ship and base that belongs to another server, checks that backup against the server that keeps it, then removes the grid;
   - saves, and checks that the save really reached disk;
   - loads the world again and counts every grid.

   It also adds your players and their factions to Heimdall's player list, and writes the new sector map.

   Each server keeps its old backups. Heimdall tells each server's backups which ships and bases now live on another server. A player who asks that server to restore one of them is told "that grid moved to another server". So a restore can't make a second copy. An admin can still restore one, for example if it was really lost.
5. When it says **Cluster created**, restart Heimdall (`Stop-Heimdall.ps1`, then `Start-Heimdall.ps1`) so the new sector map is loaded. Then press **Start** on each server.

**If something goes wrong** the panel says what happened and where, and stops. Your original world is untouched, and nothing has been deleted.

**Undo.** In the same panel, **Undo last migration** (with the servers stopped):
- gives every server back the world it had before;
- puts the previous sector map back;
- removes the factions the migration added;
- takes back the "moved to another server" notes it gave each server's backups.

The split worlds, and anything played on them since, are moved into the migration's folder, not deleted. Restart Heimdall afterwards.

**Where things are:**

| Folder | What is in it |
|---|---|
| `data\migrations\<date-time>\` | One migration: `journal.json` (every step, as it happened), the plan it used, the original world's fingerprint, and each boot's logs and checks |
| `data\migrations\<date-time>\previous\<server>\` | That server's world from before the migration (Undo moves it back) |
| `data\migrations\<date-time>\characters\<server>\` | Characters standing in another server's sectors, taken off this server's copy |
| `data\servers\<server>\instance\heimdall\backups\` | The backups taken before each removal (`mig-…`), restorable from **Maintenance → Backups** |
| `data\servers\<server>\instance\heimdall\backups\departed.json` | The ships and bases that now live on another server, and which one. Players can't restore these on this server |

> **Note:**
> - Players who had no character body spawn on whichever server they join first.
> - A ship that was falling or moving when the old server stopped keeps doing so on its new server. That is the game, not the migration.
> - The command-line tool does the same steps (`heimdall-migrate create-cluster` and `undo-cluster`). The full method and checks are in [`MIGRATION.md`](MIGRATION.md).
