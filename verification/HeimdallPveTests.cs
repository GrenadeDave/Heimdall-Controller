using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Web.Script.Serialization;
using Heimdall.Native.Commands;

/// <summary>
/// Offline proof for L5-10 PvE protection (PveSettings, PveIdentityCache, PveRules,
/// PveStats): the scopes, the zone edge, who counts as a player, same identity and
/// same faction stay vanilla, NPC and unowned things stay fair game, and the cache
/// is cleared on invalidation and by age.
/// </summary>
internal static partial class CommandsTests
{
    private sealed class FakePveFacts : IPveFacts
    {
        public readonly HashSet<long> Players = new HashSet<long>();
        public readonly Dictionary<long, long> Factions = new Dictionary<long, long>();
        public int Lookups;

        public bool IsPlayer(long identity)
        {
            Lookups++;
            return Players.Contains(identity);
        }

        public long FactionOf(long identity)
        {
            long faction;
            return Factions.TryGetValue(identity, out faction) ? faction : 0;
        }
    }

    private static PveSettings PveFrom(string json)
    {
        return PveSettings.Parse(new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(json));
    }

    private static void PveRulesChecks()
    {
        // Scopes, as the Controller sends pveHere.
        Check("pve-off-default", !PveSettings.Off.Any && PveSettings.Parse(null) == PveSettings.Off && PveSettings.Off.Where(0, 0, 0) == null && PveSettings.Off.TurretFilter);
        var off = PveFrom("{\"whole\":false,\"scope\":\"off\",\"zones\":[],\"turretFilter\":true}");
        Check("pve-off-parsed", !off.Any && off.Scope == "off" && off.Where(1, 2, 3) == null);
        var cluster = PveFrom("{\"whole\":true,\"scope\":\"cluster\",\"zones\":[]}");
        Check("pve-cluster", cluster.Any && cluster.Where(1e9, 0, 0) == "cluster");
        var node = PveFrom("{\"whole\":true,\"scope\":\"node\",\"zones\":[],\"turretFilter\":false}");
        Check("pve-node", node.Where(-5, 0, 0) == "node" && !node.TurretFilter && node.Describe() == "node");
        var zones = PveFrom("{\"whole\":false,\"scope\":\"zones\",\"zones\":[{\"id\":\"spawn\",\"x\":100,\"y\":0,\"z\":0,\"radius\":50},{\"id\":\"bad\",\"x\":0,\"y\":0,\"z\":0,\"radius\":0.5},{\"id\":\"far\",\"x\":0,\"y\":1000,\"z\":0,\"radius\":10.5}]}");
        Check("pve-zones-parsed", zones.Any && zones.Zones.Length == 2 && zones.Scope == "zones" && zones.Describe() == "zones:spawn,far;turrets", zones.Describe());
        Check("pve-zone-edge-inclusive", zones.Where(150, 0, 0) == "spawn" && zones.Where(150.0001, 0, 0) == null && zones.Where(100, 0, 49.9) == "spawn");
        Check("pve-zone-second", zones.Where(0, 1010.5, 0) == "far" && zones.Where(0, 0, 0) == null);
        var junk = PveFrom("{\"whole\":\"yes\",\"zones\":\"x\"}");
        Check("pve-junk-is-off", !junk.Any && junk.Scope == "off");
        Check("pve-settings-child", CommandSettings.Parse(new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(
            "{\"pveHere\":{\"whole\":true,\"scope\":\"cluster\",\"zones\":[]}}")).Pve.Where(0, 0, 0) == "cluster"
            && !CommandSettings.Parse(new Dictionary<string, object>()).Pve.Any);

        // Who is protected from whom.
        var facts = new FakePveFacts();
        facts.Players.Add(1);
        facts.Players.Add(2);
        facts.Players.Add(3);
        facts.Factions[2] = 77;
        facts.Factions[3] = 77;
        var cache = new PveIdentityCache(facts);
        Check("pve-player-vs-player", PveRules.Protects(1, 2, cache, 0) && PveRules.Protects(2, 1, cache, 0));
        Check("pve-same-identity-vanilla", !PveRules.Protects(1, 1, cache, 0));
        Check("pve-same-faction-vanilla", !PveRules.Protects(2, 3, cache, 0) && !PveRules.Protects(3, 2, cache, 0));
        Check("pve-npc-hits-players", !PveRules.Protects(9, 1, cache, 0), "NPC 9 may damage player 1");
        Check("pve-players-hit-npc", !PveRules.Protects(1, 9, cache, 0), "player 1 may damage NPC 9");
        Check("pve-unowned-fair-game", !PveRules.Protects(1, 0, cache, 0) && !PveRules.Protects(0, 1, cache, 0));

        // L9-01: a Nobody-owned weapon (armor ram, Nobody warheads or grinders) is not
        // fair game against players; unowned targets still are, and so are NPCs.
        var unowned = new long[] { PveRules.UnownedWeapon };
        Check("pve-l9-unowned-weapon-vs-player", PveRules.ProtectsAny(unowned, new long[] { 2 }, cache, 0));
        Check("pve-l9-unowned-weapon-vs-npc", !PveRules.ProtectsAny(unowned, new long[] { 9 }, cache, 0));
        Check("pve-l9-unowned-weapon-vs-nothing", !PveRules.ProtectsAny(unowned, new long[0], cache, 0));
        Check("pve-l9-no-attacker-vanilla", !PveRules.ProtectsAny(new long[0], new long[] { 2 }, cache, 0), "voxels and meteors resolve to no attacker");
        // L9-01: welding more lights than the victim onto the victim's grid made the
        // attacker BigOwners[0]. Every big owner now counts, and a functional block
        // counts its own owner.
        Check("pve-l9-co-owner-armor", PveRules.ProtectsAny(new long[] { 1 }, new long[] { 1 }, cache, 0) == false
            && PveRules.ProtectsAny(new long[] { 1 }, new long[] { 2 }, cache, 0), "the victim's own block is protected from the co-owner");
        Check("pve-l9-own-stays-vanilla", !PveRules.ProtectsAny(new long[] { 1 }, new long[] { 2, 1 }, cache, 0), "a grid the attacker shares is its own");
        Check("pve-l9-same-faction-vanilla", !PveRules.ProtectsAny(new long[] { 2 }, new long[] { 3 }, cache, 0));
        Check("pve-l9-any-victim", PveRules.ProtectsAny(new long[] { 1 }, new long[] { 9, 2 }, cache, 0));

        // The cache: one world lookup per identity, cleared on invalidation and by age.
        var lookups = facts.Lookups;
        PveRules.Protects(1, 2, cache, 10);
        Check("pve-cache-hit", facts.Lookups == lookups && cache.Count == 4);
        facts.Factions[1] = 77;
        Check("pve-cache-stale-until-invalidated", PveRules.Protects(1, 2, cache, 20));
        cache.Invalidate();
        Check("pve-cache-invalidated", !PveRules.Protects(1, 2, cache, 30) && facts.Lookups > lookups);
        facts.Factions.Remove(1);
        Check("pve-cache-ages-out", !PveRules.Protects(1, 2, cache, 40) && PveRules.Protects(1, 2, cache, 41 + PveIdentityCache.MaxAgeMs));
        Check("pve-cache-misses-counted", cache.TakeMisses() > 0 && cache.TakeMisses() == 0);

        // Untouched damage types (no player is the cause).
        Check("pve-untouched-types", PveRules.UntouchedType("LowPressure") && PveRules.UntouchedType("Suicide") && !PveRules.UntouchedType("Bullet")
            && !PveRules.UntouchedType("Grind") && !PveRules.UntouchedType("Deformation") && !PveRules.UntouchedType(null));

        // Stats.
        var stats = new PveStats();
        stats.Add(Stopwatch.Frequency / 1000000, true, true);
        stats.Add(Stopwatch.Frequency / 100000, false, false);
        stats.AddTurret(true);
        var snapshot = string.Join(",", stats.Snapshot(true));
        Check("pve-stats", snapshot.StartsWith("hits,2,resolved,1,blocked,1,", StringComparison.Ordinal) && snapshot.Contains("turretChecks,1,turretRefused,1")
            && stats.Hits == 0, snapshot);

        // A cost estimate for the rule itself: 200k decisions on a warm cache.
        var watch = Stopwatch.StartNew();
        var blocked = 0;
        for (var i = 0; i < 200000; i++)
        {
            if (PveRules.Protects(1 + (i % 3), 1 + ((i + 1) % 3), cache, 50 + PveIdentityCache.MaxAgeMs) && zones.Where(100, i % 60, 0) != null)
            {
                blocked++;
            }
        }

        watch.Stop();
        var nsPerDecision = watch.Elapsed.TotalMilliseconds * 1e6 / 200000;
        Check("pve-rule-cost", nsPerDecision < 5000, nsPerDecision.ToString("0") + " ns per decision, " + blocked + " blocked");
    }
}
