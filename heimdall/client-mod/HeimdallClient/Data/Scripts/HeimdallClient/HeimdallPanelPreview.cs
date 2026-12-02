using System;

namespace HeimdallClient
{
    /// <summary>
    /// Sample answers for the offline preview (single player, no server): the
    /// window, its buttons and its pages can be checked with a local mod. Nothing
    /// here touches the world. Real answers only ever come from the server.
    /// </summary>
    public static class HeimdallPanelPreview
    {
        public static PanelResponse Answer(string op, string[] args)
        {
            if (op == HeimdallPanelMessage.OpGrids)
            {
                return new PanelResponse
                {
                    Op = op,
                    Status = HeimdallPanelMessage.StatusOk,
                    Text = "Preview: offline world, sample data.",
                    Meta = "grids=3;blocks=1890;pcu=24310;pcuLimit=50000;fix=1;games=1;rank=admin;pve=zone:spawn;preview=1",
                    Columns = 11,
                    Cells = new[]
                    {
                        "1001", "Sample miner", "412", "5120", "36", "1", "0", "0", "-1", "0", "0",
                        "1002", "Sample base", "1305", "17800", "24000", "1", "1", "1", "-1", "0", "1",
                        "1003", "Sample rover", "173", "1390", "8100", "0", "0", "0", "3", "1", "0"
                    }
                };
            }

            var grid = args != null && args.Length > 0 ? args[0] : "?";
            if (op == HeimdallPanelMessage.OpPing)
            {
                return new PanelResponse { Op = op, Status = HeimdallPanelMessage.StatusOk, Text = "Preview: a marker for grid " + grid + " would appear on your HUD for 5 min.", Meta = "preview=1", Columns = 0, Cells = new string[0] };
            }

            if (op == HeimdallPanelMessage.OpFix)
            {
                return new PanelResponse { Op = op, Status = HeimdallPanelMessage.StatusOk, Text = "Preview: grid " + grid + " would be backed up, then reloaded where it is. Nothing was changed.", Meta = "preview=1", Columns = 0, Cells = new string[0] };
            }

            if (op == HeimdallPanelMessage.OpKeep)
            {
                return new PanelResponse { Op = op, Status = HeimdallPanelMessage.StatusOk, Text = "Preview: grid " + grid + " would no longer be removed as a respawn ship. Nothing was changed.", Meta = "preview=1", Columns = 0, Cells = new string[0] };
            }

            var page = Page(op, grid);
            if (page != null)
            {
                return page;
            }

            return new PanelResponse
            {
                Op = op,
                Status = HeimdallPanelMessage.StatusOk,
                Text = string.Empty,
                Meta = "kind=info;name=Sample miner;grids=2;blocks=412;pcu=5120;physics=awake;speed=3.4;size=small;powered=1;owner=Sample pilot;distanceM=36;server=Sample server;cooldownSeconds=120;preview=1",
                Columns = 5,
                Cells = new[]
                {
                    "Drill", "6", "1140", "", "22",
                    "Thrust", "16", "240", "", "5",
                    "Gyro", "4", "200", "", "4",
                    "ProgrammableBlock", "1", "100", "", "2",
                    "CubeBlock", "370", "370", "", "7"
                }
            };
        }

