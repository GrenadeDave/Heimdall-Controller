using System;
using System.Collections.Generic;
using Heimdall.Native.Backup;

/// <summary>Offline proof for the backup retention planner (L2 slice D).</summary>
internal static class RetentionTests
{
    private static int _failures;
    private static int _checks;
    private const long Hour = 3600000;
    private const long T0 = 1760000000000;

    private static void Check(string name, bool condition, string detail)
    {
        _checks++;
        if (!condition) _failures++;
        Console.WriteLine((condition ? "pass " : "fail ") + name + (string.IsNullOrEmpty(detail) ? string.Empty : " detail=" + detail));
    }

    private static RetentionArchive A(string id, string subject, long slot, bool verified)
    {
        return new RetentionArchive { ArchiveId = id, SubjectId = subject, ScheduleId = "red", SlotUnixMs = slot, Verified = verified };
    }

    private static string Deleted(List<RetentionDecision> plan)
    {
        var ids = new List<string>();
        foreach (RetentionDecision d in plan) if (d.Delete) ids.Add(d.ArchiveId);
        ids.Sort(StringComparer.Ordinal);
        return string.Join(",", ids.ToArray());
    }

    private static string ReasonOf(List<RetentionDecision> plan, string id)
    {
        foreach (RetentionDecision d in plan) if (d.ArchiveId == id) return d.Reason;
        return null;
    }

    private static WholeServerArchive W(string id, string subject, long created, long bytes)
    {
        return new WholeServerArchive { ArchiveId = id, SubjectId = subject, CreatedUnixMs = created, Verified = true, Bytes = bytes };
    }

    private static WholeServerArchive G(WholeServerArchive archive, params long[] grids)
    {
        archive.GridIds = new List<long>(grids);
        return archive;
    }

    private static string Deleted(WholeServerPlan plan)
    {
        return Deleted(plan.Decisions);
    }

