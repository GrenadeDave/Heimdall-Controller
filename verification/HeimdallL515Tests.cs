using System.Collections.Generic;
using Heimdall.Native.Commands;
using Heimdall.Native.Destination;

/// <summary>
/// Offline proof for L5-15 (the L9-01 follow-ups in Commands): PvE "who built it"
/// (#9), per-author chat limits (#10), and the cooldown started on accept (#15).
/// </summary>
internal static partial class CommandsTests
{
    private static void L515Checks()
    {
        // Identities: 1 Ada, 2 Bo, 4 Dee are players in no shared faction; 3 Cy shares
        // Bo's faction (77); 9 is an NPC.
        var facts = new FakePveFacts();
        facts.Players.Add(1);
        facts.Players.Add(2);
        facts.Players.Add(3);
        facts.Players.Add(4);
        facts.Factions[2] = 77;
        facts.Factions[3] = 77;
        var cache = new PveIdentityCache(facts);
        const long Ada = 1, Bo = 2, Cy = 3, Dee = 4, Npc = 9;

        // ---- #9b: the target. Ada welds more blocks than Bo owns onto Bo's grid. ----
        // Bo's armor, built by Bo who still owns a block there: Bo's, not Ada's.
        var outnumbered = PveRules.UnownedBlockIdentities(Bo, new[] { Bo, Ada }, new[] { Ada });
        Check("l515-outnumbered-armor-is-the-builders", outnumbered.Count == 1 && outnumbered[0] == Bo, string.Join(",", L515Strings(outnumbered)));
        Check("l515-outnumbered-armor-protected", PveRules.ProtectsAny(new[] { Ada }, outnumbered, cache, 0));
        // Before L5-15 armor took every big owner: Ada alone, so it was Ada's own.
        Check("l515-before-it-was-the-attackers-own", !PveRules.ProtectsAny(new[] { Ada }, new[] { Ada }, cache, 0));
        // A tie (L9-01 treated a shared grid as the attacker's own): the builder's armor is protected too.
        Check("l515-tie-armor-protected", PveRules.ProtectsAny(new[] { Ada }, PveRules.UnownedBlockIdentities(Bo, new[] { Bo, Ada }, new[] { Bo, Ada }), cache, 0));
        // Ada's own armor on that grid stays Ada's own.
        Check("l515-own-armor-vanilla", !PveRules.ProtectsAny(new[] { Ada }, PveRules.UnownedBlockIdentities(Ada, new[] { Bo, Ada }, new[] { Ada }), cache, 0));
        // Shared build: Dee welded armor on Bo's ship and owns nothing there; Bo may grind it, Ada may not.
        var shared = PveRules.UnownedBlockIdentities(Dee, new[] { Bo }, new[] { Bo });
        Check("l515-shared-build-is-the-owners", shared.Count == 1 && shared[0] == Bo && !PveRules.ProtectsAny(new[] { Bo }, shared, cache, 0)
            && PveRules.ProtectsAny(new[] { Ada }, shared, cache, 0));
        // A gifted ship (Dee built it, gave every block to Bo): Bo's.
        Check("l515-gifted-armor-is-the-receivers", !PveRules.ProtectsAny(new[] { Bo }, PveRules.UnownedBlockIdentities(Dee, new[] { Bo }, new[] { Bo }), cache, 0));
        // No builder recorded: the big owners, as before.
        var unknown = PveRules.UnownedBlockIdentities(0, new[] { Bo, Ada }, new[] { Bo, Ada });
        Check("l515-no-builder-is-big-owners", unknown.Count == 2 && unknown.Contains(Bo) && unknown.Contains(Ada));
        Check("l515-unowned-grid-unowned", PveRules.UnownedBlockIdentities(Dee, new long[0], new long[0]).Count == 0, "an armor-only grid stays fair game");

        // ---- #9a: the weapon. Ada builds a warhead or ram and hands its ownership to Bo. ----
        var handed = PveRules.WeaponIdentities(Bo, new[] { Ada }, new[] { Bo });
        Check("l515-handed-weapon-is-the-builders", handed.Count == 1 && handed[0] == Ada, string.Join(",", L515Strings(handed)));
        Check("l515-handed-weapon-protected", PveRules.ProtectsAny(handed, new[] { Bo }, cache, 0));
        // Before L5-15 it was Bo's own.
        Check("l515-before-it-was-the-victims-own", !PveRules.ProtectsAny(new[] { Bo }, new[] { Bo }, cache, 0));
        // A real gift moves the builder too (vanilla's accepted grid transfer): Bo's own, vanilla.
        Check("l515-real-gift-is-own", !PveRules.ProtectsAny(PveRules.WeaponIdentities(Bo, new[] { Bo }, new[] { Bo }), new[] { Bo }, cache, 0));
        // Built by Bo's faction-mate and handed to Bo: same faction, vanilla.
        Check("l515-faction-gift-vanilla", !PveRules.ProtectsAny(PveRules.WeaponIdentities(Bo, new[] { Cy }, new[] { Bo }), new[] { Bo }, cache, 0));
        // Built by an NPC and handed over: NPCs may damage players.
        Check("l515-npc-built-vanilla", !PveRules.ProtectsAny(PveRules.WeaponIdentities(Bo, new[] { Npc }, new[] { Bo }), new[] { Bo }, cache, 0));
        // A Nobody warhead Ada welded onto Bo's grid (it resolved to the grid owner, Bo).
        Check("l515-planted-nobody-warhead", PveRules.ProtectsAny(PveRules.WeaponIdentities(Bo, new[] { Ada }, new[] { Bo }), new[] { Bo }, cache, 0));
        // Owned by someone who isn't a victim: the owner, as before; the builder doesn't matter.
        var owned = PveRules.WeaponIdentities(Ada, new[] { Bo }, new[] { Bo });
        Check("l515-owner-rule-unchanged", owned.Count == 1 && owned[0] == Ada);
        // A ram built half by Bo, half by Ada, owned by Bo: Ada counts.
        Check("l515-tied-builders", PveRules.WeaponIdentities(Bo, new[] { Ada, Bo }, new[] { Bo })[0] == Ada);
        // No builder recorded: the owner's own.
        Check("l515-no-builder-own", PveRules.WeaponIdentities(Bo, new long[0], new[] { Bo })[0] == Bo && PveRules.WeaponIdentities(Bo, null, new[] { Bo })[0] == Bo);
        // Owned by no one: Bo's own Nobody ram hitting Bo's base is vanilla; Ada's is blocked (L9-01).
        Check("l515-nobody-built-by-victim-vanilla", !PveRules.ProtectsAny(PveRules.WeaponIdentities(0, new[] { Bo }, new[] { Bo }), new[] { Bo }, cache, 0));
        // L9-03: a tie isn't enough; Bo must be the Nobody weapon's sole main builder.
        var tied = PveRules.WeaponIdentities(0, new[] { Bo, Dee }, new[] { Bo });
        Check("l515b-nobody-tied-builder-blocked", tied.Count == 1 && tied[0] == PveRules.UnownedWeapon && PveRules.ProtectsAny(tied, new[] { Bo }, cache, 0));
        var nobody = PveRules.WeaponIdentities(0, new[] { Ada }, new[] { Bo });
        Check("l515-nobody-built-by-other-blocked", nobody.Count == 1 && nobody[0] == PveRules.UnownedWeapon && PveRules.ProtectsAny(nobody, new[] { Bo }, cache, 0));

        // Main builders: most blocks; ties all count; no builder ignored.
        Check("l515-main-builders", L515Same(PveRules.MainBuilders(new long[] { 1, 1, 2, 0, 0, 0 }), new long[] { 1 })
            && L515Same(PveRules.MainBuilders(new long[] { 2, 1, 1, 2 }), new long[] { 1, 2 }) && PveRules.MainBuilders(new long[] { 0, 0 }).Length == 0);
        var builders = new PveBuilderCache();
        var counted = 0;
        System.Func<long[]> count = () => { counted++; return new long[] { 7 }; };
        builders.Get(5, 1000, count);
        builders.Get(5, 1000 + PveBuilderCache.MaxAgeMs - 1, count);
        Check("l515-builder-cache-counts-once", counted == 1 && builders.Computed == 1);
        builders.Get(5, 1000 + PveBuilderCache.MaxAgeMs, count);
        Check("l515-builder-cache-ages-out", counted == 2);
        for (var i = 0; i < PveBuilderCache.MaxEntries + 5; i++)
        {
            builders.Get(100 + i, 2000, count);
        }

        Check("l515-builder-cache-bounded", builders.Get(100 + PveBuilderCache.MaxEntries + 4, 2000, () => null)[0] == 7);
        // L9-03: at the bound only the oldest entry goes, not the whole cache.
        var lru = new PveBuilderCache();
        for (var i = 0; i < PveBuilderCache.MaxEntries; i++)
        {
            lru.Get(i, 1000 + i, count);
        }

        var before = lru.Computed;
        lru.Get(99999, 5000, count);
        var stillCached = lru.Get(1, 5001, () => { throw new System.InvalidOperationException("recounted"); });
        var oldestGone = lru.Computed;
        lru.Get(0, 5002, count);
        Check("l515b-cache-evicts-oldest", lru.Count == PveBuilderCache.MaxEntries && stillCached[0] == 7 && lru.Computed == oldestGone + 1 && oldestGone == before + 1,
            lru.Count + " " + before + " " + oldestGone + " " + lru.Computed);

        // ---- L9-03 #2: in PvE, no building onto another player's grid ----
        Check("l515b-build-on-other-player-refused", PveRules.BuildRefused(Ada, new[] { Bo }, cache, 0));
        Check("l515b-build-faction-mate-allowed", !PveRules.BuildRefused(Cy, new[] { Bo }, cache, 0));
        Check("l515b-build-own-allowed", !PveRules.BuildRefused(Bo, new[] { Bo }, cache, 0) && !PveRules.BuildRefused(Ada, new[] { Bo, Ada }, cache, 0));
        Check("l515b-build-npc-and-unowned-allowed", !PveRules.BuildRefused(Ada, new[] { Npc }, cache, 0) && !PveRules.BuildRefused(Ada, new long[0], cache, 0)
            && !PveRules.BuildRefused(Ada, null, cache, 0));
        Check("l515b-build-player-among-owners-refused", PveRules.BuildRefused(Ada, new[] { Npc, Bo }, cache, 0) && PveRules.BuildRefused(Dee, new[] { Bo, Ada }, cache, 0));
        Check("l515b-build-unknown-requester-refused", PveRules.BuildRefused(0, new[] { Bo }, cache, 0));
        // L5-15c: merges (a placed static block Keen merges into a base; merge blocks).
        Check("l515c-merge-other-player-refused", PveMerge.Refused(new[] { Ada }, new[] { Bo }, cache, 0) && PveMerge.Refused(new[] { Bo }, new[] { Ada }, cache, 0));
        Check("l515c-merge-own-and-faction-allowed", !PveMerge.Refused(new[] { Ada }, new[] { Ada }, cache, 0) && !PveMerge.Refused(new[] { Cy }, new[] { Bo }, cache, 0));
        Check("l515c-merge-npc-and-unowned-allowed", !PveMerge.Refused(new[] { Ada }, new[] { Npc }, cache, 0) && !PveMerge.Refused(new[] { Ada }, new long[0], cache, 0)
            && !PveMerge.Refused(new long[0], new[] { Bo }, cache, 0) && !PveMerge.Refused(null, new[] { Bo }, cache, 0));
        Check("l515c-merge-mixed-sides", PveMerge.Refused(new[] { Ada, Npc }, new[] { Bo }, cache, 0) && PveMerge.Refused(new[] { Ada, Dee }, new[] { Bo }, cache, 0));
        // L9-04: Ada kept one block on a ship she gave Bo by ownership; all owners count, so it's refused.
        Check("l516-merge-mixed-ownership-refused", PveMerge.Refused(new[] { Bo }, new[] { Bo, Ada }, cache, 0) && PveMerge.Refused(new[] { Bo, Ada }, new[] { Bo }, cache, 0));
        // A ship co-owned with a faction-mate still merges.
        Check("l516-merge-faction-mate-owners-allowed", !PveMerge.Refused(new[] { Bo }, new[] { Bo, Cy }, cache, 0));
        var notices = new NoticeLimiter();
        int held;
        var first = notices.Due(7, 1000, out held);
        var second = notices.Due(7, 1000 + NoticeLimiter.WindowMs - 1, out held);
        var third = notices.Due(7, 1000 + NoticeLimiter.WindowMs + 5, out held);
        Check("l515b-build-notice-once-per-10s", first && !second && third && held == 1 && notices.Due(8, 1001, out held));

        // ---- #15: the cooldown starts when the command is accepted ----
        var cooldowns = new Cooldowns();
        var save = CommandCatalog.Find("save");
        var help = CommandCatalog.Find("help");
        long firstStart, secondStart;
        Check("l515-cooldown-first-accepted", cooldowns.TryStart("76561198000000001", save, 1000, out firstStart) == 0 && firstStart == 31000);
        // A second quick !save, before the Controller has answered the first: refused.
        Check("l515-cooldown-quick-repeat-refused", cooldowns.TryStart("76561198000000001", save, 1200, out secondStart) == 30 && secondStart == 0);
        Check("l515-cooldown-other-actor-free", cooldowns.TryStart("76561198000000002", save, 1200, out secondStart) == 0);
        // The first was denied: the cooldown is given back.
        cooldowns.Release("76561198000000001", save, firstStart);
        Check("l515-cooldown-released-when-not-run", cooldowns.Remaining("76561198000000001", save, 1300) == 0);
        // A release of an older start never clears a newer one.
        long newer;
        cooldowns.TryStart("76561198000000001", save, 1400, out newer);
        cooldowns.Release("76561198000000001", save, firstStart);
        Check("l515-cooldown-stale-release-ignored", cooldowns.Remaining("76561198000000001", save, 1500) == 30);
        Check("l515-cooldown-none-for-help", cooldowns.TryStart("console", help, 1000, out firstStart) == 0 && firstStart == 0
            && cooldowns.TryStart("console", help, 1001, out firstStart) == 0);

        // ---- #10: one author can't crowd the shared inbox ----
        var gate = new ChatRateGate();
        const ulong Flooder = 76561198000000066, Other = 76561198000000067;
        var admitted = 0;
        string why = null;
        for (var i = 0; i < 10; i++)
        {
            var refused = gate.Admit(Flooder, 5000);
            if (refused == null)
            {
                admitted++;
            }
            else
            {
                why = refused;
            }
        }

        Check("l515-gate-queued-cap", admitted == ChatRateGate.MaxQueuedPerAuthor && why == "queued", admitted + " " + why);
        Check("l515-gate-others-unaffected", gate.Admit(Other, 5000) == null);
        int dropped;
        Check("l515-gate-notice-once", gate.TakeNotice(Flooder, 5000, out dropped) && dropped == 6 && !gate.TakeNotice(Flooder, 5001, out dropped));
        // Drained by the tick: the queue frees, the bucket still limits the rate.
        for (var i = 0; i < ChatRateGate.MaxQueuedPerAuthor; i++)
        {
            gate.Done(Flooder);
        }

        var more = 0;
        for (var i = 0; i < 10; i++)
        {
            if (gate.Admit(Flooder, 5000) == null)
            {
                more++;
                gate.Done(Flooder);
            }
            else
            {
                why = gate.Admit(Flooder, 5000);
            }
        }

        Check("l515-gate-burst", more == ChatRateGate.Burst - ChatRateGate.MaxQueuedPerAuthor && why == "rate", more + " " + why);
        Check("l515-gate-refills", gate.Admit(Flooder, 5000 + ChatRateGate.RefillMs) == null && gate.Admit(Flooder, 5000 + ChatRateGate.RefillMs) == "rate");
        Check("l515-gate-notice-after-window", gate.TakeNotice(Flooder, 5000 + ChatRateGate.NoticeMs, out dropped) && dropped > 0);
        // A person typing (one command every 2 s, each answered) is never refused.
        var typist = new ChatRateGate();
        var typed = true;
        for (var i = 0; i < 200; i++)
        {
            typed &= typist.Admit(Other, 10000 + i * 2000L) == null;
            typist.Done(Other);
        }

        Check("l515-gate-typing-never-refused", typed);
        // A quick burst of 8 commands, each drained before the next, is still fine.
        var burst = new ChatRateGate();
        var burstOk = true;
        for (var i = 0; i < ChatRateGate.Burst; i++)
        {
            burstOk &= burst.Admit(Other, 1000 + i) == null;
            burst.Done(Other);
        }

        Check("l515-gate-burst-of-eight", burstOk);
        var many = new ChatRateGate();
        for (var i = 0; i < ChatRateGate.MaxAuthors + 10; i++)
        {
            many.Admit((ulong)i + 1, 0);
            many.Done((ulong)i + 1);
        }

        Check("l515-gate-bounded", many.Authors <= ChatRateGate.MaxAuthors, many.Authors.ToString());

        // ---- L9-02 #4: kit markers stay bounded on a long-lived world ----
        // 90 days of one world that never restarts: 1 200 claims a day (50 an hour), pruned
        // every hour as the plugin does. Other variables are never touched.
        const long Hour = 3600000L, Day = 24 * Hour;
        var world = new Dictionary<string, object>();
        world["other.mod.setting"] = "1";
        world[KitClaimer.MarkerPrefix + "notatime"] = "x";
        var start = 1800000000000L;
        var peak = 0;
        var youngLost = false;
        var claimNo = 0;
        for (var hour = 0L; hour < 90 * 24; hour++)
        {
            var now = start + hour * Hour;
            for (var i = 0; i < 50; i++)
            {
                world[KitClaimer.MarkerPrefix + (claimNo++).ToString("x32")] = (now + i * 60000L).ToString();
            }

            var pruneAt = now + Hour - 1;
            foreach (var key in KitClaimer.MarkersToPrune(world, pruneAt, KitClaimer.MarkerMaxAgeMs, KitClaimer.MaxMarkers))
            {
                youngLost |= pruneAt - long.Parse((string)world[key]) < KitClaimer.MarkerMinKeepMs;
                world.Remove(key);
            }

            peak = System.Math.Max(peak, world.Count);
        }

        Check("l515-markers-bounded-over-90-days", claimNo == 108000 && peak <= KitClaimer.MaxMarkers + 2, claimNo + " claims, peak " + peak);
        Check("l515-markers-never-drop-young", !youngLost);
        Check("l515-markers-leave-others", world.ContainsKey("other.mod.setting") && world.ContainsKey(KitClaimer.MarkerPrefix + "notatime"));
        // Before L5-15 only the 7-day age bound applied, and only at load: on this world that
        // is every claim (108 000) without a restart, and 8 400 with a daily restart.
        var ageOnly = new Dictionary<string, object>();
        for (var i = 0; i < 7 * 1200; i++)
        {
            ageOnly[KitClaimer.MarkerPrefix + i.ToString("x32")] = (start + i * 72000L).ToString();
        }

        Check("l515-markers-count-bound-applies", KitClaimer.MarkersToPrune(ageOnly, start + 7 * Day, KitClaimer.MarkerMaxAgeMs, KitClaimer.MaxMarkers).Count == 8400 - KitClaimer.MaxMarkers);
        Check("l515-markers-age-bound", KitClaimer.MarkersToPrune(ageOnly, start + 8 * Day, KitClaimer.MarkerMaxAgeMs, int.MaxValue).Count == 1200
            && KitClaimer.MarkersToPrune(ageOnly, start + 15 * Day, KitClaimer.MarkerMaxAgeMs, int.MaxValue).Count == 8400);
        // A burst inside one hour: the count bound waits rather than drop a claim that may be unsettled.
        var burst2 = new Dictionary<string, object>();
        for (var i = 0; i < KitClaimer.MaxMarkers + 500; i++)
        {
            burst2[KitClaimer.MarkerPrefix + i.ToString("x32")] = (start + i).ToString();
        }

        Check("l515-markers-burst-kept-for-72h", KitClaimer.MarkersToPrune(burst2, start + 30 * 60000L, KitClaimer.MarkerMaxAgeMs, KitClaimer.MaxMarkers).Count == 0
            && KitClaimer.MarkersToPrune(burst2, start + 71 * Hour, KitClaimer.MarkerMaxAgeMs, KitClaimer.MaxMarkers).Count == 0
            && KitClaimer.MarkersToPrune(burst2, start + 72 * Hour + KitClaimer.MaxMarkers + 500, KitClaimer.MarkerMaxAgeMs, KitClaimer.MaxMarkers).Count == 500);

        // ---- L9-03 HIGH: the count cap never removes a marker the Controller can still reconcile ----
        Check("l515b-min-keep-covers-the-reconcile-window", KitClaimer.MarkerMinKeepMs >= 72 * Hour && KitClaimer.MarkerMinKeepMs > 48 * Hour);
        // 6 000 markers over 48 h: none is pruned, and the overflow above the cap is reported.
        var recent = new Dictionary<string, object>();
        for (var i = 0; i < 6000; i++)
        {
            recent[KitClaimer.MarkerPrefix + i.ToString("x32")] = (start + i * (48 * Hour / 6000)).ToString();
        }

        int overCap;
        var prunedRecent = KitClaimer.MarkersToPrune(recent, start + 48 * Hour, KitClaimer.MarkerMaxAgeMs, KitClaimer.MaxMarkers, out overCap);
        Check("l515b-nothing-under-72h-pruned", prunedRecent.Count == 0 && overCap == 6000 - KitClaimer.MaxMarkers, prunedRecent.Count + " pruned, over cap " + overCap);
        // L9's repro: 3 000 claims a day for 10 days, pruned hourly; then a restart. Every
        // delivered claim the Controller still lists (the last 48 h) must find its marker:
        // none may reconcile to rolled-back.
        var busy = new Dictionary<string, object>();
        var delivered = new List<KeyValuePair<string, long>>();
        var maxOver = 0;
        var n = 0;
        for (var hour = 0L; hour < 10 * 24; hour++)
        {
            var now = start + hour * Hour;
            for (var i = 0; i < 125; i++)
            {
                var claim = (n++).ToString("x32");
                var at = now + i * 28800L;
                busy[KitClaimer.MarkerPrefix + claim] = at.ToString();
                delivered.Add(new KeyValuePair<string, long>(claim, at));
            }

            int over;
            foreach (var key in KitClaimer.MarkersToPrune(busy, now + Hour - 1, KitClaimer.MarkerMaxAgeMs, KitClaimer.MaxMarkers, out over))
            {
                busy.Remove(key);
            }

            maxOver = System.Math.Max(maxOver, over);
        }

        var restartAt = start + 10 * 24 * Hour;
        var rolledBack = 0;
        var listed = 0;
        foreach (var claim in delivered)
        {
            if (claim.Value < restartAt - 48 * Hour)
            {
                continue;
            }

            listed++;
            var answer = KitClaimer.Reconcile("delivered", busy.ContainsKey(KitClaimer.MarkerPrefix + claim.Key));
            if (answer != null && answer.State == "rolled-back")
            {
                rolledBack++;
            }
        }

        Check("l515b-busy-restart-rolls-back-nothing", n == 30000 && listed == 6000 && rolledBack == 0,
            n + " claims, " + listed + " listed after the restart, " + rolledBack + " rolled back, at most " + maxOver + " over the cap");
        Check("l515b-busy-count-bounded-by-72h", busy.Count <= 3 * 3000 + 125 && maxOver > 0, busy.Count + " kept, over cap up to " + maxOver);
    }

