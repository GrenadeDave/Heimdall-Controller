using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace Heimdall.Native.Panel
{
    // L7-03: the engine-free parts of the Block limits, Teleport, Faction,
    // Server rules and Backups pages. The engine layer (PanelPlugin.Pages.cs)
    // reads the world into these facts; everything that decides or formats is
    // here, so verification/HeimdallPanelTests.cs tests it without the game.
    // C# 5 (the plugin's compiler level).

    // ---- Block limits ---------------------------------------------------

    public sealed class LimitGrid
    {
        public long EntityId;
        public string Name = string.Empty;
        public int Blocks;
        public int Pcu;
    }

    public sealed class LimitType
    {
        public string Type = string.Empty;
        public int Used;
        /// <summary>The world's limit for this type; 0 = no limit on it.</summary>
        public int Limit;
    }

    public sealed class LimitFacts
    {
        /// <summary>NONE, GLOBALLY, PER_FACTION or PER_PLAYER (MyBlockLimitsEnabledEnum).</summary>
        public string Mode = "NONE";
        public int PcuUsed;
        /// <summary>-1 when the world has no PCU limit.</summary>
        public int PcuMax = -1;
        public int BlocksUsed;
        /// <summary>0 when there is no per-player block cap.</summary>
        public int BlocksMax;
        /// <summary>0 when there is no grid size cap.</summary>
        public int MaxGridSize;
        /// <summary>PER_FACTION: the faction's tag the numbers belong to.</summary>
        public string FactionTag = string.Empty;
        public readonly List<LimitGrid> Grids = new List<LimitGrid>();
        public readonly List<LimitType> Types = new List<LimitType>();
    }

    /// <summary>
    /// The Block limits page: one table, rows of kind "type" (each block type
    /// with a world limit: used / limit, fullest first) then "grid" (where the
    /// player's PCU goes, largest first).
    /// </summary>
    public static class LimitsView
    {
        public static readonly string[] Header = { "kind", "id", "name", "used", "limit" };
        public const int Columns = 5;
        public const int MaxTypes = 40;
        public const int MaxGrids = 24;
        public const int CooldownSeconds = 3;

        public static bool Enabled(LimitFacts facts)
        {
            return facts != null && facts.Mode != "NONE";
        }

        public static string Meta(LimitFacts facts)
        {
            return "mode=" + facts.Mode + ";pcu=" + N(facts.PcuUsed) + ";pcuMax=" + N(facts.PcuMax)
                + ";blocks=" + N(facts.BlocksUsed) + ";blocksMax=" + N(facts.BlocksMax) + ";maxGridSize=" + N(facts.MaxGridSize)
                + ";faction=" + GridTable.Clean(facts.FactionTag, 8) + ";types=" + N(facts.Types.Count) + ";grids=" + N(facts.Grids.Count);
        }

        public static string[] Cells(LimitFacts facts)
        {
            var types = new List<LimitType>(facts.Types);
            types.Sort(delegate(LimitType a, LimitType b)
            {
                var c = Fill(b).CompareTo(Fill(a));
                return c != 0 ? c : string.CompareOrdinal(a.Type, b.Type);
            });
            var grids = new List<LimitGrid>(facts.Grids);
            grids.Sort(delegate(LimitGrid a, LimitGrid b)
            {
                var c = b.Pcu.CompareTo(a.Pcu);
                return c != 0 ? c : a.EntityId.CompareTo(b.EntityId);
            });

            var cells = new List<string>();
            for (var i = 0; i < types.Count && i < MaxTypes; i++)
            {
                cells.Add("type");
                cells.Add(string.Empty);
                cells.Add(GridTable.Clean(types[i].Type, 48));
                cells.Add(N(types[i].Used));
                cells.Add(N(types[i].Limit));
            }

            for (var i = 0; i < grids.Count && i < MaxGrids; i++)
            {
                cells.Add("grid");
                cells.Add(grids[i].EntityId.ToString(CultureInfo.InvariantCulture));
                cells.Add(GridTable.Clean(grids[i].Name, 48));
                cells.Add(N(grids[i].Pcu));
                cells.Add(N(grids[i].Blocks));
            }

            return cells.ToArray();
        }

        /// <summary>How full a type limit is, 0..1+ (a type with no limit sorts last).</summary>
        public static double Fill(LimitType type)
        {
            return type.Limit > 0 ? type.Used / (double)type.Limit : -1;
        }

        public static string ChatText(LimitFacts facts)
        {
            if (!Enabled(facts))
            {
                return "This world has no block limits.";
            }

            var text = new StringBuilder();
            text.Append("PCU ").Append(N(facts.PcuUsed)).Append(facts.PcuMax >= 0 ? " / " + N(facts.PcuMax) : string.Empty);
            text.Append(", blocks ").Append(N(facts.BlocksUsed)).Append(facts.BlocksMax > 0 ? " / " + N(facts.BlocksMax) : string.Empty);
            if (facts.Mode == "PER_FACTION" && facts.FactionTag.Length > 0)
            {
                text.Append(" (shared by faction ").Append(GridTable.Clean(facts.FactionTag, 8)).Append(")");
            }

            var shown = 0;
            foreach (var type in facts.Types)
            {
                if (type.Limit > 0 && type.Used * 10 >= type.Limit * 8 && shown < 5)
                {
                    text.Append("\n  ").Append(GridTable.Clean(type.Type, 40)).Append(": ").Append(N(type.Used)).Append(" / ").Append(N(type.Limit));
                    shown++;
                }
            }

            return text.ToString();
        }

        public static string ModeText(string mode)
        {
            switch (mode)
            {
                case "GLOBALLY": return "for the whole world";
                case "PER_FACTION": return "per faction";
                case "PER_PLAYER": return "per player";
                default: return "off";
            }
        }

        private static string N(int value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }
    }

    // ---- Teleport to spawn ----------------------------------------------

    public sealed class TeleportFacts
    {
        public bool SpawnSet;
        public double SpawnX, SpawnY, SpawnZ;
        public bool HasCharacter;
        public bool Seated;
        public double X, Y, Z;
        public readonly List<NearbyPlayer> Nearby = new List<NearbyPlayer>();
        public long ActorIdentity;
    }

    /// <summary>
    /// Teleport to the server's spawn point (owner-set, HEIMDALL_PANEL_SPAWN
    /// "x,y,z" on each node). Not an escape from a fight: no hostile player
    /// within 1 km. Cooldown 10 min, owner-adjustable.
    /// </summary>
    public static class TeleportRules
    {
        public const int CooldownSeconds = 600;
        public const int InfoCooldownSeconds = 3;
        public const double EnemyClearanceM = 1000;
        public const double AlreadyThereM = 100;
        public const double CoordinateLimit = 1.0e9;

        /// <summary>"x,y,z" (invariant, finite, within 1e9 m of the centre). False for anything else.</summary>
        public static bool TryParseSpawn(string text, out double x, out double y, out double z)
        {
            x = y = z = 0;
            if (string.IsNullOrEmpty(text))
            {
                return false;
            }

            var parts = text.Split(',');
            if (parts.Length != 3)
            {
                return false;
            }

            return Coordinate(parts[0], out x) && Coordinate(parts[1], out y) && Coordinate(parts[2], out z);
        }

        private static bool Coordinate(string text, out double value)
        {
            return double.TryParse(text.Trim(), NumberStyles.Float, CultureInfo.InvariantCulture, out value)
                && !double.IsNaN(value) && !double.IsInfinity(value) && Math.Abs(value) <= CoordinateLimit;
        }

        public static double Distance(TeleportFacts facts)
        {
            var dx = facts.X - facts.SpawnX;
            var dy = facts.Y - facts.SpawnY;
            var dz = facts.Z - facts.SpawnZ;
            return Math.Sqrt(dx * dx + dy * dy + dz * dz);
        }

        public static Verdict Check(TeleportFacts facts)
        {
            if (facts == null || !facts.SpawnSet)
            {
                return new Verdict("no-spawn", "This server has no spawn point set.");
            }

            if (!facts.HasCharacter)
            {
                return new Verdict("no-character", "You need a living character to teleport.");
            }

            if (facts.Seated)
            {
                return new Verdict("actor-seated", "Leave the seat first.");
            }

            foreach (var player in facts.Nearby)
            {
                if (player.Identity != facts.ActorIdentity && player.Hostile && player.DistanceM <= EnemyClearanceM)
                {
                    return new Verdict("enemies-nearby", "A hostile player is within 1 km. Teleport is not a way out of a fight.");
                }
            }

            if (Distance(facts) <= AlreadyThereM)
            {
                return new Verdict("already-there", "You are already at the spawn point.");
            }

            return Verdict.Ok;
        }

        public static string InfoText(Verdict verdict, double distanceM)
        {
            if (verdict.Allowed)
            {
                return "Ready. The spawn point is " + DistanceText(distanceM) + " away.";
            }

            return verdict.Code == "already-there" || verdict.Code == "no-spawn" ? verdict.Text : "Not now: " + verdict.Text;
        }

        public static string DistanceText(double metres)
        {
            if (metres < 0 || double.IsNaN(metres))
            {
                return "-";
            }

            return metres >= 1000 ? (metres / 1000).ToString("0.0", CultureInfo.InvariantCulture) + " km" : ((int)metres).ToString(CultureInfo.InvariantCulture) + " m";
        }
    }

    // ---- Faction --------------------------------------------------------

    public sealed class FactionMemberFacts
    {
        public long Identity;
        public string Name = string.Empty;
        public bool Founder;
        public bool Leader;
        public bool Online;
    }

    public sealed class FactionRelationFacts
    {
        public string Tag = string.Empty;
        public string Name = string.Empty;
        /// <summary>Neutral, Enemies, Allies or Friends (MyRelationsBetweenFactions).</summary>
        public string Relation = "Neutral";
        public bool Npc;
    }

    public sealed class FactionFacts
    {
        public bool InFaction;
        public string Tag = string.Empty;
        public string Name = string.Empty;
        public string Description = string.Empty;
        public long ActorIdentity;
        public bool AcceptHumans;
        public bool AutoAcceptMember;
        public int JoinRequests;
        public readonly List<FactionMemberFacts> Members = new List<FactionMemberFacts>();
        public readonly List<FactionRelationFacts> Relations = new List<FactionRelationFacts>();
    }

    /// <summary>
    /// The Faction page, read-only: your faction, its members (online first),
    /// and its relations with player factions that are not neutral. Joining,
    /// leaving, war and peace stay in the game's own faction screen.
    /// </summary>
    public static class FactionView
    {
        public static readonly string[] Header = { "kind", "name", "detail", "flag" };
        public const int Columns = 4;
        public const int MaxMembers = 60;
        public const int MaxRelations = 40;
        public const int CooldownSeconds = 3;

        public static string Role(FactionMemberFacts member)
        {
            return member.Founder ? "Founder" : member.Leader ? "Leader" : "Member";
        }

        public static string MyRole(FactionFacts facts)
        {
            foreach (var member in facts.Members)
            {
                if (member.Identity == facts.ActorIdentity)
                {
                    return Role(member);
                }
            }

            return "-";
        }

        public static string Meta(FactionFacts facts)
        {
            if (!facts.InFaction)
            {
                return "inFaction=0";
            }

            var online = 0;
            foreach (var member in facts.Members)
            {
                if (member.Online)
                {
                    online++;
                }
            }

            return "inFaction=1;tag=" + Clean(facts.Tag, 8) + ";name=" + Clean(facts.Name, 64) + ";role=" + MyRole(facts)
                + ";members=" + N(facts.Members.Count) + ";online=" + N(online) + ";acceptHumans=" + (facts.AcceptHumans ? "1" : "0")
                + ";autoAccept=" + (facts.AutoAcceptMember ? "1" : "0") + ";joinRequests=" + N(facts.JoinRequests);
        }

        public static string[] Cells(FactionFacts facts)
        {
            var cells = new List<string>();
            if (!facts.InFaction)
            {
                return cells.ToArray();
            }

            var members = new List<FactionMemberFacts>(facts.Members);
            members.Sort(delegate(FactionMemberFacts a, FactionMemberFacts b)
            {
                var c = b.Online.CompareTo(a.Online);
                if (c != 0) return c;
                c = Rank(b).CompareTo(Rank(a));
                return c != 0 ? c : string.Compare(a.Name, b.Name, StringComparison.OrdinalIgnoreCase);
            });
            for (var i = 0; i < members.Count && i < MaxMembers; i++)
            {
                cells.Add("member");
                cells.Add(Clean(members[i].Name, 40));
                cells.Add(Role(members[i]));
                cells.Add(members[i].Online ? "1" : "0");
            }

            var relations = new List<FactionRelationFacts>();
            foreach (var relation in facts.Relations)
            {
                if (!relation.Npc && relation.Relation != "Neutral")
                {
                    relations.Add(relation);
                }
            }

            relations.Sort(delegate(FactionRelationFacts a, FactionRelationFacts b)
            {
                var c = Hostility(b).CompareTo(Hostility(a));
                return c != 0 ? c : string.CompareOrdinal(a.Tag, b.Tag);
            });
            for (var i = 0; i < relations.Count && i < MaxRelations; i++)
            {
                cells.Add("relation");
                cells.Add(Clean(relations[i].Tag, 8) + " " + Clean(relations[i].Name, 32));
                cells.Add(RelationText(relations[i].Relation));
                cells.Add(relations[i].Relation == "Enemies" ? "1" : "0");
            }

            return cells.ToArray();
        }

        public static string RelationText(string relation)
        {
            switch (relation)
            {
                case "Enemies": return "At war";
                case "Friends": return "Friends";
                case "Allies": return "Allies";
                default: return "Neutral";
            }
        }

        public static string ChatText(FactionFacts facts)
        {
            if (!facts.InFaction)
            {
                return "You are not in a faction. Join or found one in the game's Factions screen.";
            }

            var online = 0;
            foreach (var member in facts.Members)
            {
                if (member.Online) online++;
            }

            var wars = 0;
            foreach (var relation in facts.Relations)
            {
                if (!relation.Npc && relation.Relation == "Enemies") wars++;
            }

            return "[" + Clean(facts.Tag, 8) + "] " + Clean(facts.Name, 48) + ": you are " + MyRole(facts) + ", " + N(facts.Members.Count)
                + " members (" + N(online) + " online), at war with " + N(wars) + " player faction" + (wars == 1 ? "" : "s") + ".";
        }

        private static int Rank(FactionMemberFacts member)
        {
            return member.Founder ? 2 : member.Leader ? 1 : 0;
        }

        private static int Hostility(FactionRelationFacts relation)
        {
            return relation.Relation == "Enemies" ? 2 : relation.Relation == "Allies" ? 1 : 0;
        }

        private static string Clean(string text, int max)
        {
            return HeimdallClient.HeimdallPanelMessage.MetaValue(GridTable.Clean(text, max));
        }

        private static string N(int value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }
    }

    // ---- Server rules ---------------------------------------------------

    /// <summary>One line of the Server rules page.</summary>
    public sealed class RuleRow
    {
        public string Group;
        public string Label;
        public string Value;

        public RuleRow(string group, string label, string value)
        {
            Group = group;
            Label = label;
            Value = value;
        }
    }

    /// <summary>
    /// The Server rules page: the world settings players ask about, read from
    /// the engine (so they are always the real ones), grouped. The owner's own
    /// rules text is the message of the day (the client asks for it next).
    /// </summary>
    public static class RulesView
    {
        public static readonly string[] Header = { "group", "label", "value" };
        public const int Columns = 3;
        public const int MaxRows = 48;
        public const int CooldownSeconds = 5;

        public static string OnOff(bool value)
        {
            return value ? "On" : "Off";
        }

        /// <summary>"x3", "x0.5", "x1".</summary>
        public static string Times(double value)
        {
            if (double.IsNaN(value) || double.IsInfinity(value))
            {
                return "-";
            }

            return "x" + Math.Round(value, 2).ToString("0.##", CultureInfo.InvariantCulture);
        }

        public static string Count(long value, string none)
        {
            return value <= 0 ? none : value.ToString(CultureInfo.InvariantCulture);
        }

        public static string Minutes(double minutes)
        {
            if (minutes <= 0)
            {
                return "Off";
            }

            return minutes >= 60 && Math.Abs(minutes % 60) < 0.01 ? (minutes / 60).ToString("0", CultureInfo.InvariantCulture) + " h" : minutes.ToString("0", CultureInfo.InvariantCulture) + " min";
        }

        public static string[] Cells(List<RuleRow> rows)
        {
            var cells = new List<string>();
            for (var i = 0; i < rows.Count && i < MaxRows; i++)
            {
                cells.Add(GridTable.Clean(rows[i].Group, 24));
                cells.Add(GridTable.Clean(rows[i].Label, 48));
                cells.Add(GridTable.Clean(rows[i].Value, 48));
            }

            return cells.ToArray();
        }

        public static string ChatText(List<RuleRow> rows)
        {
            var text = new StringBuilder("Server rules:");
            for (var i = 0; i < rows.Count && i < 12; i++)
            {
                text.Append("\n  ").Append(rows[i].Label).Append(": ").Append(rows[i].Value);
            }

            if (rows.Count > 12)
            {
                text.Append("\n  ... and ").Append((rows.Count - 12).ToString(CultureInfo.InvariantCulture)).Append(" more in the panel.");
            }

            return text.ToString();
        }
    }

    // ---- Backups --------------------------------------------------------

    public sealed class BackupRow
    {
        public string ArchiveId = string.Empty;
        public string Name = string.Empty;
        public bool Removed;
    }

    /// <summary>
    /// The Backups page runs L2's own <c>backup.list</c> and <c>backup.restore</c>
    /// (ranks, the 10-minute player cooldown, once-per-backup and the no-copy
    /// guard all stay in L2 and the Controller). backup.list answers with
    /// chat text; this reads it back into rows. The format is L2's
    /// (BackupCommandHandlers.HandleList): a heading line, then one line per
    /// archive, two spaces, the ID, two spaces, the first grid name, and
    /// "(removed)" when the grid is gone. A line that does not fit is skipped.
    /// </summary>
    public static class BackupList
    {
        public static readonly string[] Header = { "id", "name", "removed" };
        public const int Columns = 3;
        public const int MaxRows = 20;
        public const string RemovedMark = "(removed)";
        /// <summary>L5's Commands, when published: Func&lt;string, bool&gt;, true when invoke may run that command.</summary>
        public const string InvokableSlot = "heimdall.sdk.v1.invokable";
        public const string RestoreSoonText = "Restores open soon";

        public static List<BackupRow> Parse(string text)
        {
            var rows = new List<BackupRow>();
            if (string.IsNullOrEmpty(text))
            {
                return rows;
            }

            foreach (var raw in text.Replace("\r", string.Empty).Split('\n'))
            {
                if (!raw.StartsWith("  ", StringComparison.Ordinal) || rows.Count >= MaxRows)
                {
                    continue;
                }

                var line = raw.Trim();
                var space = line.IndexOf("  ", StringComparison.Ordinal);
                var id = space < 0 ? line : line.Substring(0, space);
                if (!SafeId(id))
                {
                    continue;
                }

                var rest = space < 0 ? string.Empty : line.Substring(space).Trim();
                var row = new BackupRow { ArchiveId = id };
                if (rest.EndsWith(RemovedMark, StringComparison.Ordinal))
                {
                    row.Removed = true;
                    rest = rest.Substring(0, rest.Length - RemovedMark.Length).Trim();
                }

                row.Name = GridTable.Clean(rest, 48);
                rows.Add(row);
            }

            return rows;
        }

        /// <summary>The Controller's archive ID rule (backup.rs is_safe_id): 1..64 of [a-z0-9-], starting with a letter or digit.</summary>
        public static bool SafeId(string id)
        {
            if (string.IsNullOrEmpty(id) || id.Length > 64 || id[0] == '-')
            {
                return false;
            }

            foreach (var c in id)
            {
                if (!(c >= 'a' && c <= 'z') && !(c >= '0' && c <= '9') && c != '-')
                {
                    return false;
                }
            }

            return true;
        }

        public static string[] Cells(List<BackupRow> rows)
        {
            var cells = new List<string>();
            foreach (var row in rows)
            {
                cells.Add(row.ArchiveId);
                cells.Add(row.Name);
                cells.Add(row.Removed ? "1" : "0");
            }

            return cells.ToArray();
        }
    }
}
