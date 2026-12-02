# Heimdall quick start

Heimdall runs your Space Engineers dedicated servers. It starts them, restarts them if they crash, saves them before every stop, and shows them in a desktop console.

This guide sets up **two servers on your own PC**, each running its own copy of one of your worlds. Your original world save is never changed.

## What you need

- **Windows 10 or 11**, and Windows PowerShell (it is built in).
- **Space Engineers Dedicated Server** installed with Steam. Note the folder that contains `DedicatedServer64`, for example `C:\SteamLibrary\steamapps\common\SpaceEngineersDedicatedServer`.
  - Heimdall was tested with game build **26815074**.
  - Heimdall never writes into this folder.
- **A world save to copy**: a folder that contains `Sandbox.sbc`, for example `...\Saves\Green Station`.
- **Free disk space** on the drive where you unpack Heimdall. Allow about **twice your world's size, plus about 1 GB**. Each server gets a copy of the world and a 200 MB copy of the server program. Start-Heimdall checks the space and stops with a message if there isn't enough.
- **Free ports 27300–27312 and 27380–27391.** They are used only on your own PC (127.0.0.1). Use `-BasePort` to choose another range.

## Steps

1. **Check the download, then unpack it.** The zip is published together with its SHA-256 checksum (`Heimdall-<version>.zip.sha256`: 64 letters and digits, then the zip's name). Before unpacking, open PowerShell in the folder that holds the zip and run:

   ```powershell
   (Get-FileHash .\Heimdall-<version>.zip -Algorithm SHA256).Hash
   ```

   The 64 characters it prints must equal the checksum published with the zip (upper or lower case doesn't matter). **If they differ, don't unpack it**: the file is damaged or isn't the published one. Download it again from the same place.

   Then **unpack** `Heimdall-<version>.zip` into a new folder, for example `C:\Heimdall`.

2. **Open PowerShell in that folder**: in File Explorer, Shift+right-click the folder and choose **Open PowerShell window here**. If Windows refuses to run scripts, run this once in the same window:

   ```powershell
   Set-ExecutionPolicy -Scope Process Bypass
   ```

3. **First start.** Give it your server folder and the world to copy:

   ```powershell
   .\Start-Heimdall.ps1 -DedicatedServer "C:\SteamLibrary\steamapps\common\SpaceEngineersDedicatedServer" -World "C:\MyWorlds\Saves\Green Station"
   ```

   Not sure where those folders are? Run `.\Start-Heimdall.ps1` with nothing after it. It explains both, and lists the Dedicated Server installs and worlds it finds on this PC. If a path is wrong, it says what's wrong and what to give instead.

   It creates a `data` folder holding:
   - a private access key (`operator.token`, readable only by your Windows account);
   - two servers, `alpha` and `beta`, each with its own copy of the world;
   - the settings files.

   Then it starts everything and opens the console.

4. **Later starts** need no options:

   ```powershell
   .\Start-Heimdall.ps1
   ```

5. **To stop everything**, run this. Each server saves its world and shuts down cleanly; it can take a minute or two:

   ```powershell
   .\Stop-Heimdall.ps1
   ```

## How to know it's working

- **In PowerShell:** Start-Heimdall ends with `Heimdall is running: all 2 servers are ready.` Loading a world can take a minute or two.
- **In the console window:** open the **Servers** page. `alpha` and `beta` both show **Ready**. Each server's card has **Start**, **Stop**, **Restart** and **Kill**.
- **In-game:** by default the servers are **local only**: they listen on this PC (127.0.0.1, game ports 27301 and 27311), and players on other PCs can't join. Start-Heimdall says so in its summary.
- **Letting players join from other PCs or the internet:** stop Heimdall (`.\Stop-Heimdall.ps1`), then run `.\Start-Heimdall.ps1 -Public`. Every server then listens on all network cards and is listed as public. Start-Heimdall prints the ports to forward on your router: for each server, its **game port and its Steam port, both UDP** (by default UDP 27301 and 27300 for alpha, UDP 27311 and 27310 for beta). Players join with your public address and the game port. Add `-OpenFirewall` to have Windows Firewall rules made for exactly those ports (it needs PowerShell opened with **Run as administrator**, and asks first). `-LocalOnly` undoes `-Public`.
- **How many players:** each server allows 16 players. Change it with `-MaxPlayers <n>` (1 to 64), at the first start or later with Heimdall stopped.
- **If a server shows *faulted*:** Heimdall stopped retrying it (for example, it crashed three times in 15 minutes). Heimdall writes a report in plain words to `data\logs\incidents\<time>-<server>.md`: what happened, the last lines of the server's logs, and what to do. When you've dealt with it, press **Start** on its card on the Servers page; that also clears the report from the page.

## Where things are

| Folder | What it holds |
|---|---|
| `data\servers\alpha`, `data\servers\beta` | each server's world copy (`instance\Saves`) and settings |
| `data\supervisor.toml` | restart, watchdog, schedule and plugin settings, with comments |
| `data\logs` | logs of the Controller, the supervisor and the console, and `incidents\` (reports of servers that stopped) |
| `data\state` | Heimdall's own records; don't edit them |

## Good to know

- **Your files stay yours:** the first start makes the Heimdall folder private: only you, SYSTEM and Administrators can change it, so no other account on this PC can plant code that Heimdall would run as you. Heimdall checks this at every start and refuses to run if it changed. To fix it, stop Heimdall and run `.\Start-Heimdall.ps1 -RepairPermissions`. Unpack Heimdall anywhere you like, on any drive; a folder under your user folder is safest.
- **Restarts are announced:** pressing **Restart**, or a passed `!vote restart` in game, gives players a 30-second countdown in chat, then saves and restarts. A passed vote restarts the server because `act_on_votes = true` (under `[restart]` in `data\supervisor.toml`) is the default; set it to `false` to have a passed vote only save. A crash restart can't be announced.
- **Crashes:** a crashed server restarts by itself after 10 s, then 20 s, then 40 s.
- **Hangs:** a server that stops responding for 60 s is flagged on the Servers page. To have Heimdall restart it automatically, set `mode = "restart"` under `[watchdog]`.
- **Daily restarts:** add a schedule to `data\supervisor.toml`; there's an example at the end of that file. Players get an in-game countdown, and the world is saved first.
- **Backups:** the `backup` plugin writes grid backups to `data\servers\<name>\instance\heimdall\backups`.
- **Cleanup preview:** every 5 minutes the `backup` plugin lists the first server's grids (read-only). The console's cleanup preview shows which of them `data\cleanup-policy.json` would clean up: by default, unowned, unpowered grids of at most 50 blocks that are 1 km or more from every player. The preview never removes anything.
- **Plugins:** every server runs six Heimdall plugins: Fence, Destination, Backup, Commands, Panel (the in-game player panel) and Registry (factions and player identities shared across your servers). Arcade is off unless you add it. Plugins made by others go in `extra_plugins` (see the comments in `data\supervisor.toml`). To turn one off for a server, remove its name from that server's `plugins = [...]` line in `data\supervisor.toml`.
- **Game updates:** the servers follow an update channel (`data\installs\channel.toml`), whose first entry is your own server folder. A new game build is downloaded with SteamCMD into `data\installs`, tested on a copy of the world, then rolled out server by server. Test 6 in `OWNER-TESTS.md` shows how.

## Start Heimdall when you log on (optional)

Heimdall doesn't start by itself unless you turn it on. After the first start, run this once:

```powershell
.\Install-HeimdallAutostart.ps1
```

From then on, Heimdall starts 1 minute after you log on to Windows. It runs with **no window at all**, so nothing pops up over a game. The console doesn't open by itself. When you want it, run `.\Start-Heimdall.ps1`: Heimdall is already running, so it just opens the console. It uses Windows Task Scheduler, for your account only, with no admin rights needed. What it printed is in `data\logs\autostart.log`.

To turn it off:

```powershell
.\Uninstall-HeimdallAutostart.ps1
```

## Logs don't fill your disk

Each log in `data\logs`, and each server's console output, is capped at 10 MB. Past that, it's set aside as `<name>.1.log` and at most 3 older copies are kept. Only the logs of the last 5 starts are kept. Old server run folders and game copies are pruned too. The limits are under `[logs]` in `data\supervisor.toml`.

## Checking everything works

`OWNER-TESTS.md` is a step-by-step checklist to follow after the first start: a tour of the console, the plugins, two tests with a real player, a scheduled restart, and an update dry run.

## More help

- `docs\OPERATOR-MANUAL.md` is the full owner's manual, organised by task. The documents it refers to are in `docs\reference`.
- `docs\PLAYER-COMMANDS.md` is a short list of chat commands for your players, ready to paste into Discord.