        /// <summary>The L7-03 pages' sample answers; null for any other op.</summary>
        private static PanelResponse Page(string op, string arg)
        {
            switch (op)
            {
                case HeimdallPanelMessage.OpLimits:
                    return Table(op, string.Empty, "mode=PER_PLAYER;pcu=24310;pcuMax=50000;blocks=1890;blocksMax=0;maxGridSize=50000;faction=;types=3;grids=3;preview=1", 5, new[]
                    {
                        "type", "", "LargeBlockAssembler", "4", "4",
                        "type", "", "LargeRefinery", "3", "4",
                        "type", "", "LargeProgrammableBlock", "1", "6",
                        "grid", "1002", "Sample base", "17800", "1305",
                        "grid", "1001", "Sample miner", "5120", "412",
                        "grid", "1003", "Sample rover", "1390", "173"
                    });
                case HeimdallPanelMessage.OpSpawnInfo:
                    return Table(op, "Preview: ready. The spawn point is 12.4 km away.", "spawn=set;ready=1;reason=ok;distanceM=12400;cooldownSeconds=600;enemyClearanceM=1000;preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpSpawn:
                    return Table(op, "Preview: you would be teleported to the spawn point. Nothing was changed.", "preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpFaction:
                    return Table(op, string.Empty, "inFaction=1;tag=SMP;name=Sample Miners;role=Founder;members=3;online=2;acceptHumans=1;autoAccept=0;joinRequests=1;preview=1", 4, new[]
                    {
                        "member", "You", "Founder", "1",
                        "member", "Sample friend", "Leader", "1",
                        "member", "Sample away", "Member", "0",
                        "relation", "RED Sample Raiders", "At war", "1",
                        "relation", "BLU Sample Traders", "Friends", "0"
                    });
                case HeimdallPanelMessage.OpRules:
                    return Table(op, string.Empty, "rows=8;world=Sample world;preview=1", 3, new[]
                    {
                        "World", "Game mode", "Survival",
                        "World", "Max players", "16",
                        "Speeds", "Inventory size", "x3",
                        "Speeds", "Assembler speed", "x3",
                        "Limits", "Block limits", "per player",
                        "Combat", "Weapons", "On",
                        "Cleanup", "Respawn ships removed", "On",
                        "Heimdall", "Teleport to spawn", "On, every 10 min (default)"
                    });
                case HeimdallPanelMessage.OpWelcome:
                    // 0.2.0: the owner's words (L5's welcome slot) and a tour to offer, as on a first join.
                    return Table(op, string.Empty, "state=ready;open=1;tour=offer;openOn=first;firstJoin=1;motdLines=9;preview=1", 2, new[]
                    {
                        "motd", "Preview: welcome to the sample server!",
                        "motd", "Restarts are at 06:00 and 18:00 UTC. Join our Discord for events and trading.",
                        "motd", "",
                        "motd", "1. Be kind in chat. No harassment, slurs or spam.",
                        "motd", "2. No griefing: do not grind, paint or claim other players' grids without permission.",
                        "motd", "3. Keep each grid under 5000 blocks and turn off what you do not use.",
                        "motd", "4. No exploits or scripts that lag the server.",
                        "motd", "5. Raiding is allowed only outside the safe zone around spawn.",
                        "motd", "6. Staff decisions are final; ask in chat if you are unsure."
                    });
                case HeimdallPanelMessage.OpTour:
                    return Table(op, "Preview: the tour would be marked " + (arg == "never" ? "never offered again." : "as seen.") + " Nothing was saved.", "preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpMotd:
                    return Table(op, "Preview: welcome to the sample server. Be kind, no griefing, and keep grids under 5000 blocks.", "preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpBackups:
                    return Table(op, string.Empty, "backups=2;restore=1;preview=1", 3, new[]
                    {
                        "a-1f2e3d4c", "Sample rover", "1",
                        "a-9a8b7c6d", "Sample base", "0"
                    });
                case HeimdallPanelMessage.OpAdminPlayers:
                    return Table(op, string.Empty, "players=2;actorBody=1;rank=admin;preview=1", 9, new[]
                    {
                        "76561198000000001", "Sample pilot", "SMP", "120", "Sample miner", "1", "3", "1890", "24310",
                        "76561198000000002", "Sample builder", "", "-1", "", "0", "1", "1305", "17800"
                    });
                case HeimdallPanelMessage.OpAdminGrids:
                    return Table(op, string.Empty, "steamId=" + arg + ";name=Sample pilot;grids=1;blocks=412;pcu=5120;rank=admin;preview=1", 10, new[]
                    {
                        "1001", "Sample miner", "412", "5120", "36", "1", "0", "0", "-1", "0"
                    });
                case HeimdallPanelMessage.OpAdminInspect:
                    return Table(op, string.Empty, "kind=info;name=Sample miner;grids=1;blocks=412;pcu=5120;physics=static;speed=0.0;size=large;powered=0;concealed=1;owner=Sample pilot;distanceM=1200;server=Sample server;cooldownSeconds=30;rank=admin;preview=1", 5, new[]
                    {
                        "Drill", "6", "1140", "", "22", "Drill", "6", "1140", "110.0", "10"
                    });
                case HeimdallPanelMessage.OpStaffCaps:
                    return Table(op, string.Empty, "state=ready;rank=admin;base=admin;staff=1;preview=1", 9, StaffSample());
                case HeimdallPanelMessage.OpStaffRun:
                    return Table(op, "Preview: the server would run that and write it to the audit log. Nothing was changed.", "command=" + (arg ?? string.Empty) + ";preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpStaffItems:
                    return StaffItems(arg);
                case HeimdallPanelMessage.OpAdminGoto:
                    return Table(op, "Preview: you would be teleported beside that player. Nothing was changed.", "rank=admin;preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpGames:
                    return Table(op, string.Empty, "state=ready;balance=1250;free=250;bought=1000;arriving=0;held=0;dailyGift=50;giftToday=0;freeCap=500;notices=1;history=3;gameCount=9;prizes=on;rank=admin;preview=1", 5, new[]
                    {
                        "notice", "Preview: sample wallet. Chips are play money.", "", "", "",
                        "history", "1796020000000", "grant.daily", "50", "1250",
                        "history", "1796010000000", "buy.settle", "1000", "1200",
                        "history", "1796000000000", "admin.adjust", "200", "200",
                        "game", "blackjack", "Blackjack", "Casino|1", "open",
                        "game", "chess", "Klang Chess", "Board|1-2", "closed",
                        "game", "snake", "Snake", "Arcade|1", "open",
                        "play", "snake", "Plays on its own screen in the panel.", "", "",
                        "game", "hanoi", "Tower of Hanoi", "Puzzle|1", "open",
                        "game", "mines", "Mine Sweep", "Puzzle|1", "open",
                        "play", "mines", "!arcade mines new [easy|medium|hard], !arcade mines open <cell>", "", "",
                        "game", "tower_drop", "Tower Drop", "Arcade|1", "open",
                        "game", "uranium_rush", "Uranium Rush", "Arcade|1", "open",
                        "game", "ore_reels", "Ore Reels", "Casino|1", "open",
                        "game", "derby", "Drone Derby", "Arcade|1-8", "open",
                        "play", "derby", "!arcade derby join <lane>", "", ""
                    });
                case HeimdallPanelMessage.OpGamesStart:
                    // A fixed sample seed: the run is played for real on this screen, but nothing is sent or scored.
                    var rules = arg == "snake" ? "snake/1" : arg == "tower_drop" ? "tower-drop/1" : arg == "uranium_rush" ? "uranium-rush/1" : "none";
                    return Table(op, string.Empty, "game=" + arg + ";run=preview-run;seed=6f1c0de5a1b2c3d4e5f60718293a4b5c6d7e8f9012345678abcdef0123456789;rules=" + rules + ";maxTicks=0;issuedAtUnixMs=0;preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpGamesLog:
                    return Table(op, string.Empty, "run=" + arg + ";preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpGamesFinish:
                    return Table(op, "Preview: on a server the arcade replays your run here and scores it. Nothing was scored.", "state=preview;reason=preview;score=0;ticks=0;best=0;flags=;counted=0;preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpGamesCmd:
                    return Table(op, "Preview: the server would run that !arcade " + arg + " command and answer here. Nothing was played.", "preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpKits:
                    var now = (long)(DateTime.UtcNow - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalMilliseconds;
                    var n = now.ToString(System.Globalization.CultureInfo.InvariantCulture);
                    return Table(op, string.Empty, "kitsState=ready;revision=7;nowUnixMs=" + n + ";balance=12000;rank=admin;tiles=5;preview=1", 16, new[]
                    {
                        "starter", "3", "Starter", "Plates and iron.", "0", "available", "0", "none", "0", "0", "0", "1", "Component/SteelPlate", "10 SteelPlate, 100 Iron ingot", "86400", "player",
                        "miner", "2", "Miner pack", "A drill and stone.", "5000", "available", "0", "none", "0", "0", "0", "0", "Ore/Stone", "1 HandDrill, 500 Stone ore", "3600", "player",
                        "winter", "1", "Winter Pack", "Ice for the holidays.", "2500", "coming-soon", "0", "coming-soon", (now + 2 * 86400000L + 4 * 3600000L).ToString(System.Globalization.CultureInfo.InvariantCulture), "0", "0", "0", "Ore/Ice", "1,000 Ice ore", "once", "player",
                        "daily", "4", "Daily ration", "Every day.", "0", "cooldown", (now + 3 * 3600000L + 600000L).ToString(System.Globalization.CultureInfo.InvariantCulture), "none", "0", "0", "0", "0", "", "5 Medkit", "86400", "player",
                        "autumn", "1", "Autumn", "Last of the harvest.", "20000", "unaffordable", "0", "grace", "0", "0", (now + 5 * 3600000L).ToString(System.Globalization.CultureInfo.InvariantCulture), "0", "Ingot/Gold", "50 Gold ingot", "once", "player"
                    });
                case HeimdallPanelMessage.OpKitIcon:
                    var rows = new string[24];
                    for (var y = 0; y < 24; y++)
                    {
                        var line = new System.Text.StringBuilder();
                        for (var x = 0; x < 24; x++)
                        {
                            var inside = Math.Abs(x - 11.5) + Math.Abs(y - 11.5) < 11;
                            line.Append(inside ? (y < 12 ? "39d0f0ff" : "f0c247ff") : "00000000");
                        }

                        rows[y] = line.ToString();
                    }

                    return Table(op, string.Empty, "kit=" + arg + ";revision=" + (arg == "starter" ? "3" : "1") + ";size=24;preview=1", 1, rows);
                case HeimdallPanelMessage.OpKitClaim:
                    return Table(op, "Preview: kit " + arg + " would be claimed. Nothing was changed.", "preview=1", 0, new string[0]);
                case HeimdallPanelMessage.OpRestore:
                    return Table(op, "Preview: backup " + arg + " would be restored near you. Nothing was changed.", "preview=1", 0, new string[0]);
                default:
                    return null;
            }
        }

        /// <summary>L7-13: an admin's caps, in the staff.caps rows (c, a, o, r), with §24's built-in forms.</summary>
        public static string[] StaffSample()
        {
            var rows = new System.Collections.Generic.List<string>();
            System.Action<string[]> add = delegate(string[] row) { rows.AddRange(row); };
            add(new[] { "c", "help", "Lists the commands you can use.", "!help [command]", "player", "0", "0", "0", "0" });
            add(new[] { "c", "motd", "Shows the message of the day.", "!motd", "player", "0", "0", "0", "0" });
            add(new[] { "c", "kick", "Removes a player from this server.", "!kick <player> [reason]", "moderator", "1", "1", "1", "1" });
            add(new[] { "a", "player", "player", "Player", "1", "", "", "", "" });
            add(new[] { "a", "reason", "reason", "Reason", "0", "", "", "200", "" });
            add(new[] { "c", "ban", "Bans a player from the cluster.", "!ban <steamId> [reason]", "admin", "1", "1", "1", "1" });
            add(new[] { "a", "steamId", "steamId", "Player", "1", "", "", "", "" });
            add(new[] { "a", "reason", "reason", "Reason", "0", "", "", "200", "" });
            add(new[] { "c", "mute", "Mutes a player in chat.", "!mute <steamId> <minutes> [reason]", "moderator", "1", "1", "1", "0" });
            add(new[] { "a", "steamId", "steamId", "Player", "1", "", "", "", "" });
            add(new[] { "a", "minutes", "minutes", "Minutes", "0", "1", "43200", "", "" });
            add(new[] { "a", "reason", "reason", "Reason", "0", "", "", "200", "" });
            add(new[] { "c", "tp", "Teleports you to a player, or them to you.", "!tp <player> to|here", "moderator", "1", "1", "1", "0" });
            add(new[] { "a", "player", "player", "Player", "1", "", "", "", "" });
            add(new[] { "a", "mode", "choice", "Mode", "1", "", "", "", "" });
            add(new[] { "o", "to", "", "", "", "", "", "", "" });
            add(new[] { "o", "here", "", "", "", "", "", "", "" });
            add(new[] { "c", "give", "Gives items to a player.", "!give <player> <item> [amount]", "admin", "1", "1", "1", "1" });
            add(new[] { "a", "player", "player", "Player", "1", "", "", "", "" });
            add(new[] { "a", "item", "item", "Item", "1", "", "", "", "" });
            foreach (var id in new[] { "Component/SteelPlate", "Component/InteriorPlate", "Component/Construction", "Component/MetalGrid", "Component/Computer", "Component/Motor",
                "Component/LargeTube", "Component/SmallTube", "Component/BulletproofGlass", "Component/Display", "Component/Girder", "Component/PowerCell",
                "Ingot/Iron", "Ingot/Nickel", "Ingot/Silicon", "Ore/Ice", "Ore/Uranium" })
            {
                add(new[] { "o", id, "", "", "", "", "", "", "" });
            }

            add(new[] { "a", "amount", "amount", "Amount", "0", "1", "100000", "", "" });
            add(new[] { "c", "promote", "Raises a player's rank.", "!promote <steamId> <rank>", "admin", "1", "1", "1", "1" });
            add(new[] { "a", "steamId", "steamId", "Player", "1", "", "", "", "" });
            add(new[] { "a", "rank", "rank", "Rank", "1", "", "", "", "" });
            add(new[] { "c", "grids.stop", "Stops a grid and everything connected to it.", "!grids stop <grid>", "moderator", "1", "1", "0", "0" });
            add(new[] { "a", "entity", "entity", "Grid", "1", "", "", "", "" });
            add(new[] { "c", "grids.delete", "Deletes a grid.", "!grids delete <grid>", "admin", "1", "1", "0", "1" });
            add(new[] { "a", "entity", "entity", "Grid", "1", "", "", "", "" });
            add(new[] { "c", "say", "Sends a server message to everyone.", "!say <text>", "moderator", "1", "1", "0", "0" });
            add(new[] { "a", "text", "text", "Message", "1", "", "", "200", "" });
            add(new[] { "c", "save", "Saves the world now.", "!save", "admin", "1", "1", "0", "0" });
            add(new[] { "c", "ext.events.start", "Starts an event (sample plugin).", "!events start <name>", "moderator", "1", "1", "0", "0" });
            add(new[] { "a", "words", "words", "Words", "0", "", "", "200", "" });
            add(new[] { "c", "ext.panel.players", "Staff: the players on this server.", "!panel players", "moderator", "1", "0", "0", "0" });
            add(new[] { "r", "player", "", "", "", "", "", "", "" });
            add(new[] { "r", "moderator", "", "", "", "", "", "", "" });
            return rows.ToArray();
        }

        private static PanelResponse StaffItems(string query)
        {
            var cells = new System.Collections.Generic.List<string>();
            foreach (var id in new[] { "Component/SteelPlate", "Component/Superconductor", "Component/Thrust", "Component/GravityGenerator", "PhysicalGunObject/Welder4Item", "Ingot/Platinum", "Ore/Platinum" })
            {
                var name = StaffView.ItemLabel(id);
                if (query != null && query.Length >= 2 && (name.IndexOf(query, System.StringComparison.OrdinalIgnoreCase) >= 0 || id.IndexOf(query, System.StringComparison.OrdinalIgnoreCase) >= 0))
                {
                    cells.Add(id);
                    cells.Add(name);
                }
            }

            return Table(HeimdallPanelMessage.OpStaffItems, cells.Count == 0 ? "No items match." : string.Empty, "items=" + (cells.Count / 2) + ";preview=1", 2, cells.ToArray());
        }

        private static PanelResponse Table(string op, string text, string meta, int columns, string[] cells)
        {
            return new PanelResponse { Op = op, Status = HeimdallPanelMessage.StatusOk, Text = text, Meta = meta, Columns = columns, Cells = cells };
        }
    }
}
