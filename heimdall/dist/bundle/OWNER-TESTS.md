# Heimdall owner tests

This is a checklist for after `Start-Heimdall` has finished. Go through it from top to bottom. Each test says what to do and what success looks like. If something doesn't match, note the test number and what you saw. The folders named in the result are what to send.

**You need:** Heimdall started with `.\Start-Heimdall.ps1` and showing `Heimdall is running: all 2 servers are ready.`. For tests 3 and 4 you also need Space Engineers on this PC, at the same game build as the server.

**Time:** about 45 minutes in all. Tests 1, 2, 5 and 6 take about 5 minutes each. Tests 3 and 4 take about 10 minutes each.

All paths below are relative to the folder you unpacked Heimdall into.

---

## 1. App tour (desktop console)

The console window opened when Heimdall started. If you closed it, run `.\Start-Heimdall.ps1` again.

Visit each page from the bar at the top (**Sector map**, **Standalone worlds**, **Servers**, **Players**) and the toolbar at the bottom (**Server setup**, **Universe editor**, **Maintenance**, **Settings**, **Guide**). On a small window the top bar shows icons only:

| Page | What success looks like |
|---|---|
| **Servers** | One card each for `alpha` and `beta`, both **Ready**, with an uptime, a host sim speed close to 1.0, the game build, **Enrolled** under Bridge, and all six plugins listed. The header says **2 of 2 servers ready**. Each card has **Start**, **Stop**, **Restart** and **Kill**; don't press them during the tour. |
| **Sector map** | The map draws the example universe, with the Controller's sector nodes on it. The bar at the bottom shows **2 nodes** and **2 sectors**. Players may read **Unavailable**; that is expected for now. |
| **Standalone worlds** | The page opens and lists worlds, or says there are none. It doesn't freeze or show an error. |
| **Server setup** | The setup steps open. **Back** returns you to where you were. Don't save changes here during the test. |
| **Universe editor** | The editor opens on the example universe. Close it without saving. |
| **Players** | **Online now**, **Factions**, **People** and **Chat** each open. Nobody online reads *Nobody is online right now.* Don't press **Mute** during the tour. |
| **Maintenance**, **Settings** and **Guide** | Each opens and can be closed. **Settings** opens on **Kits**; don't save anything there during the test. |
| **About Heimdall** (the ⓘ button) | It shows the Heimdall version. |

**Success:** every page opens and closes, the console never stops responding, and Servers still shows 2 of 2 servers ready at the end.

## 2. All six plugins loaded

Every server runs six Heimdall plugins: Fence, Destination, Backup, Commands, Panel and Registry.

1. Open `data\servers\alpha\instance` and find the newest `SpaceEngineersDedicated_*.log`.
2. Search it for `Plugin Init`.

**Success:** six lines, one for each of these:
- `Heimdall.Native.Fence…`
- `Heimdall.Native.Destination…`
- `Heimdall.Native.Backup…`
- `Heimdall.Native.Commands…`
- `Heimdall.Native.Panel…`
- `Heimdall.Native.Registry…`

There is no `Exception` right after any of them. Do the same for `beta`. Also check that `data\servers\<name>\instance\heimdall\backups` exists on both servers.

## 3. Backup and cleanup with a real player (L2's client test)

**Stop Heimdall first** (`.\Stop-Heimdall.ps1`). This test brings up its own lab server, so it runs from the Heimdall source, not from this folder: its steps are in `verification/CLIENT-TEST-L2.md` in the Heimdall source (not included in this bundle). That file says what success looks like.

## 4. Admin chat commands with a real player (L5's client test)

Heimdall should still be stopped. Like section 3, this test runs from the Heimdall source: its steps are in `verification/CLIENT-TEST-L5.md` in the Heimdall source (not included in this bundle). That file says what success looks like.

When you're done, start Heimdall again with `.\Start-Heimdall.ps1`.

## 5. A scheduled restart

This makes `beta` restart on its own about 5 minutes after it starts, with an in-game countdown. `alpha` is left alone.

