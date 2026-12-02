using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.Threading;

namespace Heimdall.Native.Commands
{
    /// <summary>One PvE sphere on this node (squared radius kept for the hit test).</summary>
    public struct PveZone
    {
        public string Id;
        public double X;
        public double Y;
        public double Z;
        public double Radius;
        public double RadiusSquared;
    }

    /// <summary>
    /// L5-10 (COMMANDS.md section 18): the PvE this node enforces, the Controller's
    /// <c>pveHere</c>. Immutable once parsed; the damage handler reads one reference.
    /// Engine-free.
    /// </summary>
    public sealed class PveSettings
    {
        public const int MaxZones = 64;
        public static readonly PveSettings Off = new PveSettings();

        /// <summary>The whole node is PvE (cluster or node scope).</summary>
        public bool Whole;

        /// <summary>off, cluster, node or zones.</summary>
        public string Scope = "off";

        public bool TurretFilter = true;
        public PveZone[] Zones = new PveZone[0];

        /// <summary>PvE applies somewhere on this node.</summary>
        public bool Any
        {
            get { return Whole || Zones.Length > 0; }
        }

        public static PveSettings Parse(Dictionary<string, object> json)
        {
            if (json == null)
            {
                return Off;
            }

            var settings = new PveSettings();
            object value;
            settings.Whole = json.TryGetValue("whole", out value) && value is bool && (bool)value;
            settings.TurretFilter = !json.TryGetValue("turretFilter", out value) || !(value is bool) || (bool)value;
            var scope = json.TryGetValue("scope", out value) ? value as string : null;
            settings.Scope = scope == "cluster" || scope == "node" || scope == "zones" ? scope : "off";
            var zones = new List<PveZone>();
            var list = json.TryGetValue("zones", out value) ? value as System.Collections.IEnumerable : null;
            if (list != null && !(list is string))
            {
                foreach (var item in list)
                {
                    var zone = item as Dictionary<string, object>;
                    if (zone == null || zones.Count >= MaxZones)
                    {
                        continue;
                    }

                    double x, y, z, radius;
                    var id = zone.TryGetValue("id", out value) ? value as string : null;
                    if (!string.IsNullOrEmpty(id) && Number(zone, "x", out x) && Number(zone, "y", out y) && Number(zone, "z", out z) &&
                        Number(zone, "radius", out radius) && radius >= 1)
                    {
                        zones.Add(new PveZone { Id = id, X = x, Y = y, Z = z, Radius = radius, RadiusSquared = radius * radius });
                    }
                }
            }

            settings.Zones = zones.ToArray();
            if (!settings.Whole && settings.Zones.Length == 0)
            {
                settings.Scope = "off";
            }
            else if (!settings.Whole)
            {
                settings.Scope = "zones";
            }
            else if (settings.Scope != "cluster")
            {
                settings.Scope = "node";
            }

            return settings;
        }

        /// <summary>Null when the position is not in PvE; otherwise cluster, node or the zone's ID.</summary>
        public string Where(double x, double y, double z)
        {
            if (Whole)
            {
                return Scope;
            }

            for (var i = 0; i < Zones.Length; i++)
            {
                var dx = x - Zones[i].X;
                var dy = y - Zones[i].Y;
                var dz = z - Zones[i].Z;
                if (dx * dx + dy * dy + dz * dz <= Zones[i].RadiusSquared)
                {
                    return Zones[i].Id;
                }
            }

            return null;
        }

        /// <summary>A short, stable description for the node report.</summary>
        public string Describe()
        {
            var ids = new List<string>();
            foreach (var zone in Zones)
            {
                ids.Add(zone.Id);
            }

            return Scope + (ids.Count > 0 ? ":" + string.Join(",", ids.ToArray()) : string.Empty) + (TurretFilter ? ";turrets" : string.Empty);
        }

