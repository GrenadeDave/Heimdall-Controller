using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace Heimdall.Native.Panel
{
    // L7-02: Fix ship and Convert respawn ship, the engine-free half. The
    // engine reads (PanelGrids, PanelPlugin) fill these facts in; the rules
    // decide. Offline tests (verification\HeimdallPanelTests.cs) cover every
    // refusal. C# 5 only: the tests compile this with /langversion:5.

    /// <summary>One grid of the group a fix or keep acts on, as read on the game thread.</summary>
    public sealed class MemberFacts
    {
        public long EntityId;
        public string Name;
        public long[] BigOwners = new long[0];
        public bool HasOwnableBlocks;
        public bool IsRespawn;

        /// <summary>The engine's own "blocks are moving between grids" flag.</summary>
        public bool EngineTransfer;

        /// <summary>L1's transfer state, when loaded: fenced (Fence) or still arriving (Destination).</summary>
        public bool Fenced;

        /// <summary>An open L2 archive, restore or cleanup job, when Backup is loaded.</summary>
        public bool BackupBusy;

        /// <summary>Identities seated in the grid's cockpits, cryo pods and seats.</summary>
        public long[] Seated = new long[0];
    }

    /// <summary>Another player's character near the group.</summary>
    public sealed class NearbyPlayer
    {
        public long Identity;
        public double DistanceM;

        /// <summary>The actor's faction relation says enemies (or no faction in common and not friends).</summary>
        public bool Hostile;
    }

    public sealed class FixFacts
    {
        public long ActorIdentity;
        public List<MemberFacts> Members = new List<MemberFacts>();
        public List<NearbyPlayer> Nearby = new List<NearbyPlayer>();
    }

    /// <summary>A refusal: a short code for audit and meta, and the player's text.</summary>
    public sealed class Verdict
    {
        public readonly string Code;
        public readonly string Text;

        public Verdict(string code, string text)
        {
            Code = code;
            Text = text;
        }

        public bool Allowed
        {
            get { return Code == null; }
        }

        public static readonly Verdict Ok = new Verdict(null, null);
    }

    public static class FixRules
    {
        /// <summary>
        /// Fix ship is on unless the owner sets HEIMDALL_PANEL_FIX=0 (or off, false) on the
        /// node. L7-02a had it off by default: a fixed ship comes back under new entity
        /// IDs, and until L2-13 recorded them as a copy of the backup taken first
        /// (heimdall.backup.v1.lineage), changing one block let that backup restore a
        /// second ship. L7-05 proved the guard live and turned the default back on.
        /// </summary>
        public const string SwitchVariable = "HEIMDALL_PANEL_FIX";
        public const string OffText = "Fix ship is turned off on this server.";

        /// <summary>Unset, empty or anything else: on. "0", "off" or "false" (any case, spaces ignored): off.</summary>
        public static bool SwitchOn(string value)
        {
            if (value == null)
            {
                return true;
            }

            var word = value.Trim();
            return !(word == "0" || string.Equals(word, "off", StringComparison.OrdinalIgnoreCase) || string.Equals(word, "false", StringComparison.OrdinalIgnoreCase));
        }

        /// <summary>A fix closes and re-adds the whole physical group; a larger group is an admin's job.</summary>
        public const int MaxGroupGrids = 16;

        /// <summary>Another player's character this close (m, from the group's bounding box) blocks a fix.</summary>
        public const double PlayerClearanceM = 50;

        /// <summary>A hostile player's character this close (m) blocks a fix.</summary>
        public const double EnemyClearanceM = 1000;

        /// <summary>Default cooldown of <c>ext.panel.fix</c>; the owner changes it with extensions.cooldownSeconds.</summary>
        public const int CooldownSeconds = 300;

        /// <summary>How long the client and the panel gate wait for a fix (archive plus re-add).</summary>
        public const int AnswerSeconds = 150;

        /// <summary>
        /// The checks before a backup, and again just before the group is closed.
        /// Order matters only for which reason the player sees first.
        /// </summary>
        public static Verdict Check(FixFacts facts)
        {
            if (facts == null || facts.Members.Count == 0)
            {
                return new Verdict("grid-gone", "That grid no longer exists.");
            }

            if (facts.Members.Count > MaxGroupGrids)
            {
                return new Verdict("group-too-large", "That ship is joined to " + facts.Members.Count + " grids. Ask an admin to fix it.");
            }

            var ownsOne = false;
            foreach (var member in facts.Members)
            {
                var owners = member.BigOwners ?? new long[0];
                if (owners.Length == 0)
                {
                    // Armour-only subgrids (no ownable blocks) have no owner; a grid with
                    // ownable blocks and no owner is nobody's and cannot be moved by a player.
                    if (member.HasOwnableBlocks)
                    {
                        return new Verdict("not-your-grid", "Part of that ship (" + Short(member.Name) + ") belongs to nobody.");
                    }

                    continue;
                }

                if (Array.IndexOf(owners, facts.ActorIdentity) < 0)
                {
                    return new Verdict("not-your-grid", "Part of that ship (" + Short(member.Name) + ") belongs to another player.");
                }

                ownsOne = true;
            }

            if (!ownsOne)
            {
                return new Verdict("not-your-grid", "That grid is not yours.");
            }

            foreach (var member in facts.Members)
            {
                if (member.Fenced || member.EngineTransfer)
                {
                    return new Verdict("in-transfer", "That ship is being moved to another server. Try again when it has arrived.");
                }

                if (member.BackupBusy)
                {
                    return new Verdict("backup-busy", "A backup or restore is working on that ship. Try again in a minute.");
                }
            }

            foreach (var member in facts.Members)
            {
                foreach (var seated in member.Seated ?? new long[0])
                {
                    if (seated == facts.ActorIdentity)
                    {
                        return new Verdict("actor-seated", "Leave the seat first, then fix the ship.");
                    }

                    return new Verdict("occupied", "Someone is sitting in that ship.");
                }
            }

            foreach (var player in facts.Nearby)
            {
                if (player.Identity == facts.ActorIdentity)
                {
                    continue;
                }

                if (player.Hostile && player.DistanceM <= EnemyClearanceM)
                {
                    return new Verdict("enemies-nearby", "An enemy player is within " + N(EnemyClearanceM) + " m of that ship.");
                }

                if (player.DistanceM <= PlayerClearanceM)
                {
                    return new Verdict("players-nearby", "Another player is on or next to that ship.");
                }
            }

            return Verdict.Ok;
        }

        /// <summary>The archiver's answer is good enough only when verified and it covers exactly the live group.</summary>
        public static Verdict CheckArchive(bool verified, string archiveId, long[] archived, IList<long> live)
        {
            if (!verified || string.IsNullOrEmpty(archiveId))
            {
                return new Verdict("archive-unverified", "The backup could not be verified, so nothing was changed.");
            }

            if (!SameSet(archived, live))
            {
                return new Verdict("group-changed", "The ship changed while it was being backed up, so nothing was changed.");
            }

            return Verdict.Ok;
        }

        public static bool SameSet(IList<long> a, IList<long> b)
        {
            if (a == null || b == null || a.Count != b.Count)
            {
                return false;
            }

            var left = new HashSet<long>(a);
            return left.Count == b.Count && left.SetEquals(b);
        }

        /// <summary>The chat and panel text of a finished fix.</summary>
        public static string DoneText(string name, int grids, string archiveId)
        {
            return "Fixed " + Short(name) + (grids > 1 ? " (" + grids + " grids)" : string.Empty) + ". Backup " + archiveId + " was taken first.";
        }

        /// <summary><c>old>new,old>new</c> for the audit detail and the receipt.</summary>
        public static string Mapping(IList<long> oldIds, IList<long> newIds)
        {
            var text = new StringBuilder();
            for (var i = 0; i < oldIds.Count && i < newIds.Count; i++)
            {
                if (i > 0)
                {
                    text.Append(',');
                }

                text.Append(oldIds[i].ToString(CultureInfo.InvariantCulture)).Append('>').Append(newIds[i].ToString(CultureInfo.InvariantCulture));
            }

            return text.ToString();
        }

        internal static string Short(string name)
        {
            return GridTable.Clean(name, 40);
        }

        private static string N(double value)
        {
            return ((long)value).ToString(CultureInfo.InvariantCulture);
        }
    }

    public static class KeepRules
    {
        /// <summary>Default cooldown of <c>ext.panel.keep</c>; the per-N-hours limit is separate and durable.</summary>
        public const int CooldownSeconds = 10;

        /// <summary>Most hours a limit may be set to (one week).</summary>
        public const int MaxLimitHours = 168;

        /// <summary>
        /// The grids whose respawn flag will be cleared: every respawn grid of the
        /// group, all of which the actor must own. Null with a refusal otherwise.
        /// </summary>
        public static List<MemberFacts> Targets(long actorIdentity, IList<MemberFacts> members, out Verdict verdict)
        {
            verdict = Verdict.Ok;
            var targets = new List<MemberFacts>();
            if (members == null || members.Count == 0)
            {
                verdict = new Verdict("grid-gone", "That grid no longer exists.");
                return null;
            }

            foreach (var member in members)
            {
                if (!member.IsRespawn)
                {
                    continue;
                }

                var owners = member.BigOwners ?? new long[0];
                if (owners.Length > 0 && Array.IndexOf(owners, actorIdentity) < 0)
                {
                    verdict = new Verdict("not-your-grid", "That respawn ship is not yours.");
                    return null;
                }

                if (owners.Length == 0 && member.HasOwnableBlocks)
                {
                    verdict = new Verdict("not-your-grid", "That respawn ship belongs to nobody.");
                    return null;
                }

                targets.Add(member);
            }

            if (targets.Count == 0)
            {
                verdict = new Verdict("not-respawn", "That ship is not a respawn ship.");
                return null;
            }

            foreach (var member in members)
            {
                if (member.Fenced || member.EngineTransfer)
                {
                    verdict = new Verdict("in-transfer", "That ship is being moved to another server. Try again when it has arrived.");
                    return null;
                }
            }

            return targets;
        }

        public static string DoneText(string name, int grids)
        {
            return FixRules.Short(name) + (grids > 1 ? " and its " + (grids - 1) + " attached grid" + (grids > 2 ? "s" : string.Empty) : string.Empty)
                + " will no longer be removed as a respawn ship.";
        }
    }

    /// <summary>
    /// The optional "one respawn conversion per N hours per player" limit. It must
    /// survive restarts, so it is a small text file (one "steamId unixSeconds" line
    /// per player, the last conversion), not Commands' in-memory cooldown.
    /// </summary>
    public sealed class KeepLedger
    {
        public const int MaxEntries = 10000;

        private readonly Dictionary<ulong, long> _last = new Dictionary<ulong, long>();

        public int Count
        {
            get { return _last.Count; }
        }

        /// <summary>Bad lines are skipped; the newest time wins for a repeated player.</summary>
        public static KeepLedger Parse(string text)
        {
            var ledger = new KeepLedger();
            if (string.IsNullOrEmpty(text))
            {
                return ledger;
            }

            foreach (var raw in text.Split('\n'))
            {
                var line = raw.Trim();
                var space = line.IndexOf(' ');
                ulong steam;
                long at;
                if (space <= 0
                    || !ulong.TryParse(line.Substring(0, space), NumberStyles.None, CultureInfo.InvariantCulture, out steam) || steam == 0
                    || !long.TryParse(line.Substring(space + 1), NumberStyles.None, CultureInfo.InvariantCulture, out at))
                {
                    continue;
                }

                long seen;
                if (!ledger._last.TryGetValue(steam, out seen) || at > seen)
                {
                    if (ledger._last.Count < MaxEntries || ledger._last.ContainsKey(steam))
                    {
                        ledger._last[steam] = at;
                    }
                }
            }

            return ledger;
        }

        /// <summary>Seconds the player must still wait; 0 when allowed or when the limit is off (hours 0).</summary>
        public long WaitSeconds(ulong steam, long nowUnix, int limitHours)
        {
            long at;
            if (limitHours <= 0 || !_last.TryGetValue(steam, out at))
            {
                return 0;
            }

            var until = at + limitHours * 3600L;
            return until > nowUnix ? until - nowUnix : 0;
        }

        /// <summary>Record a conversion. Entries older than the limit are dropped first, so the file stays small.</summary>
        public void Record(ulong steam, long nowUnix, int limitHours)
        {
            if (limitHours > 0)
            {
                var stale = new List<ulong>();
                foreach (var pair in _last)
                {
                    if (pair.Value + limitHours * 3600L <= nowUnix)
                    {
                        stale.Add(pair.Key);
                    }
                }

                foreach (var key in stale)
                {
                    _last.Remove(key);
                }
            }

            if (_last.Count >= MaxEntries && !_last.ContainsKey(steam))
            {
                // Full of live entries: drop the oldest.
                var oldest = 0UL;
                var oldestAt = long.MaxValue;
                foreach (var pair in _last)
                {
                    if (pair.Value < oldestAt)
                    {
                        oldest = pair.Key;
                        oldestAt = pair.Value;
                    }
                }

                _last.Remove(oldest);
            }

            _last[steam] = nowUnix;
        }

        public string Serialize()
        {
            var keys = new List<ulong>(_last.Keys);
            keys.Sort();
            var text = new StringBuilder();
            foreach (var key in keys)
            {
                text.Append(key.ToString(CultureInfo.InvariantCulture)).Append(' ').Append(_last[key].ToString(CultureInfo.InvariantCulture)).Append('\n');
            }

            return text.ToString();
        }

        /// <summary>"3 h 20 min" style text for a wait.</summary>
        public static string WaitText(long seconds)
        {
            if (seconds < 60)
            {
                return seconds.ToString(CultureInfo.InvariantCulture) + " s";
            }

            var minutes = (seconds + 59) / 60;
            if (minutes < 60)
            {
                return minutes.ToString(CultureInfo.InvariantCulture) + " min";
            }

            var hours = minutes / 60;
            var rest = minutes % 60;
            return hours.ToString(CultureInfo.InvariantCulture) + " h" + (rest > 0 ? " " + rest.ToString(CultureInfo.InvariantCulture) + " min" : string.Empty);
        }
    }
}