1. Run `.\Stop-Heimdall.ps1`.
2. Open `data\supervisor.toml` in Notepad. Add these lines **at the very end of the file**. A schedule applies to the server listed just above it, which is `beta`:

   ```toml
   [instance.schedule]
   every_seconds = 300
   countdown_seconds = [60, 30, 10]
   ```

3. Save the file and run `.\Start-Heimdall.ps1`.
4. Optionally, join `beta` in Space Engineers to see the countdown: **Join Game → Direct connect**, `127.0.0.1:27311`.
5. Watch the **Servers** page for about 6 minutes.

**Success:**
- About 4 minutes after `beta` became ready, its chat shows these three messages, at those times:
  - `Server restart in 1 minute. The world will be saved first.`
  - `... in 30 seconds ...`
  - `... in 10 seconds ...`
- `beta` then saves, stops and starts again (the Servers page shows it leave **Ready** and come back), with a new process ID. `alpha` stays **Ready** the whole time.
- The newest `data\logs\supervisor-*.log` has, for `node=beta`:
  - `event=announced remaining=60`, then `remaining=30`, then `remaining=10`;
  - an `event=saved` line;
  - an `event=restart reason=…` line.
- There is no `crash` or `faulted` line.

**Afterwards:** stop Heimdall, delete the three lines you added, and start it again.

## 6. An update roll dry run

A real game update is downloaded with SteamCMD into `data\installs` and tested on a copy of the world first. Then a **roll** moves the servers over one by one, each with a countdown and a save. A **dry run** checks all of that and says what it *would* do, without changing anything.

Run this in PowerShell in the Heimdall folder. Use your Dedicated Server folder, the same one you gave Start-Heimdall the first time:

```powershell
.\bin\heimdall-host.exe ctl data\supervisor.toml roll "C:\SteamLibrary\steamapps\common\SpaceEngineersDedicatedServer" --dry-run
```

**Success:** it prints a reply with all of the following:
- `"ok": true` and `"dryRun": true`.
- `"nodes"` lists `alpha` and then `beta`, each with `"action": "restart"`. This means both servers follow the update channel.
- `"wouldRoll": false`, with a `"refusal"` that ends in `is already current`. The folder you named is the install your servers already run, so a real roll would refuse it. That refusal is the check working.

The **Servers** page shows nothing restarting, and both servers keep their uptime.

**If instead** it says `no update_config in supervisor.toml`, Start-Heimdall couldn't make the update channel on the first run. Send `data\logs\update-init.log.err`.

**When Space Engineers ships a new build (optional, later):**
1. Put Valve's `steamcmd.exe` in `data\steamcmd\`.
2. Run these, in order:
   - `.\bin\heimdall-host.exe update check data\update.toml`
   - `.\bin\heimdall-host.exe update stage data\update.toml`. This downloads about 9 GB into `data\installs`.
   - `.\bin\heimdall-host.exe update canary <the new data\installs\298740-… folder> data\servers\alpha.toml`
3. The same dry run with the new folder should now show `"wouldRoll": true` and the new `"build"`. Only after that, `roll` without `--dry-run` does the real update.

## 7. Start at logon, with no window (optional)

Only if you want Heimdall to start by itself. You can turn it off again at the end.

1. Run `.\Stop-Heimdall.ps1`, then `.\Install-HeimdallAutostart.ps1`.
2. Sign out of Windows and sign back in (or restart the PC). Start a game, or just wait 2 minutes.
3. Run `.\Start-Heimdall.ps1`.

**Success:**
- After you signed in, **no window appeared**: no black console window, no flash, nothing that took the focus away from your game.
- Step 3 says `Heimdall is already running; opened the console`. The Servers page shows `alpha` and `beta` **Ready**.
- `data\logs\autostart.log` ends with `Heimdall is running: all 2 servers are ready.`

**If you don't want it:** run `.\Uninstall-HeimdallAutostart.ps1`. It says `Heimdall will no longer start at logon`.

---

## When you are done

Run `.\Stop-Heimdall.ps1`.

**Success:** it prints both servers as `exited (clean)`, then `Heimdall is stopped.` The console window closes.