        private static bool Number(Dictionary<string, object> json, string key, out double number)
        {
            number = 0;
            object value;
            if (!json.TryGetValue(key, out value) || value == null || value is bool || value is string)
            {
                return false;
            }

            try
            {
                number = Convert.ToDouble(value, CultureInfo.InvariantCulture);
                return !double.IsNaN(number) && !double.IsInfinity(number);
            }
            catch (Exception)
            {
                return false;
            }
        }
    }

    /// <summary>What the cache asks the world (engine side: Keen's player and faction collections).</summary>
    public interface IPveFacts
    {
        /// <summary>An identity bound to a Steam ID (not an NPC, not unowned).</summary>
        bool IsPlayer(long identity);

        /// <summary>The identity's faction ID, or 0.</summary>
        long FactionOf(long identity);
    }

    /// <summary>
    /// identity → (is a player, faction), cached because the damage handler runs on
    /// every hit. Thread-safe (the handler may run off the game thread). Cleared on
    /// any faction change, any player join or leave, and after <see cref="MaxAgeMs"/>
    /// as a safety net. Ownership is never cached: block and grid owners are read
    /// per hit, so an ownership change needs no invalidation.
    /// </summary>
    public sealed class PveIdentityCache
    {
        public const long MaxAgeMs = 60000;
        public const int MaxEntries = 4096;

        private readonly object _gate = new object();
        private readonly Dictionary<long, KeyValuePair<bool, long>> _known = new Dictionary<long, KeyValuePair<bool, long>>();
        private readonly IPveFacts _facts;
        private long _filledMs;
        private int _misses;

        public PveIdentityCache(IPveFacts facts)
        {
            _facts = facts;
        }

        public int Count
        {
            get
            {
                lock (_gate)
                {
                    return _known.Count;
                }
            }
        }

        /// <summary>Lookups that went to the world since the last <see cref="TakeMisses"/>.</summary>
        public int TakeMisses()
        {
            return Interlocked.Exchange(ref _misses, 0);
        }

        public void Invalidate()
        {
            lock (_gate)
            {
                _known.Clear();
            }
        }

        public KeyValuePair<bool, long> Get(long identity, long nowMs)
        {
            KeyValuePair<bool, long> fact;
            lock (_gate)
            {
                if (nowMs - _filledMs > MaxAgeMs || _known.Count >= MaxEntries)
                {
                    _known.Clear();
                    _filledMs = nowMs;
                }

                if (_known.TryGetValue(identity, out fact))
                {
                    return fact;
                }
            }

            Interlocked.Increment(ref _misses);
            var player = identity != 0 && _facts.IsPlayer(identity);
            fact = new KeyValuePair<bool, long>(player, player ? _facts.FactionOf(identity) : 0);
            lock (_gate)
            {
                _known[identity] = fact;
            }

            return fact;
        }
    }

    /// <summary>
    /// The rule (owner decisions, 29 Nov): inside PvE no player's thing damages another
    /// player's thing. NPC, unowned and abandoned things are fair game both ways; the
    /// same identity or the same faction is vanilla.
    /// </summary>
    public static class PveRules
    {
        /// <summary>Damage types never touched: no player is the cause.</summary>
        public static readonly string[] Untouched = { "Suicide", "Debug", "LowPressure", "Asphyxia", "Radioactivity", "Temperature" };

        public static bool UntouchedType(string damageType)
        {
            return damageType != null && Array.IndexOf(Untouched, damageType) >= 0;
        }

        /// <summary>True when the hit must do nothing (position already known to be in PvE).</summary>
        public static bool Protects(long attacker, long target, PveIdentityCache cache, long nowMs)
        {
            if (attacker == 0 || target == 0 || attacker == target)
            {
                return false;
            }

            var a = cache.Get(attacker, nowMs);
            if (!a.Key)
            {
                return false;
            }

            var t = cache.Get(target, nowMs);
            return t.Key && (a.Value == 0 || a.Value != t.Value);
        }