    /// <summary>L5-16 (L9-05): an OFFLINE-mode world is reported to the Controller, once, through the outbox if needed.</summary>
    private static void NodeWarningChecks(string scratch)
    {
        var bodies = new List<string>();
        var up = false;
        var transport = new Scripted();
        transport.Answer = (method, url, body) =>
        {
            if (url.EndsWith("/v1/commands/node-warning"))
            {
                bodies.Add(body);
                return up
                    ? new BridgeResponse { Status = 200, Body = "{\"recorded\":true,\"replayed\":false}" }
                    : new BridgeResponse { Status = 0, Body = null };
            }

            return new BridgeResponse { Status = 404, Body = "{\"error\":\"not-scripted\"}" };
        };
        var report = System.IO.Path.Combine(scratch, "node-warning.ndjson");
        var outbox = System.IO.Path.Combine(scratch, "node-warning-outbox.json");
        System.IO.File.Delete(report);
        System.IO.File.Delete(outbox);
        var worker = new CommandWorker(Credential("http://127.0.0.1:27453"), transport, report);
        worker.Outbox = new Outbox(outbox);
        worker.WarnController(CommandWorker.WorldOfflineMode, "onlineMode=OFFLINE world=lab");
        worker.Step(100000);
        Check("l516-offline-warning-posted", bodies.Count == 3 && bodies[0].Contains("\"code\":\"world-offline-mode\"") && bodies[0].Contains("onlineMode=OFFLINE"),
            string.Join(" | ", bodies.ToArray()));
        Check("l516-offline-warning-kept-when-unreachable", worker.Outbox.Find("warning:" + CommandWorker.WorldOfflineMode) != null);
        up = true;
        worker.Step(100000 + CommandWorker.OutboxRetryMilliseconds + 1000);
        Check("l516-offline-warning-sent-later", worker.Outbox.Count == 0 && bodies.Count == 4 && bodies[3] == bodies[0]);
        worker.Step(200000 + CommandWorker.OutboxRetryMilliseconds);
        Check("l516-offline-warning-once", bodies.Count == 4);
        worker.Dispose();
        var lines = System.IO.File.ReadAllText(report);
        Check("l516-offline-warning-in-node-log", lines.Contains("\"event\":\"node-warning\"") && lines.Contains("world-offline-mode"));
    }

    private static string[] L515Strings(IList<long> ids)
    {
        var parts = new string[ids.Count];
        for (var i = 0; i < ids.Count; i++)
        {
            parts[i] = ids[i].ToString();
        }

        return parts;
    }

    private static bool L515Same(long[] a, long[] b)
    {
        if (a.Length != b.Length)
        {
            return false;
        }

        for (var i = 0; i < a.Length; i++)
        {
            if (a[i] != b[i])
            {
                return false;
            }
        }

        return true;
    }
}
