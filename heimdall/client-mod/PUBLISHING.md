# Publishing the Heimdall client mod (owner steps)

Heimdall moves a player to another server through a small workshop mod. The server adds it to the world a joining client downloads, so **players never install it**; it downloads like any server mod. This mod is Heimdall's own.

**Time:** about 15 minutes, once. **You need:**
- Space Engineers on this PC;
- Steam signed in, with an account that can publish workshop items (it must own the game and have accepted the Steam Workshop legal agreement).

## What is in it

`heimdall/client-mod/HeimdallClient/` is the whole mod: script files only, and no models, textures or blocks. It has two parts that share nothing at run time:
- **the move part** (lane L1): moves the player to another server in the cluster;
- **the player panel** (lane L7): the in-game Heimdall window (`!panel`): My grids, Block limits, Kits, Games, Teleport, Faction, Server rules, Backups and, for staff, Admin.

| File | What it does |
|---|---|
| `Data/Scripts/HeimdallClient/HeimdallClientSession.cs` | **Where it runs:** only on a multiplayer **client**, never on a server or in single player.<br>**What it does:** listens on channel 18514 and acts only on messages **from the server**. On a valid move message it shows "Moving you to the next server..." and then calls the game's `MyAPIGateway.Multiplayer.JoinServer(address)`. That is the same join path as Join Game, with the version check, password prompt and mod download.<br>**Nothing else:** the move part sends nothing and shows only the move notice. |
| `Data/Scripts/HeimdallClient/HeimdallMoveMessage.cs` | **The wire format:** the magic `HRMN`, a version, a delay of up to 60 s, and an address `host:port`. Anything else is ignored.<br>**Shared source:** the server plugin compiles this same file, so the two ends cannot drift.<br>**Tests:** `verification/HeimdallClientModWireTests.cs`. |
| `Data/Scripts/HeimdallClient/HeimdallPanelSession.cs` | **Where it runs:** on a multiplayer **client**, never on a server. In an offline world it only shows a preview with sample data and sends nothing.<br>**What it does:** opens the panel when the player types `!panel` (the text is not sent), sends panel requests to the server on channel 18515, and acts only on answers **from the server** that match a request it sent.<br>**Separate from the move part:** its own channel, handler and state; nothing in it can start a move. |
| `Data/Scripts/HeimdallClient/HeimdallPanelScreen.cs` | The panel window: a native mod screen (`MyModScreen`) drawn with the game's screen-space sprite and text APIs. It shows what the server answered and decides nothing. |
| `Data/Scripts/HeimdallClient/HeimdallPanelScreen.Staff.cs` | The staff tools on the Admin page and the Commands page (L7-13): forms built from what the server says your rank may run. It reads typed text (`IMyInput.TextInput`) only while a form's field has the caret. |
| `Data/Scripts/HeimdallClient/HeimdallPanelStaff.cs` | The staff tools' plain logic: reading the rank's command list, groups, presets, the confirm question and the text field. No game calls. |
| `Data/Scripts/HeimdallClient/HeimdallPanelPreview.cs` | Sample answers for the offline preview. Never used on a server. |
| `Data/Scripts/HeimdallClient/HeimdallPanelText.cs` | Text widths of the game's "White" font, so the panel fits every label to its column (L7-07). No game calls. |
| `Data/Scripts/HeimdallClient/HeimdallPanelMessage.cs` | **The panel wire format:** the magic `HRMP`, a version, a request or response kind, a sequence number and length-prefixed text fields, size-capped. Anything else is ignored.<br>**Shared source:** the server plugin `Heimdall.Native.Panel` compiles this same file.<br>**Tests:** `verification/HeimdallPanelTests.cs`. |

## Steps

1. **Copy the mod into your local mods folder.** In PowerShell, from the Heimdall folder you unzipped (the release has the mod in `client-mod\HeimdallClient`):

   ```powershell
   Copy-Item -Recurse -Force 'client-mod\HeimdallClient' "$env:APPDATA\SpaceEngineers\Mods\HeimdallClient"
   ```

   From a source checkout instead, the folder is `heimdall\client-mod\HeimdallClient`.

   You should now have `%AppData%\SpaceEngineers\Mods\HeimdallClient\Data\Scripts\HeimdallClient\` with the seven `.cs` files listed above.

2. **Thumbnail:** the mod already includes `thumb.png` (512×512, the Heimdall black-hole icon), so it is copied with the folder and Steam uses it as the Workshop preview. To use a different picture, replace it with a square `thumb.png` or `thumb.jpg` under 1 MB.

3. **Check that it compiles in the game:**
   - start Space Engineers;
   - create a **new offline world** (any scenario);
   - in its **Mods** list, add the local mod **HeimdallClient** (it has a folder icon), and load the world.
   - **If a script error box appears**, stop and send me its text.
   - **A clean load proves the game's script whitelist accepts it.** In single player the move part does nothing, by design; `!panel` opens the panel as a preview with sample data (nothing in the world changes).

4. **Publish.** In the same **Mods** screen, select **HeimdallClient** and click **Publish**. Confirm the Steam workshop dialog.
   - **Visibility:** choose **Public**. Players' clients must be able to download it when they join; Friends-only or Private items fail to download for everyone else.
   - **Tags:** `Script`, and nothing else.
   - **Title:** "Heimdall Client". **Description:** for example, "Lets Heimdall servers move you between servers in the same cluster, and adds the Heimdall player panel (type !panel). Installed automatically by the server; you don't need to subscribe."

5. **Note the workshop ID.**
   - **Where:** the item's URL ends in `?id=<digits>`. The game also writes it into `%AppData%\SpaceEngineers\Mods\HeimdallClient\modinfo.sbmi`.
   - **Keep that folder:** it holds the publishing link for updates.

6. **Give the mod to every player.** In `data\supervisor.toml`, near the top (before the first `[section]`), add:

   ```toml
   client_mod = 1234567890   # the workshop ID from step 5
   ```

   Then run `Stop-Heimdall.ps1` and `Start-Heimdall.ps1`. **Set `client_mod` and every player downloads the Heimdall mod automatically**: every server adds it to the world a joining player downloads, like any world mod, so nobody subscribes by hand and players get the panel. Your world save itself is not changed. On its own, `client_mod` moves no one: player transfer stays off.

   **To move players between your servers as well**, add `player_transfer = true` on the line above `client_mod`, and restart the same way. Every server's `plugins` line must include `"commands"`, as the default does: it tells Heimdall who is online. The Controller then starts with player transfer on. `player_transfer = true` without `client_mod` is refused with a message; the plugin never falls back to another mod. To turn transfer off, delete that line or set `player_transfer = false`. To stop handing out the mod, delete `client_mod` too.

## Updating it later

- **Re-publish** from the same `%AppData%\SpaceEngineers\Mods\HeimdallClient` folder (it keeps the workshop ID). Copy the new files in first, as in step 1.
- **Clients pick up the new version** at their next join.
- **The message has a version byte.** A change to the wire format gets a new version, and the plugin keeps sending the version every published mod understands, so an update never strands players on an older copy.

## What can go wrong

| Symptom | Cause | Fix |
|---|---|---|
| A script error when loading the test world | The game's script compiler rejected something | Send me the error text; don't publish |
| Players aren't moved, and their client log has no move | The item isn't Public, or their workshop downloads are off | Make it Public. A player who blocks workshop downloads can't be moved; Heimdall keeps their character parked |
| "Server not responding" or a version error after the move | The target server's own join checks (version, password, mods) | The target must run the same game version with no password; cluster servers should share one mod set |