        /// <summary>
        /// L9-01: a grid or block attacker that resolves to no identity (its blocks
        /// set to Nobody, or an armor-only grid). Before, such a weapon was "unowned,
        /// fair game" and a player could ram, grind or detonate warheads on another
        /// player's things inside PvE. Now it never damages a player's thing in PvE.
        /// Unowned <em>targets</em> stay fair game.
        /// </summary>
        public const long UnownedWeapon = -1;

        /// <summary>
        /// L9-01: the rule over every identity behind each side. Victims: a functional
        /// block's own owner, else every big owner of its grid (before, only
        /// BigOwners[0]: welding more lights than the victim onto the victim's grid
        /// made the attacker that owner and unprotected the victim's own blocks).
        /// Attackers: the weapon's owner, or <see cref="UnownedWeapon"/>. When an
        /// attacker is one of the victims the hit is the attacker's own: vanilla.
        /// Otherwise protected when any attacker is protected from any victim.
        /// </summary>
        public static bool ProtectsAny(IList<long> attackers, IList<long> victims, PveIdentityCache cache, long nowMs)
        {
            if (attackers == null || victims == null)
            {
                return false;
            }

            for (var i = 0; i < attackers.Count; i++)
            {
                if (attackers[i] > 0 && victims.Contains(attackers[i]))
                {
                    return false;
                }
            }

            for (var v = 0; v < victims.Count; v++)
            {
                var victim = victims[v];
                if (victim <= 0)
                {
                    continue;
                }

                for (var i = 0; i < attackers.Count; i++)
                {
                    var attacker = attackers[i];
                    if (attacker == UnownedWeapon)
                    {
                        if (cache.Get(victim, nowMs).Key)
                        {
                            return true;
                        }

                        continue;
                    }

                    if (attacker > 0 && Protects(attacker, victim, cache, nowMs))
                    {
                        return true;
                    }
                }
            }

            return false;
        }

        /// <summary>Adds <paramref name="identity"/> once, ignoring 0.</summary>
        public static void AddIdentity(List<long> into, long identity)
        {
            if (identity != 0 && !into.Contains(identity))
            {
                into.Add(identity);
            }
        }

        /// <summary>
        /// L5-15: whose a block with no owner of its own is (armor, or a block set to
        /// Nobody). It is its builder's while that builder still owns at least one block on
        /// the grid (<paramref name="gridOwners"/>, Keen's SmallOwners). Otherwise it is
        /// the grid's main owners' (<paramref name="bigOwners"/>), as before.
        /// Why: before, welding more lights onto a player's grid than they own there
        /// made the welder the grid's only big owner, so the player's own armor counted
        /// as the welder's and was unprotected. Shared and gifted ships still work: a
        /// builder who gave away every block they owned there no longer claims the armor.
        /// </summary>
        public static List<long> UnownedBlockIdentities(long builtBy, IList<long> gridOwners, IList<long> bigOwners)
        {
            var owners = new List<long>(4);
            if (builtBy != 0 && gridOwners != null && gridOwners.Contains(builtBy))
            {
                owners.Add(builtBy);
                return owners;
            }

            if (bigOwners != null)
            {
                for (var i = 0; i < bigOwners.Count; i++)
                {
                    AddIdentity(owners, bigOwners[i]);
                }
            }

            return owners;
        }