    /// <summary>L2-25: whole-server retention (BACKUP-SCHEDULES.md section 5).</summary>
    private static void WholeServerChecks()
    {
        const long Day = RetentionPlanner.DayMs;
        // Five runs of one grid, a day apart; keep 3, no age limit, no cap.
        var five = new List<WholeServerArchive>();
        for (int i = 1; i <= 5; i++) five.Add(W("a" + i, "g-1", T0 + i * Day, 100));
        WholeServerPlan plan = RetentionPlanner.PlanWholeServer(five, 3, 0, 0, 500, T0 + 6 * Day);
        Check("ws-keep-count", Deleted(plan) == "a1,a2" && plan.Pruned == 2 && !plan.CapBlocked && plan.VaultBytesAfter == 300, Deleted(plan));
        Check("ws-keep-count-reason", ReasonOf(plan.Decisions, "a1") == "beyond-keep-count" && ReasonOf(plan.Decisions, "a5") == "newest-verified", ReasonOf(plan.Decisions, "a1"));

        // keepDays 2: older than 2 days goes, but never the newest verified.
        plan = RetentionPlanner.PlanWholeServer(five, 100, 2, 0, 500, T0 + 6 * Day);
        Check("ws-keep-days", Deleted(plan) == "a1,a2,a3" && ReasonOf(plan.Decisions, "a3") == "older-than-keep-days", Deleted(plan));
        plan = RetentionPlanner.PlanWholeServer(five, 100, 2, 0, 500, T0 + 60 * Day);
        Check("ws-keep-days-keeps-newest", Deleted(plan) == "a1,a2,a3,a4", Deleted(plan));
        plan = RetentionPlanner.PlanWholeServer(five, 100, 0, 0, 500, T0 + 600 * Day);
        Check("ws-keep-days-zero-is-no-limit", Deleted(plan) == string.Empty, Deleted(plan));

        // Protected: unverified (no rank), a restore journal, a departed grid.
        var guarded = new List<WholeServerArchive>(five);
        guarded[0] = W("a1", "g-1", T0 + 1 * Day, 100);
        guarded[0].HasRestoreJournal = true;
        guarded[1] = W("a2", "g-1", T0 + 2 * Day, 100);
        guarded[1].Departed = true;
        guarded[4] = W("a5", "g-1", T0 + 5 * Day, 100);
        guarded[4].Verified = false;
        plan = RetentionPlanner.PlanWholeServer(guarded, 1, 0, 0, 500, T0 + 6 * Day);
        Check("ws-protected", Deleted(plan) == "a3"
            && ReasonOf(plan.Decisions, "a5") == "unverified-never-deleted"
            && ReasonOf(plan.Decisions, "a4") == "newest-verified"
            && ReasonOf(plan.Decisions, "a1") == "restore-journal"
            && ReasonOf(plan.Decisions, "a2") == "departed-grid", Deleted(plan));

        // Vault cap: 5 x 100 bytes in the vault plus 200 bytes of other archives; cap 450.
        // Keep-count deletes nothing (keep 100); the cap takes the oldest first.
        plan = RetentionPlanner.PlanWholeServer(five, 100, 0, 450, 700, T0 + 6 * Day);
        Check("ws-cap-oldest-first", Deleted(plan) == "a1,a2,a3" && ReasonOf(plan.Decisions, "a1") == "over-vault-cap" && !plan.CapBlocked && plan.VaultBytesAfter == 400, Deleted(plan) + " after=" + plan.VaultBytesAfter);

        // The cap never takes the newest of a grid, nor a protected one: blocked.
        var two = new List<WholeServerArchive> { W("b1", "g-1", T0 + Day, 100), W("b2", "g-1", T0 + 2 * Day, 100), W("c1", "g-2", T0 + Day, 100) };
        two[0].HasRestoreJournal = true;
        plan = RetentionPlanner.PlanWholeServer(two, 100, 0, 50, 300, T0 + 3 * Day);
        Check("ws-cap-blocked", Deleted(plan) == string.Empty && plan.CapBlocked && plan.VaultBytesAfter == 300, Deleted(plan));

        // Count first, then the cap only for what is still over.
        plan = RetentionPlanner.PlanWholeServer(five, 4, 0, 350, 500, T0 + 6 * Day);
        Check("ws-count-then-cap", Deleted(plan) == "a1,a2" && ReasonOf(plan.Decisions, "a1") == "beyond-keep-count" && ReasonOf(plan.Decisions, "a2") == "over-vault-cap" && !plan.CapBlocked, Deleted(plan));

        // Under the cap: nothing extra.
        plan = RetentionPlanner.PlanWholeServer(five, 100, 0, 10000, 500, T0 + 6 * Day);
        Check("ws-under-cap", Deleted(plan) == string.Empty && !plan.CapBlocked, Deleted(plan));

        // Subjects are independent.
        var grids = new List<WholeServerArchive> { W("x1", "g-x", T0, 1), W("x2", "g-x", T0 + Day, 1), W("y1", "g-y", T0, 1) };
        plan = RetentionPlanner.PlanWholeServer(grids, 1, 0, 0, 3, T0 + 2 * Day);
        Check("ws-per-subject", Deleted(plan) == "x1", Deleted(plan));

        // L2-28 (L9-13 #10): docking and undocking make new group subjects, but archives are
        // ranked per grid. Ship 1 and base 2 docked (d1), then undocked (s1, b1), keep 1:
        // the docked archive is no grid's newest any more, so it goes.
        var dock = new List<WholeServerArchive> { G(W("d1", "g-docked", T0, 10), 1, 2), G(W("s1", "g-ship", T0 + Day, 10), 1), G(W("b1", "g-base", T0 + Day, 10), 2) };
        plan = RetentionPlanner.PlanWholeServer(dock, 1, 0, 0, 30, T0 + 2 * Day);
        Check("ws-ranked-per-grid", Deleted(plan) == "d1" && ReasonOf(plan.Decisions, "d1") == "beyond-keep-count", Deleted(plan));
        // Toggling a connector ten times leaves one archive per grid, not ten.
        var toggles = new List<WholeServerArchive>();
        for (int i = 0; i < 10; i++) toggles.Add(i % 2 == 0 ? G(W("t" + i, "g-docked", T0 + i * Day, 10), 1, 2) : G(W("t" + i, "g-ship", T0 + i * Day, 10), 1));
        plan = RetentionPlanner.PlanWholeServer(toggles, 1, 0, 0, 100, T0 + 10 * Day);
        Check("ws-toggling-is-bounded", plan.Pruned == 8 && Deleted(plan) == "t0,t1,t2,t3,t4,t5,t6,t7", Deleted(plan));

        // L9-13 #9: a manifest dated a year ahead doesn't stay newest; this run's archive wins.
        var skew = new List<WholeServerArchive> { G(W("f1", "g-1", T0 + 365 * Day, 10), 1), G(W("n1", "g-1", T0, 10), 1) };
        skew[1].CurrentRun = true;
        plan = RetentionPlanner.PlanWholeServer(skew, 1, 0, 0, 20, T0);
        Check("ws-future-dated-loses", Deleted(plan) == "f1" && ReasonOf(plan.Decisions, "n1") == "newest-verified", Deleted(plan));
        // This run's archives are never deleted by the same pass, even beyond the count.
        var run = new List<WholeServerArchive> { G(W("r1", "g-1", T0, 10), 1), G(W("r2", "g-1", T0, 10), 1) };
        run[0].CurrentRun = true;
        run[1].CurrentRun = true;
        plan = RetentionPlanner.PlanWholeServer(run, 1, 0, 0, 20, T0);
        Check("ws-current-run-kept", Deleted(plan) == string.Empty && ReasonOf(plan.Decisions, "r1") == "current-run", Deleted(plan));

        // L9-13 #13: an archive a queued restore waits for is kept, even over the cap.
        var queued = new List<WholeServerArchive> { G(W("q1", "g-1", T0, 10), 1), G(W("q2", "g-1", T0 + Day, 10), 1) };
        queued[0].Pinned = true;
        plan = RetentionPlanner.PlanWholeServer(queued, 1, 0, 5, 20, T0 + 2 * Day);
        Check("ws-pinned-kept", Deleted(plan) == string.Empty && ReasonOf(plan.Decisions, "q1") == "restore-queued" && plan.CapBlocked, Deleted(plan));

        bool threw = false;
        try { RetentionPlanner.PlanWholeServer(five, 0, 0, 0, 0, T0); } catch (ArgumentException) { threw = true; }
        Check("ws-rejects-keep-count-zero", threw, null);
    }

