using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace Heimdall.Native.Panel
{
    // L7-05: the engine-free half of the Admin page (moderator and above). The
    // operator plan's first panel actions: inspect a player and their grids,
    // profile any grid, teleport yourself to a player on this node
    // (SERVER-OPERATOR-TOOLS.md). Destructive work stays in the desktop app.
    // Ranks are checked by Commands and the Controller (every action is an SDK
    // command with MinimumRank Moderator, audited); the client only hides the
    // page from ranks below. C# 5.

    public sealed class AdminPlayer
    {
        public ulong SteamId;
        public long Identity;
        public string Name = string.Empty;
        public string Faction = string.Empty;
        /// <summary>Metres from the actor; negative when either has no body here.</summary>
        public double DistanceM = -1;
        /// <summary>The grid they sit in, if any.</summary>
        public string Seat = string.Empty;
        public bool HasBody;
        public int Grids;
        public int Blocks;
        public int Pcu;
    }

    public static class AdminView
    {
        public static readonly string[] Header = { "steamId", "name", "faction", "distanceM", "seat", "body", "grids", "blocks", "pcu" };
        public const int Columns = 9;
        public const int MaxPlayers = 128;
        public const int PlayersCooldownSeconds = 3;
        public const int GridsCooldownSeconds = 3;
        public const int InspectCooldownSeconds = 30;
        public const int GotoCooldownSeconds = 10;
        public const double GotoOffsetM = 3;

        /// <summary>The ranks the client shows the Admin page to (custom ranks see it once an admin action answers).</summary>
        public static bool StaffRank(string rank)
        {
            return rank == "moderator" || rank == "admin" || rank == "owner";
        }

        /// <summary>Nearest first; players with no body here last, by name.</summary>
        public static void Sort(List<AdminPlayer> players)
        {
            players.Sort(delegate(AdminPlayer a, AdminPlayer b)
            {
                var ka = a.DistanceM < 0 ? double.MaxValue : a.DistanceM;
                var kb = b.DistanceM < 0 ? double.MaxValue : b.DistanceM;
                var c = ka.CompareTo(kb);
                return c != 0 ? c : string.Compare(a.Name, b.Name, StringComparison.OrdinalIgnoreCase);
            });
        }

        public static string[] Cells(List<AdminPlayer> players)
        {
            var cells = new List<string>();
            for (var i = 0; i < players.Count && i < MaxPlayers; i++)
            {
                var p = players[i];
                cells.Add(p.SteamId.ToString(CultureInfo.InvariantCulture));
                cells.Add(GridTable.Clean(p.Name, 40));
                cells.Add(GridTable.Clean(p.Faction, 8));
                cells.Add(p.DistanceM < 0 ? "-1" : Math.Round(p.DistanceM).ToString(CultureInfo.InvariantCulture));
                cells.Add(GridTable.Clean(p.Seat, 40));
                cells.Add(p.HasBody ? "1" : "0");
                cells.Add(p.Grids.ToString(CultureInfo.InvariantCulture));
                cells.Add(p.Blocks.ToString(CultureInfo.InvariantCulture));
                cells.Add(p.Pcu.ToString(CultureInfo.InvariantCulture));
            }

            return cells.ToArray();
        }

        public static string ChatText(List<AdminPlayer> players)
        {
            if (players.Count == 0)
            {
                return "No players on this server.";
            }

            var text = new StringBuilder("Players here (" + players.Count.ToString(CultureInfo.InvariantCulture) + "):");
            for (var i = 0; i < players.Count && i < 12; i++)
            {
                var p = players[i];
                text.Append("\n  ").Append(GridTable.Clean(p.Name, 32)).Append(p.Faction.Length > 0 ? " [" + GridTable.Clean(p.Faction, 8) + "]" : string.Empty)
                    .Append(", ").Append(p.Grids.ToString(CultureInfo.InvariantCulture)).Append(" grids")
                    .Append(p.DistanceM >= 0 ? ", " + TeleportRules.DistanceText(p.DistanceM) : string.Empty)
                    .Append(p.Seat.Length > 0 ? ", in " + GridTable.Clean(p.Seat, 32) : string.Empty);
            }

            return text.ToString();
        }

        /// <summary>A Steam ID argument: one positive decimal number.</summary>
        public static bool TrySteamId(IList<string> args, out ulong steamId)
        {
            steamId = 0;
            return args != null && args.Count == 1
                && ulong.TryParse(args[0], NumberStyles.None, CultureInfo.InvariantCulture, out steamId) && steamId != 0;
        }

        /// <summary>Teleport the actor beside another player on this node.</summary>
        public static Verdict Goto(bool actorHasBody, bool actorSeated, bool targetHere, bool targetHasBody, bool self)
        {
            if (self)
            {
                return new Verdict("self", "That is you.");
            }

            if (!actorHasBody)
            {
                return new Verdict("no-character", "You need a living character to teleport.");
            }

            if (actorSeated)
            {
                return new Verdict("actor-seated", "Leave the seat first.");
            }

            if (!targetHere)
            {
                return new Verdict("not-here", "That player is not on this server.");
            }

            if (!targetHasBody)
            {
                return new Verdict("target-no-character", "That player has no character to go to.");
            }

            return Verdict.Ok;
        }
    }
}