        /// <summary>
        /// L5-15: who a weapon (a block, a ramming grid, a missile's launcher) counts as
        /// against <paramref name="victims"/>.
        /// <list type="bullet">
        /// <item>Owned by someone other than the victims: its owner (as before).</item>
        /// <item>Owned by a victim: its builders who aren't victims. A weapon built by one
        /// player and handed to another by ownership alone (vanilla allows it) was "the
        /// victim's own" and did damage (L9-01 #9a). A real gift moves the builder too
        /// (vanilla's grid transfer, which the receiver accepts), so it stays the
        /// receiver's own. No other builder: the owner's own, vanilla.</item>
        /// <item>Owned by no one: the victim's own only when a victim is its sole main
        /// builder (L9-03: a tie isn't enough), else <see cref="UnownedWeapon"/> (L9-01).</item>
        /// </list>
        /// <paramref name="builders"/>: a block's builder; a grid's main builders (most blocks).
        /// </summary>
        public static List<long> WeaponIdentities(long owner, IList<long> builders, IList<long> victims)
        {
            var result = new List<long>(2);
            if (owner == 0)
            {
                if (builders != null && victims != null && builders.Count == 1 && builders[0] != 0 && victims.Contains(builders[0]))
                {
                    result.Add(builders[0]);
                    return result;
                }

                result.Add(UnownedWeapon);
                return result;
            }

            if (victims != null && victims.Contains(owner) && builders != null)
            {
                for (var i = 0; i < builders.Count; i++)
                {
                    if (builders[i] > 0 && !victims.Contains(builders[i]))
                    {
                        AddIdentity(result, builders[i]);
                    }
                }

                if (result.Count > 0)
                {
                    return result;
                }
            }

            result.Add(owner);
            return result;
        }

        /// <summary>
        /// L5-15: the identities that built the most blocks (ties all count), ignoring
        /// blocks with no builder. Empty when nothing has one.
        /// </summary>
        public static long[] MainBuilders(IEnumerable<long> builtBy)
        {
            var counts = new Dictionary<long, int>();
            var best = 0;
            foreach (var who in builtBy)
            {
                if (who == 0)
                {
                    continue;
                }

                int count;
                counts.TryGetValue(who, out count);
                counts[who] = ++count;
                if (count > best)
                {
                    best = count;
                }
            }

            var main = new List<long>(1);
            foreach (var pair in counts)
            {
                if (pair.Value == best)
                {
                    main.Add(pair.Key);
                }
            }

            main.Sort();
            return main.ToArray();
        }

        /// <summary>
        /// L5-15b (L9-03 #2): inside PvE, may <paramref name="requester"/> NOT place or weld a
        /// block onto a grid whose main owners are <paramref name="bigOwners"/>? Refused when
        /// the grid's main owners include a player, the requester isn't one of them (not
        /// their own grid), and shares a faction with none of the player owners. NPC and
        /// unowned grids stay buildable. Before, a griefer could weld lights or armor onto
        /// another player's ship that its owner then couldn't remove in PvE.
        /// </summary>
        public static bool BuildRefused(long requester, IList<long> bigOwners, PveIdentityCache cache, long nowMs)
        {
            if (bigOwners == null || bigOwners.Count == 0 || cache == null)
            {
                return false;
            }

            if (requester != 0 && bigOwners.Contains(requester))
            {
                return false;
            }

            var faction = requester != 0 ? cache.Get(requester, nowMs).Value : 0;
            var playerOwned = false;
            for (var i = 0; i < bigOwners.Count; i++)
            {
                if (bigOwners[i] == 0)
                {
                    continue;
                }

                var owner = cache.Get(bigOwners[i], nowMs);
                if (!owner.Key)
                {
                    continue;
                }

                if (faction != 0 && owner.Value == faction)
                {
                    return false;
                }

                playerOwned = true;
            }

            return playerOwned;
        }
    }

    /// <summary>L5-15c (L9-03 follow-up): merging grids in PvE.</summary>
    public static class PveMerge
    {
        /// <summary>
        /// May two grids NOT merge inside PvE? Each side's identities are ALL its owners
        /// (BigOwners and SmallOwners), or its main builders when no one owns it (a lone
        /// armor block). Refused when both sides have players and any player on either side
        /// is neither a player on the other side nor in the same faction as one (L9-04: with
        /// main owners only, Ada kept one light on a ship she gave Bo by ownership, merged it
        /// into Bo's grid, and then owned a block there again). A side with no players (NPC,
        /// unowned, unbuilt) never refuses.
        /// Closes the side doors around <see cref="PveRules.BuildRefused"/>: a new static
        /// block placed against someone's base (Keen merges it in), and merge blocks.
        /// </summary>
        public static bool Refused(IList<long> sideA, IList<long> sideB, PveIdentityCache cache, long nowMs)
        {
            if (sideA == null || sideB == null || cache == null)
            {
                return false;
            }

            var playersA = Players(sideA, cache, nowMs);
            var playersB = Players(sideB, cache, nowMs);
            if (playersA.Count == 0 || playersB.Count == 0)
            {
                return false;
            }

            return !AllMatched(playersA, playersB) || !AllMatched(playersB, playersA);
        }