    private static int Main()
    {
        var live = new HashSet<string> { "g-live" };

        // Count: keep 2 of 4 for a live subject, delete the two oldest.
        var four = new List<RetentionArchive> { A("a1", "g-live", T0, true), A("a2", "g-live", T0 + Hour, true), A("a3", "g-live", T0 + 2 * Hour, true), A("a4", "g-live", T0 + 3 * Hour, true) };
        List<RetentionDecision> plan = RetentionPlanner.Plan(four, "red", 2, null, T0 + 3 * Hour, live);
        Check("count-deletes-oldest", Deleted(plan) == "a1,a2", Deleted(plan));
        Check("count-keeps-newest", ReasonOf(plan, "a4") == "newest-verified", ReasonOf(plan, "a4"));

        // Age: older than 90 minutes goes, but never the newest.
        plan = RetentionPlanner.Plan(four, "red", null, 90 * 60000, T0 + 3 * Hour, live);
        Check("age-deletes-expired", Deleted(plan) == "a1,a2", Deleted(plan));
        plan = RetentionPlanner.Plan(four, "red", null, 1, T0 + 100 * Hour, live);
        Check("age-never-deletes-newest-of-live", Deleted(plan) == "a1,a2,a3", Deleted(plan));

        // A removed grid keeps its last verified archive even when everything expired.
        var removed = new List<RetentionArchive> { A("r1", "g-gone", T0, true), A("r2", "g-gone", T0 + Hour, true), A("r3", "g-gone", T0 + 2 * Hour, false) };
        plan = RetentionPlanner.Plan(removed, "red", 1, 1, T0 + 100 * Hour, live);
        Check("removed-keeps-last-verified", ReasonOf(plan, "r2") == "last-verified-of-removed-grid" && Deleted(plan) == "r1", Deleted(plan));
        Check("unverified-never-deleted", ReasonOf(plan, "r3") == "unverified-never-deleted", ReasonOf(plan, "r3"));

        // An unverified newest does not count as the kept one: the newest *verified* is kept.
        var unverifiedNewest = new List<RetentionArchive> { A("u1", "g-gone", T0, true), A("u2", "g-gone", T0 + Hour, false) };
        plan = RetentionPlanner.Plan(unverifiedNewest, "red", 1, 1, T0 + 100 * Hour, live);
        Check("newest-verified-not-newest-overall", Deleted(plan) == string.Empty && ReasonOf(plan, "u1") == "last-verified-of-removed-grid", Deleted(plan));

        // In-flight restore protects an otherwise expired archive.
        var inflight = new List<RetentionArchive> { A("f1", "g-live", T0, true), A("f2", "g-live", T0 + Hour, true) };
        inflight[0].InFlight = true;
        plan = RetentionPlanner.Plan(inflight, "red", 1, null, T0 + Hour, live);
        Check("in-flight-protected", Deleted(plan) == string.Empty && ReasonOf(plan, "f1") == "restore-in-flight", Deleted(plan));

        // Other schedules and manual archives are never touched.
        var mixed = new List<RetentionArchive> { A("m1", "g-live", T0, true), A("m2", "g-live", T0 + Hour, true), A("m3", "g-live", T0 + 2 * Hour, true) };
        mixed[0].ScheduleId = "other";
        mixed[1].ScheduleId = null;
        plan = RetentionPlanner.Plan(mixed, "red", 1, null, T0 + 2 * Hour, live);
        Check("scope-own-schedule-only", plan.Count == 1 && Deleted(plan) == string.Empty, plan.Count.ToString());

        // Subjects are independent.
        var two = new List<RetentionArchive> { A("x1", "g-live", T0, true), A("x2", "g-live", T0 + Hour, true), A("y1", "g-gone", T0, true), A("y2", "g-gone", T0 + Hour, true) };
        plan = RetentionPlanner.Plan(two, "red", 1, null, T0 + Hour, live);
        Check("per-subject", Deleted(plan) == "x1,y1", Deleted(plan));

        // No limits: keep everything.
        plan = RetentionPlanner.Plan(four, "red", null, null, T0 + 1000 * Hour, live);
        Check("no-limits-keeps-all", Deleted(plan) == string.Empty, Deleted(plan));

        bool threw = false;
        try { RetentionPlanner.Plan(four, "red", 0, null, T0, live); } catch (ArgumentException) { threw = true; }
        Check("rejects-keep-count-zero", threw, null);

        WholeServerChecks();

        Console.WriteLine("retention-tests checks=" + _checks + " failures=" + _failures);
        return _failures == 0 ? 0 : 1;
    }
}