        /// <summary>Every player in <paramref name="side"/> is, or shares a faction with, someone in <paramref name="other"/>.</summary>
        private static bool AllMatched(List<KeyValuePair<long, long>> side, List<KeyValuePair<long, long>> other)
        {
            foreach (var a in side)
            {
                var matched = false;
                foreach (var b in other)
                {
                    if (a.Key == b.Key || (a.Value != 0 && a.Value == b.Value))
                    {
                        matched = true;
                        break;
                    }
                }

                if (!matched)
                {
                    return false;
                }
            }

            return true;
        }

        private static List<KeyValuePair<long, long>> Players(IList<long> identities, PveIdentityCache cache, long nowMs)
        {
            var players = new List<KeyValuePair<long, long>>(identities.Count);
            for (var i = 0; i < identities.Count; i++)
            {
                if (identities[i] <= 0)
                {
                    continue;
                }

                var fact = cache.Get(identities[i], nowMs);
                if (fact.Key)
                {
                    players.Add(new KeyValuePair<long, long>(identities[i], fact.Value));
                }
            }

            return players;
        }
    }

    /// <summary>
    /// L5-15b: at most one notice (and one report line) per key per <see cref="WindowMs"/>,
    /// counting what was held back. Thread-safe and bounded.
    /// </summary>
    public sealed class NoticeLimiter
    {
        public const long WindowMs = 10000;
        public const int MaxKeys = 4096;
        private readonly Dictionary<ulong, KeyValuePair<long, int>> _last = new Dictionary<ulong, KeyValuePair<long, int>>();

        /// <summary>True when a notice is due now; <paramref name="held"/> is how many were held back since the last one.</summary>
        public bool Due(ulong key, long nowMs, out int held)
        {
            held = 0;
            lock (_last)
            {
                KeyValuePair<long, int> entry;
                if (_last.TryGetValue(key, out entry) && nowMs >= entry.Key && nowMs - entry.Key < WindowMs)
                {
                    _last[key] = new KeyValuePair<long, int>(entry.Key, entry.Value + 1);
                    return false;
                }

                if (_last.Count >= MaxKeys)
                {
                    _last.Clear();
                }

                held = entry.Value;
                _last[key] = new KeyValuePair<long, int>(nowMs, 0);
                return true;
            }
        }
    }

    /// <summary>
    /// L5-15: a grid's main builders, kept for <see cref="MaxAgeMs"/> so a ram (many hits a
    /// second) counts its blocks once. Thread-safe; bounded at <see cref="MaxEntries"/>,
    /// evicting the oldest entry.
    /// </summary>
    public sealed class PveBuilderCache
    {
        public const long MaxAgeMs = 10000;
        public const int MaxEntries = 256;
        private readonly Dictionary<long, KeyValuePair<long, long[]>> _entries = new Dictionary<long, KeyValuePair<long, long[]>>();
        private long _computed;

        public long Computed
        {
            get { return Interlocked.Read(ref _computed); }
        }

        public int Count
        {
            get
            {
                lock (_entries)
                {
                    return _entries.Count;
                }
            }
        }

        public long[] Get(long grid, long nowMs, Func<long[]> compute)
        {
            lock (_entries)
            {
                KeyValuePair<long, long[]> entry;
                if (_entries.TryGetValue(grid, out entry) && nowMs - entry.Key < MaxAgeMs && nowMs >= entry.Key)
                {
                    return entry.Value;
                }
            }

            var builders = compute() ?? new long[0];
            Interlocked.Increment(ref _computed);
            lock (_entries)
            {
                if (_entries.Count >= MaxEntries && !_entries.ContainsKey(grid))
                {
                    // L9-03: evict the oldest entry only (before: the whole cache was cleared).
                    var oldest = 0L;
                    var oldestAt = long.MaxValue;
                    foreach (var pair in _entries)
                    {
                        if (pair.Value.Key < oldestAt)
                        {
                            oldestAt = pair.Value.Key;
                            oldest = pair.Key;
                        }
                    }

                    _entries.Remove(oldest);
                }

                _entries[grid] = new KeyValuePair<long, long[]>(nowMs, builders);
            }

            return builders;
        }
    }

    /// <summary>Handler cost, thread-safe. Ticks are Stopwatch ticks.</summary>
    public sealed class PveStats
    {
        private long _hits;
        private long _checked;
        private long _blocked;
        private long _ticks;
        private long _maxTicks;
        private long _turretChecks;
        private long _turretRefused;

        public long Hits
        {
            get { return Interlocked.Read(ref _hits); }
        }

        public long Blocked
        {
            get { return Interlocked.Read(ref _blocked); }
        }

        /// <summary>A hit the handler saw. <paramref name="resolved"/>: it looked up owners.</summary>
        public void Add(long ticks, bool resolved, bool blocked)
        {
            Interlocked.Increment(ref _hits);
            if (resolved)
            {
                Interlocked.Increment(ref _checked);
            }

            if (blocked)
            {
                Interlocked.Increment(ref _blocked);
            }

            Interlocked.Add(ref _ticks, ticks);
            long max;
            while (ticks > (max = Interlocked.Read(ref _maxTicks)) && Interlocked.CompareExchange(ref _maxTicks, ticks, max) != max)
            {
            }
        }

        public void AddTurret(bool refused)
        {
            Interlocked.Increment(ref _turretChecks);
            if (refused)
            {
                Interlocked.Increment(ref _turretRefused);
            }
        }

        /// <summary>Counts and costs as report fields; resets when asked.</summary>
        public string[] Snapshot(bool reset)
        {
            var hits = reset ? Interlocked.Exchange(ref _hits, 0) : Interlocked.Read(ref _hits);
            var resolved = reset ? Interlocked.Exchange(ref _checked, 0) : Interlocked.Read(ref _checked);
            var blocked = reset ? Interlocked.Exchange(ref _blocked, 0) : Interlocked.Read(ref _blocked);
            var ticks = reset ? Interlocked.Exchange(ref _ticks, 0) : Interlocked.Read(ref _ticks);
            var max = reset ? Interlocked.Exchange(ref _maxTicks, 0) : Interlocked.Read(ref _maxTicks);
            var turret = reset ? Interlocked.Exchange(ref _turretChecks, 0) : Interlocked.Read(ref _turretChecks);
            var refused = reset ? Interlocked.Exchange(ref _turretRefused, 0) : Interlocked.Read(ref _turretRefused);
            var nsPerTick = 1e9 / Stopwatch.Frequency;
            return new[]
            {
                "hits", hits.ToString(CultureInfo.InvariantCulture),
                "resolved", resolved.ToString(CultureInfo.InvariantCulture),
                "blocked", blocked.ToString(CultureInfo.InvariantCulture),
                "totalMs", (ticks * nsPerTick / 1e6).ToString("0.000", CultureInfo.InvariantCulture),
                "avgNs", (hits > 0 ? ticks * nsPerTick / hits : 0).ToString("0", CultureInfo.InvariantCulture),
                "maxNs", (max * nsPerTick).ToString("0", CultureInfo.InvariantCulture),
                "turretChecks", turret.ToString(CultureInfo.InvariantCulture),
                "turretRefused", refused.ToString(CultureInfo.InvariantCulture)
            };
        }
    }
}
