using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using Heimdall.Native.Backup;

// Offline proof for the L5-07 HIGH fix (L2-10): players cannot duplicate grids with
// repeated "!backup restore". Compiles the real RestoreGuard.cs and Vault.cs (C# 5,
// no engine) against a simulated world: a set of live entity ids. Spawn() models the
// part of BackupRunner.Restore that follows the guard (original-exists, journal,
// cooldown record, spawn), so every decision under test is the guard's own code.
internal static class BackupRestoreGuardTests
{
    private static readonly List<string> Lines = new List<string>();
    private static int _failed;
    private static string _root;
    private static readonly HashSet<long> World = new HashSet<long>();
    private static readonly Dictionary<string, List<long>> Splits = new Dictionary<string, List<long>>();
    private static long _nextId = 9000;
    private static long _now = 1800000000000;
    private const int Cooldown = 600;
    private const string Player = "player:76561190000004242";
    private const string Other = "player:76561190000009999";
    private const string Mod = "player:76561190000007777";

    private static void Check(string name, bool ok, string detail)
    {
        Lines.Add((ok ? "ok   " : "FAIL ") + name + (detail == null ? "" : " - " + detail));
        if (!ok) _failed++;
    }

    private static void Archive(string archiveId, long sourceId)
    {
        Vault.WriteAtomic(Vault.ManifestPath(_root, archiveId), new JavaScriptSerializer().Serialize(new Dictionary<string, object>
        {
            { "schema", Vault.ManifestSchema }, { "archiveId", archiveId }, { "verified", true },
            { "members", new object[] { new Dictionary<string, object> { { "sourceEntityId", sourceId.ToString() } } } },
        }));
    }

    private static long Source(string archiveId)
    {
        Dictionary<string, object> manifest = Vault.ReadJson(Vault.ManifestPath(_root, archiveId));
        return Convert.ToInt64(Vault.Str(Vault.List(manifest, "members")[0], "sourceEntityId"));
    }

    /// <summary>One restore attempt: the guard, then the Runner's remaining steps.</summary>
    private static string Restore(string archiveId, string requestId, string requestedBy, string limit, out RestoreGuard.Decision d)
    {
        d = RestoreGuard.Preflight(_root, archiveId, requestId, requestedBy, limit,
            delegate (long id) { return World.Contains(id); },
            delegate (string other) { List<long> p; return Splits.TryGetValue(archiveId + "/" + other, out p) ? p : null; },
            _now, Cooldown, new List<long> { Source(archiveId) });
        if (d.Outcome == "already-restored") return "already-restored";
        if (d.Outcome == "refused") return d.Reason;
        if (World.Contains(Source(archiveId))) return "original-exists";
        long spawned = _nextId++;
        Vault.WriteAtomic(Vault.JournalPath(_root, archiveId, d.RequestId), new JavaScriptSerializer().Serialize(new Dictionary<string, object>
        {
            { "schema", Vault.JournalSchema }, { "archiveId", archiveId }, { "requestId", d.RequestId }, { "state", "verified" },
            { "spawnedEntityIds", new object[] { spawned.ToString() } }, { "requestedBy", requestedBy }, { "playerLimited", d.Limited },
        }));
        if (d.Limited) RestoreGuard.RecordRestore(_root, d.Steam, _now);
        World.Add(spawned);
        return "restored";
    }

    private static string Restore(string archiveId, string requestId, string requestedBy, string limit)
    {
        RestoreGuard.Decision ignored;
        return Restore(archiveId, requestId, requestedBy, limit, out ignored);
    }

    private static string ChatId() { return Guid.NewGuid().ToString("N"); }

    private static List<long> Copies(string archiveId)
    {
        var ids = new List<long>();
        foreach (RestoreGuard.Journal j in RestoreGuard.ReadJournals(_root, archiveId)) ids.AddRange(j.Spawned);
        return ids;
    }

    private static int Main(string[] args)
    {
        _root = Path.Combine(args.Length > 1 ? args[1] : Path.GetTempPath(), "vault-root");
        if (Directory.Exists(_root)) Directory.Delete(_root, true);
        Directory.CreateDirectory(_root);

        // ---- L5-07's exact sequence --------------------------------------------
        // A player owns grid 100; a scheduled backup archives it as s-a; the player
        // grinds the original away and restores the backup with !backup restore.
        Archive("s-a", 100);
        string first = Restore("s-a", ChatId(), Player, "player");
        Check("l5-1-first-restore-spawns", first == "restored" && Copies("s-a").Count == 1, first);
        long copy = Copies("s-a")[0];
        int worldAfterFirst = World.Count;
        // They grind one block off the copy: its structure digest changes, the entity
        // stays. (Before L2-10 copy-exists needed the exact digest, so this passed.)
        string second = Restore("s-a", ChatId(), Player, "player");
        Check("l5-2-repeat-after-grinding-one-block-is-already-restored", second == "already-restored" && World.Count == worldAfterFirst, second + ", world " + World.Count);
        // ... and again, as often as they like: never a second grid.
        int spawnedAfterRepeats = 0;
        for (int i = 0; i < 25; i++) if (Restore("s-a", ChatId(), Player, "player") == "restored") spawnedAfterRepeats++;
        Check("l5-3-twenty-five-more-repeats-spawn-nothing", spawnedAfterRepeats == 0 && World.Count == worldAfterFirst && Copies("s-a").Count == 1, "spawned " + spawnedAfterRepeats);
        // They grind the whole copy away for its materials, then repeat.
        World.Remove(copy);
        string afterGone = Restore("s-a", ChatId(), Player, "player");
        Check("l5-4-repeat-after-grinding-the-copy-away-spawns-nothing", afterGone == "already-restored" && Copies("s-a").Count == 1, afterGone);

        // ---- one request per (player, archive) ------------------------------------
        RestoreGuard.Decision d;
        Restore("s-a", ChatId(), Player, "player", out d);
        string id1 = d.RequestId;
        Restore("s-a", "r-" + ChatId(), Player, null, out d);
        Check("request-id-derives-from-player-and-archive", id1 == d.RequestId && id1 == RestoreGuard.PlayerRequestId("76561190000004242", "s-a"), id1);
        Check("request-id-is-a-safe-vault-id", Vault.IsSafeId(id1) && id1.Length == 34 && id1.StartsWith("p-"), id1);
        Check("request-id-differs-per-player-and-archive",
            RestoreGuard.PlayerRequestId("76561190000004242", "s-b") != id1 && RestoreGuard.PlayerRequestId("76561190000009999", "s-a") != id1, null);

        // ---- lineage copies, every caller -------------------------------------------
        Archive("s-b", 200);
        _now += Cooldown * 1000L + 1;
        Check("player-restores-s-b", Restore("s-b", ChatId(), Player, "player") == "restored", null);
        // An operator job (not a player) with a fresh request while the (changed) copy lives.
        string op = Restore("s-b", "r-" + ChatId(), "operator", null, out d);
        Check("operator-refused-while-a-changed-copy-lives", op == "copy-exists" && d.Fields.ContainsKey("copyEntityIds"), op);
        // An admin's chat restore ("player:..." with limit admin) likewise.
        string admin = Restore("s-b", ChatId(), Other, "admin");
        Check("admin-refused-while-a-changed-copy-lives", admin == "copy-exists", admin);
        // Once the copy is gone, an admin may restore again; the player still may not.
        foreach (long id in Copies("s-b")) World.Remove(id);
        Check("admin-may-restore-after-the-copy-is-gone", Restore("s-b", ChatId(), Other, "admin") == "restored", null);
        foreach (long id in Copies("s-b")) World.Remove(id);
        Check("player-repeat-after-admin-restore-is-already-restored", Restore("s-b", ChatId(), Player, "player") == "already-restored", null);

        // ---- one restore per archive (player-restore-used) ------------------------
        Archive("s-c", 300);
        Check("admin-restores-s-c", Restore("s-c", "r-" + ChatId(), "operator", null) == "restored", null);
        _now += Cooldown * 1000L + 1;
        Check("player-refused-copy-exists-while-admin-copy-lives", Restore("s-c", ChatId(), Player, "player") == "copy-exists", null);
        foreach (long id in Copies("s-c")) World.Remove(id);
        string used = Restore("s-c", ChatId(), Player, "player", out d);
        Check("player-refused-after-another-restore-of-the-archive", used == "player-restore-used" && d.Fields.ContainsKey("usedByRequest"), used);

        // A removed restore (an admin closed its copy) no longer counts as a copy or a use.
        Archive("s-d", 400);
        string removedId = "r-" + ChatId();
        Restore("s-d", removedId, "operator", null);
        long dCopy = Copies("s-d")[0];
        string journal = Vault.JournalPath(_root, "s-d", removedId);
        Dictionary<string, object> j0 = Vault.ReadJson(journal);
        j0["state"] = "removed";
        Vault.WriteAtomic(journal, new JavaScriptSerializer().Serialize(j0));
        World.Remove(dCopy);
        Check("a-removed-restore-does-not-block-the-player", Restore("s-d", ChatId(), Player, "player") == "restored", null);

        // ---- split pieces count as copies -------------------------------------------
        Archive("s-e", 500);
        string splitId = "r-" + ChatId();
        Restore("s-e", splitId, "operator", null);
        long eCopy = Copies("s-e")[0];
        World.Remove(eCopy);
        World.Add(7777);
        Splits["s-e/" + splitId] = new List<long> { 7777 };
        string split = Restore("s-e", "r-" + ChatId(), "operator", null);
        Check("a-split-piece-is-a-copy", split == "copy-exists", split);
        World.Remove(7777);

        // ---- cooldown, across archives ------------------------------------------------
        Archive("s-f", 600);
        Archive("s-g", 700);
        _now += Cooldown * 1000L + 1;
        Check("cooldown-first-restore-ok", Restore("s-f", ChatId(), Player, "player") == "restored", null);
        _now += 60 * 1000L;
        string cooled = Restore("s-g", ChatId(), Player, "player", out d);
        long remaining = Convert.ToInt64(d.Fields.ContainsKey("cooldownRemainingMs") ? d.Fields["cooldownRemainingMs"] : 0);
        Check("cooldown-refuses-another-archive-a-minute-later", cooled == "player-cooldown" && remaining == (Cooldown - 60) * 1000L, cooled + " remaining " + remaining);
        Check("cooldown-text-in-minutes", RestoreGuard.PlayerText("s-g", "player-cooldown", d.Fields).Contains("in 9 minutes"), RestoreGuard.PlayerText("s-g", "player-cooldown", d.Fields));
        Archive("s-h", 800);
        Check("cooldown-is-per-player", Restore("s-h", ChatId(), Other, "player") == "restored", null);
        _now += (Cooldown - 60) * 1000L;
        Check("cooldown-over-restore-ok", Restore("s-g", ChatId(), Player, "player") == "restored", null);
        Check("cooldown-survives-a-restart", RestoreGuard.CooldownRemainingMs(_root, "76561190000004242", _now + 1000, Cooldown) == (Cooldown - 1) * 1000L, null);
        Check("cooldown-clock-backwards-is-capped", RestoreGuard.CooldownRemainingMs(_root, "76561190000004242", _now - 86400000L, Cooldown) == Cooldown * 1000L, null);
        Check("cooldown-zero-is-off", RestoreGuard.CooldownRemainingMs(_root, "76561190000004242", _now, 0) == 0, null);
        Check("cooldown-setting", RestoreGuard.CooldownSeconds(null) == 600 && RestoreGuard.CooldownSeconds("0") == 0
            && RestoreGuard.CooldownSeconds("900") == 900 && RestoreGuard.CooldownSeconds("999999") == 86400 && RestoreGuard.CooldownSeconds("-5") == 600, null);

        // ---- L2-13: Fix ship descendants (L7's report) -----------------------------------
        // Fix ship archives ship 1000 as f-a, closes it and re-adds it under NEW ids. The
        // player then changes a block (the structure differs) and restores f-a. Without
        // lineage, original-exists (1000 is gone) and copy-exists (no restore journal,
        // digest differs) both passed and a second ship spawned.
        _now += Cooldown * 1000L + 1;
        Archive("f-a", 1000);
        World.Add(1000);
        World.Remove(1000);
        World.Add(1001); World.Add(1002);
        string refusal;
        string lineage = RestoreGuard.RecordDescendants(_root, "f-a", new long[] { 1002, 1001 }, "fix-ship", _now, out refusal);
        Check("lineage-recorded", lineage != null && refusal == null && Vault.IsSafeId(lineage) && lineage.StartsWith("d-"), lineage + " " + refusal);
        string again = RestoreGuard.RecordDescendants(_root, "f-a", new long[] { 1001, 1002, 1001 }, "fix-ship", _now + 5, out refusal);
        Check("lineage-same-report-is-idempotent", again == lineage && RestoreGuard.ReadJournals(_root, "f-a").Count == 1, again);
        int worldBefore = World.Count;
        string dupe = Restore("f-a", ChatId(), Player, "player", out d);
        // L2-16 (L9-01 #6): a Fix archive is staff-only for good, whatever the world holds.
        Check("l2-16-player-restore-of-a-fix-archive-is-refused", dupe == "player-restore-fix-archive" && World.Count == worldBefore
            && d.Fields.ContainsKey("fixArchive") && !d.Fields.ContainsKey("copyEntityIds"), dupe);
        Check("l2-16-fix-archive-text", RestoreGuard.PlayerText("f-a", dupe, d.Fields) == "Backup f-a was not restored. Ships fixed with Fix ship can only be restored by staff.",
            RestoreGuard.PlayerText("f-a", dupe, d.Fields));
        Check("l7-dupe-moderator-restore-is-copy-exists", Restore("f-a", ChatId(), Mod, "moderator") == "copy-exists", null);
        Check("l7-dupe-admin-restore-is-copy-exists-too", Restore("f-a", ChatId(), Other, "admin") == "copy-exists", null);
        Check("l7-dupe-operator-job-is-copy-exists-too", Restore("f-a", "r-" + ChatId(), "operator", null) == "copy-exists", null);
        // The fixed ship splits (a block ground off its middle); the piece is persisted in
        // the journal (BackupRunner.PersistSplit). Simulate a restart: no in-memory splits.
        string lineagePath = Vault.JournalPath(_root, "f-a", lineage);
        Dictionary<string, object> lj = Vault.ReadJson(lineagePath);
        lj["splitEntityIds"] = new object[] { "1003" };
        Vault.WriteAtomic(lineagePath, new JavaScriptSerializer().Serialize(lj));
        World.Remove(1001); World.Remove(1002); World.Add(1003);
        Check("l7-dupe-a-persisted-split-piece-still-blocks-after-a-restart", Restore("f-a", ChatId(), Mod, "moderator") == "copy-exists", null);
        // The fixed ship is gone (ground for its parts, or really lost). L9-01 #6: before
        // L2-16 the owner could restore it here, then fix and grind again, forever.
        World.Remove(1003);
        int worldBeforeLoop = World.Count;
        string loop = Restore("f-a", ChatId(), Player, "player");
        Check("descendant-is-not-a-use-but-a-player-may-not-restore-a-fix-archive", loop == "player-restore-fix-archive" && World.Count == worldBeforeLoop, loop);
        Check("l2-16-player-limit-null-is-refused-too", Restore("f-a", ChatId(), Player, null) == "player-restore-fix-archive", null);
        // Staff recover a really lost fixed ship: a moderator (player rules, but staff), once.
        Check("l2-16-moderator-restores-a-lost-fix-ship", Restore("f-a", ChatId(), Mod, "moderator") == "restored", null);
        Check("then-the-moderator-repeat-is-already-restored", Restore("f-a", ChatId(), Mod, "moderator") == "already-restored", null);
        foreach (long id in Copies("f-a")) World.Remove(id);
        Check("l2-16-an-admin-restores-a-fix-archive", Restore("f-a", ChatId(), Other, "admin") == "restored", null);
        Check("l2-16-staff-is-only-the-moderator-limit", RestoreGuard.IsStaff("moderator") && !RestoreGuard.IsStaff("player") && !RestoreGuard.IsStaff(null)
            && !RestoreGuard.IsStaff("admin") && RestoreGuard.IsPlayerLimited(Mod, "moderator"), null);
        RestoreGuard.RecordDescendants(_root, "no-such-archive", new long[] { 1 }, "fix-ship", _now, out refusal);
        Check("lineage-refuses-an-unknown-archive", refusal == "archive-missing", refusal);
        RestoreGuard.RecordDescendants(_root, "f-a", new long[0], "fix-ship", _now, out refusal);
        Check("lineage-refuses-no-ids", refusal == "no-entity-ids", refusal);
        var many = new List<long>();
        for (long i = 1; i <= RestoreGuard.MaxLineageIds + 1; i++) many.Add(50000 + i);
        RestoreGuard.RecordDescendants(_root, "f-a", many, "fix-ship", _now, out refusal);
        Check("lineage-refuses-too-many-ids", refusal == "too-many-entity-ids", refusal);
        Check("lineage-journal-reads-as-a-restore-journal", Vault.Str(Vault.ReadJson(lineagePath), "schema") == Vault.JournalSchema
            && Vault.Str(Vault.ReadJson(lineagePath), "state") == RestoreGuard.DescendantState && Vault.Str(Vault.ReadJson(lineagePath), "archiveId") == "f-a", null);

        // ---- L2-13: departures (transfer, migration) ------------------------------------
        // Ship 2000 is archived as t-a, then transfers to beta: it leaves this server (and
        // is re-added there under new ids). A player restore here would duplicate it.
        _now += Cooldown * 1000L + 1;
        Archive("t-a", 2000);
        Check("departed-recorded", RestoreGuard.RecordDeparted(_root, new long[] { 2000, 0 }, "beta", "transfer", _now) == 1 && RestoreGuard.ReadDeparted(_root).Contains(2000), null);
        string departed = Restore("t-a", ChatId(), Player, "player", out d);
        Check("departed-player-restore-is-refused", departed == "original-departed" && d.Fields.ContainsKey("departedEntityIds"), departed);
        Check("departed-text", RestoreGuard.PlayerText("t-a", "original-departed", null).Contains("another server"), null);
        string adminDeparted = Restore("t-a", ChatId(), Other, "admin", out d);
        Check("departed-admin-may-restore-a-lost-ship", adminDeparted == "restored" && d.Fields.ContainsKey("departedEntityIds"), adminDeparted);
        Check("departed-keeps-earlier-entries", RestoreGuard.RecordDeparted(_root, new long[] { 2001 }, "alpha", "migration", _now) == 1
            && RestoreGuard.ReadDeparted(_root).Contains(2000) && RestoreGuard.ReadDeparted(_root).Contains(2001), null);
        File.WriteAllText(Path.Combine(_root, RestoreGuard.DepartedFile), "{not json");
        Check("departed-unreadable-file-is-empty-not-a-crash", RestoreGuard.ReadDeparted(_root).Count == 0, null);
        Check("departed-unreadable-file-is-replaced-on-the-next-departure", RestoreGuard.RecordDeparted(_root, new long[] { 2002 }, "beta", "transfer", _now) == 1
            && RestoreGuard.ReadDeparted(_root).Contains(2002), null);
        Check("l2-16-old-entries-read-their-source", RestoreGuard.ReadDepartedSources(_root)[2002] == "transfer", null);
        File.Delete(Path.Combine(_root, RestoreGuard.DepartedFile));

        // ---- L2-16: the owner's own removal (L9-01 #7) --------------------------------
        // A scheduled archive o-a of ship 3000; the owner grinds it for its components.
        // OwnerRemoval (engine) records removed-by-owner; the restore is then refused.
        _now += Cooldown * 1000L + 1;
        Archive("o-a", 3000);
        Check("l2-16-owner-removal-recorded", RestoreGuard.RecordDeparted(_root, new long[] { 3000 }, "", RestoreGuard.RemovedByOwner, _now) == 1
            && RestoreGuard.ReadDepartedSources(_root)[3000] == RestoreGuard.RemovedByOwner, null);
        string ground = Restore("o-a", ChatId(), Player, "player", out d);
        Check("l2-16-owner-ground-ship-player-restore-is-refused", ground == "original-departed"
            && (string)d.Fields["departedSource"] == RestoreGuard.RemovedByOwner && d.Detail.Contains("taken apart or merged by its owner"), ground);
        Check("l2-16-owner-removal-text", RestoreGuard.PlayerText("o-a", ground, d.Fields)
            == "Backup o-a was not restored. This ship was taken apart or merged by its owner, so it can't be restored.", RestoreGuard.PlayerText("o-a", ground, d.Fields));
        Check("l2-16-owner-removal-moderator-is-refused-too", Restore("o-a", ChatId(), Mod, "moderator") == "original-departed", null);
        Check("l2-16-owner-removal-admin-may-restore", Restore("o-a", ChatId(), Other, "admin") == "restored", null);
        // A ship destroyed by an NPC or an enemy: nothing is recorded, the player restores it.
        Archive("o-b", 3100);
        Check("l2-16-npc-destroyed-ship-is-restorable", Restore("o-b", ChatId(), Player, "player") == "restored", null);
        // A transfer keeps its own text.
        _now += Cooldown * 1000L + 1;
        Archive("o-c", 3200);
        RestoreGuard.RecordDeparted(_root, new long[] { 3200 }, "beta", "transfer", _now);
        string moved = Restore("o-c", ChatId(), Other, "player", out d);
        Check("l2-16-a-transfer-keeps-its-text", moved == "original-departed" && (string)d.Fields["departedSource"] == "transfer"
            && RestoreGuard.PlayerText("o-c", moved, d.Fields).Contains("another server"), moved);
        // Two members, one moved and one ground by its owner: the owner text wins.
        Vault.WriteAtomic(Vault.ManifestPath(_root, "o-d"), new JavaScriptSerializer().Serialize(new Dictionary<string, object>
        {
            { "schema", Vault.ManifestSchema }, { "archiveId", "o-d" }, { "verified", true },
            { "members", new object[] { new Dictionary<string, object> { { "sourceEntityId", "3300" } }, new Dictionary<string, object> { { "sourceEntityId", "3301" } } } },
        }));
        RestoreGuard.RecordDeparted(_root, new long[] { 3300 }, "beta", "transfer", _now);
        RestoreGuard.RecordDeparted(_root, new long[] { 3301 }, "", RestoreGuard.RemovedByOwner, _now);
        RestoreGuard.Decision both = RestoreGuard.Preflight(_root, "o-d", ChatId(), Player, "player", delegate (long id) { return false; }, null, _now, Cooldown, new List<long> { 3300, 3301 });
        Check("l2-16-owner-text-wins-over-a-transfer", both.Reason == "original-departed" && (string)both.Fields["departedSource"] == RestoreGuard.RemovedByOwner, both.Reason);
        // Who counts as the owner's side (OwnerRemoval asks this for every grind and merge).
        Func<long, long> faction = delegate (long identity) { return identity == 11 || identity == 12 ? 500 : identity == 13 ? 600 : 0; };
        Check("l2-16-owner-side-same-identity", RestoreGuard.OwnerSide(11, new long[] { 11 }, faction), null);
        Check("l2-16-owner-side-faction-member", RestoreGuard.OwnerSide(12, new long[] { 11 }, faction), null);
        Check("l2-16-not-owner-side-another-faction", !RestoreGuard.OwnerSide(13, new long[] { 11 }, faction), null);
        Check("l2-16-not-owner-side-no-faction", !RestoreGuard.OwnerSide(14, new long[] { 15 }, faction), null);
        Check("l2-16-nobody-is-never-owner-side", !RestoreGuard.OwnerSide(0, new long[] { 0, 11 }, faction) && !RestoreGuard.OwnerSide(11, new long[] { 0 }, faction)
            && !RestoreGuard.OwnerSide(11, null, faction), null);
        Check("l2-16-any-owner-counts", RestoreGuard.OwnerSide(13, new long[] { 11, 13 }, faction), null);
        File.Delete(Path.Combine(_root, RestoreGuard.DepartedFile));

        // ---- L2-18 (L9-07) -----------------------------------------------------------------
        // #7: a Fix capture is marked in its manifest, so a failed lineage write fails closed.
        _now += Cooldown * 1000L + 1;
        Vault.WriteAtomic(Vault.ManifestPath(_root, "x-fix"), new JavaScriptSerializer().Serialize(new Dictionary<string, object>
        {
            { "schema", Vault.ManifestSchema }, { "archiveId", "x-fix" }, { "verified", true }, { "captureReason", "panel-fix" },
            { "members", new object[] { new Dictionary<string, object> { { "sourceEntityId", "4000" } } } },
        }));
        string noLineage = Restore("x-fix", ChatId(), Player, "player", out d);
        Check("l2-18-fix-capture-without-lineage-is-staff-only", noLineage == "player-restore-fix-archive" && RestoreGuard.ReadJournals(_root, "x-fix").Count == 0, noLineage);
        Check("l2-18-fix-capture-moderator-restores", Restore("x-fix", ChatId(), Mod, "moderator") == "restored", null);
        Archive("x-plain", 4100);
        Check("l2-18-a-plain-capture-is-not-a-fix-archive", !RestoreGuard.IsFixArchive(_root, "x-plain", RestoreGuard.ReadJournals(_root, "x-plain")), null);
        // #1: the share the owner's side must grind off before any later close counts.
        // L2-20 (N3): the share is 10% by default (it was a quarter in L2-18/19).
        Check("l2-20-threshold-ten-percent", RestoreGuard.OwnerShare == 0.10 && !RestoreGuard.OwnerRemovedEnough(9, 100) && RestoreGuard.OwnerRemovedEnough(10, 100)
            && RestoreGuard.OwnerRemovedEnough(162, 163) && !RestoreGuard.OwnerRemovedEnough(16, 163) && RestoreGuard.OwnerRemovedEnough(17, 163), null);
        Check("l2-18-threshold-nothing-ground-never-counts", !RestoreGuard.OwnerRemovedEnough(0, 100) && !RestoreGuard.OwnerRemovedEnough(0, 0), null);
        Check("l2-18-threshold-unknown-size-one-block", RestoreGuard.OwnerRemovedEnough(1, 0) && RestoreGuard.OwnerRemovedEnough(1, 1), null);
        // The tally survives a restart (written, then read back by a new session); L2-19: in
        // blocks with fractions (a block ground part way counts its share).
        var tally = new Dictionary<long, double> { { 5000, 162 }, { 5001, 3.25 }, { 5002, 0 } };
        RestoreGuard.WriteTally(_root, tally);
        Dictionary<long, double> back = RestoreGuard.ReadTally(_root);
        Check("l2-18-tally-survives-a-restart", back.Count == 2 && back[5000] == 162 && back[5001] == 3.25 && !back.ContainsKey(5002), null);
        File.WriteAllText(Path.Combine(_root, RestoreGuard.GrindFile), "{not json");
        Check("l2-18-tally-unreadable-is-empty", RestoreGuard.ReadTally(_root).Count == 0, null);
        Check("l2-19-r2-fractions-count", RestoreGuard.OwnerRemovedEnough(9.9, 100) == false && RestoreGuard.OwnerRemovedEnough(10.0, 100)
            && RestoreGuard.OwnerRemovedEnough(149 * 0.99, 150) && !RestoreGuard.OwnerRemovedEnough(0.4, 1) == true, null);
        // #8: split pieces of an archived original (kept in memory, flushed with the tally).
        var pieces = new Dictionary<long, long>();
        Check("l2-18-piece-recorded", RestoreGuard.AddPiece(pieces, 6001, 6000) == 6000 && pieces[6001] == 6000, null);
        Check("l2-18-piece-of-a-piece-maps-to-the-original", RestoreGuard.AddPiece(pieces, 6002, 6001) == 6000 && pieces[6002] == 6000, null);
        RestoreGuard.WritePieces(_root, pieces);
        Dictionary<long, long> piecesBack = RestoreGuard.ReadPieces(_root);
        Check("l2-19-pieces-survive-a-restart", piecesBack.Count == 2 && piecesBack[6002] == 6000, null);
        List<long> of = RestoreGuard.PiecesOf(piecesBack, new long[] { 6000, 6100 });
        Check("l2-18-pieces-of-the-archive", of.Count == 2 && of.Contains(6001) && of.Contains(6002), null);
        Check("l2-18-other-pieces-are-not-mixed-in", RestoreGuard.PiecesOf(piecesBack, new long[] { 6100 }).Count == 0, null);
        var full = new Dictionary<long, long>();
        for (long i = 1; i <= RestoreGuard.MaxPieces; i++) full[100000 + i] = 1;
        Check("l2-19-r3-pieces-are-capped", RestoreGuard.AddPiece(full, 999, 1) == 0 && !full.ContainsKey(999), null);
        // R3: live pieces block a restore only while they hold a quarter of the archive's blocks.
        Check("l2-19-r3-a-scrap-of-debris-does-not-block", !RestoreGuard.PiecesHoldEnough(1, 1442) && !RestoreGuard.PiecesHoldEnough(360, 1442) && RestoreGuard.PiecesHoldEnough(361, 1442), null);
        File.Delete(Path.Combine(_root, RestoreGuard.PiecesFile));
        File.Delete(Path.Combine(_root, RestoreGuard.GrindFile));

        // ---- L2-19 R1: each archive is judged against its own baseline ---------------------
        // Ship 7000 (100 blocks). Archive r-old is taken; the owner grinds 30 blocks off to refit
        // it, rebuilds, and archive r-new is taken (baseline 30). An NPC destroys it with the tally
        // at 31: r-new is restorable (1 block since), r-old is not (31 since).
        _now += Cooldown * 1000L + 1;
        Func<string, double, Dictionary<string, object>> manifestFor = delegate (string id, double baseline)
        {
            var m = new Dictionary<string, object>
            {
                { "schema", Vault.ManifestSchema }, { "archiveId", id }, { "verified", true },
                { "members", new object[] { new Dictionary<string, object> { { "sourceEntityId", "7000" }, { "blocks", 100 } } } },
            };
            if (baseline > 0) m[RestoreGuard.BaselineField] = new Dictionary<string, object> { { "7000", baseline } };
            Vault.WriteAtomic(Vault.ManifestPath(_root, id), new JavaScriptSerializer().Serialize(m));
            return m;
        };
        Dictionary<string, object> oldManifest = manifestFor("r-old", 0);
        Dictionary<string, object> newManifest = manifestFor("r-new", 30);
        Check("l2-19-baseline-read", RestoreGuard.Baseline(newManifest, 7000) == 30 && RestoreGuard.Baseline(oldManifest, 7000) == 0
            && RestoreGuard.MemberBlocks(newManifest, 7000) == 100, null);
        Check("l2-19-owner-removal-recorded-with-the-tally", RestoreGuard.RecordOwnerRemoval(_root, new Dictionary<long, double> { { 7000, 31 } }, "grind", _now) == 1
            && RestoreGuard.ReadDepartures(_root)[7000].OwnerGround == 31 && RestoreGuard.ReadDepartures(_root)[7000].Kind == "grind", null);
        string refit = Restore("r-new", ChatId(), Player, "player", out d);
        Check("l2-19-r1-refit-then-npc-kill-the-new-archive-restores", refit == "restored" && d.Fields.ContainsKey("ownerRemovalBelowShare"), refit);
        string older = Restore("r-old", ChatId(), Other, "player", out d);
        Check("l2-19-r1-the-archive-from-before-the-grinding-is-refused", older == RestoreGuard.PlayerRemoval && d.Fields.ContainsKey("playerRemovedEntityIds"), older);
        // A merge, and an owner removal recorded before L2-19 (no tally), always count.
        Check("l2-19-merge-always-counts", RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "merge" }, newManifest, 7000), null);
        Check("l2-19-legacy-owner-removal-counts", RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner }, newManifest, 7000), null);
        Check("l2-19-transfer-always-counts", RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = "transfer" }, newManifest, 7000), null);
        Check("l2-19-grind-since-archive-the-share-counts", RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 40 }, newManifest, 7000)
            && !RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 39 }, newManifest, 7000), null);
        File.Delete(Path.Combine(_root, RestoreGuard.DepartedFile));

        // ---- L2-20 (L9-07 N1): what the blocks were worth ----------------------------------
        // Ship 8000: 1000 blocks, 100000 integrity. The owner grinds only the reactor and the
        // thrusters: 30 blocks (3% of the count) but 60000 integrity (60%), then shoots the rest.
        var v = new Dictionary<string, object>
        {
            { "schema", Vault.ManifestSchema }, { "archiveId", "v-a" }, { "verified", true },
            { "members", new object[] { new Dictionary<string, object> { { "sourceEntityId", "8000" }, { "blocks", 1000 }, { RestoreGuard.MemberIntegrityField, 100000.0 } } } },
        };
        Vault.WriteAtomic(Vault.ManifestPath(_root, "v-a"), new JavaScriptSerializer().Serialize(v));
        Check("l2-20-member-integrity-read", RestoreGuard.MemberIntegrity(v, 8000) == 100000 && RestoreGuard.BaselineHp(v, 8000) == 0, null);
        RestoreGuard.RecordOwnerRemoval(_root, new Dictionary<long, double> { { 8000, 30 } }, new Dictionary<long, double> { { 8000, 60000 } }, "grind", _now);
        Check("l2-20-integrity-recorded-at-close", RestoreGuard.ReadDepartures(_root)[8000].OwnerGroundHp == 60000, null);
        _now += Cooldown * 1000L + 1;
        string valuable = Restore("v-a", ChatId(), Player, "player", out d);
        Check("l2-20-n1-grind-only-the-valuable-blocks-is-refused", valuable == RestoreGuard.PlayerRemoval, valuable);
        Check("l2-20-integrity-rule", RestoreGuard.OwnerRemovedEnoughHp(10000, 100000) && !RestoreGuard.OwnerRemovedEnoughHp(9999, 100000)
            && !RestoreGuard.OwnerRemovedEnoughHp(0, 100000) && !RestoreGuard.OwnerRemovedEnoughHp(50, 0), null);
        Check("l2-20-either-rule-counts", RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 250, OwnerGroundHp = 0 }, v, 8000)
            && RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 1, OwnerGroundHp = 30000 }, v, 8000)
            && !RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 30, OwnerGroundHp = 9000 }, v, 8000), null);
        // The HP baseline: grinding before the archive was taken does not count (as R1).
        v[RestoreGuard.BaselineHpField] = new Dictionary<string, object> { { "8000", 40000.0 } };
        Check("l2-20-hp-baseline-since-capture", !RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 30, OwnerGroundHp = 45000 }, v, 8000)
            && RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 30, OwnerGroundHp = 50000 }, v, 8000), null);
        // N3: the owner's setting (HEIMDALL_BACKUP_OWNER_REMOVAL_PERCENT).
        Check("l2-20-n3-setting-parses", RestoreGuard.OwnerSharePercent(null) == 10 && RestoreGuard.OwnerSharePercent("25") == 25 && RestoreGuard.OwnerSharePercent(" 5 ") == 5
            && RestoreGuard.OwnerSharePercent("0") == 10 && RestoreGuard.OwnerSharePercent("101") == 10 && RestoreGuard.OwnerSharePercent("ten") == 10 && RestoreGuard.OwnerSharePercent("-5") == 10, null);
        string from;
        Check("l2-20-n3-default-without-a-file", RestoreGuard.OwnerSharePercent(_root, null, out from) == 10 && from == "default", from);
        Check("l2-20-n3-environment-without-a-file", RestoreGuard.OwnerSharePercent(_root, "15", out from) == 15 && from == "environment", from);
        File.WriteAllText(Path.Combine(_root, RestoreGuard.SettingsFile), "{\"ownerRemovalPercent\": 25}");
        Check("l2-20-n3-the-file-wins", RestoreGuard.OwnerSharePercent(_root, "15", out from) == 25 && from == "file", from);
        File.WriteAllText(Path.Combine(_root, RestoreGuard.SettingsFile), "{\"ownerRemovalPercent\": 500}");
        Check("l2-20-n3-a-bad-file-value-is-the-default", RestoreGuard.OwnerSharePercent(_root, "15", out from) == 10 && from == "file-invalid", from);
        File.Delete(Path.Combine(_root, RestoreGuard.SettingsFile));
        RestoreGuard.OwnerShare = 0.25;
        bool atQuarter = RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 30, OwnerGroundHp = 60000 }, v, 8000);
        RestoreGuard.OwnerShare = 0.10;
        Check("l2-20-n3-the-setting-takes-effect", !atQuarter && RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 30, OwnerGroundHp = 60000 }, v, 8000), null);
        // An older manifest (no integrity) keeps the block rule only.
        var legacy = new Dictionary<string, object> { { "members", new object[] { new Dictionary<string, object> { { "sourceEntityId", "8000" }, { "blocks", 1000 } } } } };
        Check("l2-20-older-manifest-block-rule-only", !RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 30, OwnerGroundHp = 60000 }, legacy, 8000), null);
        // The tally file keeps both maps.
        RestoreGuard.WriteTally(_root, new Dictionary<long, double> { { 8000, 30 } }, new Dictionary<long, double> { { 8000, 60000.5 } });
        Check("l2-20-hp-tally-survives-a-restart", RestoreGuard.ReadTally(_root)[8000] == 30 && RestoreGuard.ReadTallyHp(_root)[8000] == 60000.5, null);
        File.Delete(Path.Combine(_root, RestoreGuard.GrindFile));
        // N2: one shredded ship cannot fill the server-wide piece map.
        var shred = new Dictionary<long, long>();
        int kept = 0;
        for (long i = 1; i <= RestoreGuard.MaxPiecesPerOriginal + 5; i++) if (RestoreGuard.AddPiece(shred, 200000 + i, 9) == 9) kept++;
        Check("l2-20-n2-pieces-capped-per-original", kept == RestoreGuard.MaxPiecesPerOriginal && RestoreGuard.AddPiece(shred, 999999, 10) == 10, kept.ToString());

        // ---- L2-22 (L9-07 #5, owner decision: staff-only) ---------------------------------
        // Ship 9000 (100 blocks): a friend in another faction grinds 15 blocks off it (any player
        // counts, the share is 10%); then it is destroyed. OwnerRemoval records player-removal.
        _now += Cooldown * 1000L + 1;
        Archive("p-a", 9000);
        Vault.WriteAtomic(Vault.ManifestPath(_root, "p-a"), new JavaScriptSerializer().Serialize(new Dictionary<string, object>
        {
            { "schema", Vault.ManifestSchema }, { "archiveId", "p-a" }, { "verified", true },
            { "members", new object[] { new Dictionary<string, object> { { "sourceEntityId", "9000" }, { "blocks", 100 }, { RestoreGuard.MemberIntegrityField, 10000.0 } } } },
        }));
        Check("l2-22-a-grind-is-recorded-as-player-removal", RestoreGuard.RecordOwnerRemoval(_root, new Dictionary<long, double> { { 9000, 15 } }, new Dictionary<long, double> { { 9000, 1500 } }, "grind", _now) == 1
            && RestoreGuard.ReadDepartures(_root)[9000].Source == RestoreGuard.PlayerRemoval, null);
        string friend = Restore("p-a", ChatId(), Player, "player", out d);
        Check("l2-22-a-friend-grinds-past-the-share-player-refused", friend == RestoreGuard.PlayerRemoval && d.Fields.ContainsKey("playerRemovedEntityIds"), friend);
        Check("l2-22-player-removal-text", RestoreGuard.PlayerText("p-a", friend, d.Fields) == "Backup p-a was not restored. This ship was taken apart by a player, so only staff can restore it.",
            RestoreGuard.PlayerText("p-a", friend, d.Fields));
        Check("l2-22-a-moderator-may-restore", Restore("p-a", ChatId(), Mod, "moderator") == "restored", null);
        foreach (long id in Copies("p-a")) World.Remove(id);
        Check("l2-22-an-admin-may-restore", Restore("p-a", ChatId(), Other, "admin") == "restored", null);
        // Below the share (5 of 100 blocks, 5% of integrity): still restorable by the player.
        Archive("p-b", 9100);
        Vault.WriteAtomic(Vault.ManifestPath(_root, "p-b"), new JavaScriptSerializer().Serialize(new Dictionary<string, object>
        {
            { "schema", Vault.ManifestSchema }, { "archiveId", "p-b" }, { "verified", true },
            { "members", new object[] { new Dictionary<string, object> { { "sourceEntityId", "9100" }, { "blocks", 100 }, { RestoreGuard.MemberIntegrityField, 10000.0 } } } },
        }));
        RestoreGuard.RecordOwnerRemoval(_root, new Dictionary<long, double> { { 9100, 5 } }, new Dictionary<long, double> { { 9100, 500 } }, "grind", _now);
        _now += Cooldown * 1000L + 1;
        Check("l2-22-below-the-share-player-restores", Restore("p-b", ChatId(), Other, "player") == "restored", null);
        // An NPC destroys a ship: nothing is recorded (OwnerRemoval counts players only); restorable.
        Archive("p-c", 9200);
        _now += Cooldown * 1000L + 1;
        Check("l2-22-npc-destroyed-player-restores", Restore("p-c", ChatId(), Player, "player") == "restored", null);
        // A merge stays removed-by-owner (original-departed, its own text).
        Archive("p-d", 9300);
        RestoreGuard.RecordOwnerRemoval(_root, new Dictionary<long, double> { { 9300, 0 } }, null, "merge", _now);
        _now += Cooldown * 1000L + 1;
        string merged = Restore("p-d", ChatId(), Player, "player", out d);
        Check("l2-22-a-merge-stays-removed-by-owner", merged == "original-departed" && (string)d.Fields["departedSource"] == RestoreGuard.RemovedByOwner, merged);
        Check("l2-22-a-moderator-is-still-refused-a-merged-ship", Restore("p-d", ChatId(), Mod, "moderator") == "original-departed", null);
        // Entries from before L2-22 (removed-by-owner, kind grind) keep their rule and text.
        // L2-23 (L9-09 #1): a Nobody grinder a player built on an NPC grid. Block owner 0, builder
        // = the player (77), grid big owner = the NPC (900). Before, the NPC was the only identity asked.
        Func<long, bool> isPlayer = delegate (long id) { return id == 77 || id == 78; };
        List<long> npcRig = RestoreGuard.AttackerCandidates(0, 77, new long[] { 900 }, 0);
        Check("l2-23-nobody-grinder-on-an-npc-grid-counts", RestoreGuard.AnyPlayer(npcRig, isPlayer) && npcRig.Contains(77) && npcRig.Contains(900), null);
        Check("l2-23-an-npc-rig-built-by-no-player-does-not-count", !RestoreGuard.AnyPlayer(RestoreGuard.AttackerCandidates(0, 0, new long[] { 900 }, 0), isPlayer), null);
        Check("l2-23-a-real-npc-grinder-is-not-a-player", !RestoreGuard.AnyPlayer(RestoreGuard.AttackerCandidates(902, 901, new long[] { 900, 903 }, 0), isPlayer), null);
        Check("l2-23-any-big-owner-counts", RestoreGuard.AnyPlayer(RestoreGuard.AttackerCandidates(0, 0, new long[] { 900, 78 }, 0), isPlayer), null);
        Check("l2-23-a-hand-tool-or-character-counts", RestoreGuard.AnyPlayer(RestoreGuard.AttackerCandidates(0, 0, null, 77), isPlayer), null);
        Check("l2-23-nobody-at-all-does-not-count", !RestoreGuard.AnyPlayer(RestoreGuard.AttackerCandidates(0, 0, null, 0), isPlayer)
            && RestoreGuard.AttackerCandidates(0, 0, null, 0).Count == 0, null);
        // L2-24 / L9-10: owner classification. 77 = player (Steam), 900/901 = NPC, 555 = an
        // identity Keen removed (no Steam mapping, not an NPC).
        Func<long, bool> steam = delegate (long id) { return id == 77; };
        Func<long, bool> npcId = delegate (long id) { return id == 900 || id == 901; };
        Func<bool> noBuilder = delegate { return false; };
        Func<bool> playerBuilt = delegate { return true; };
        string src;
        Check("l9-10-player-owner-is-player", RestoreGuard.OwnerKind(new long[] { 900, 77 }, steam, npcId, noBuilder, out src) == "player" && src == "engine.BigOwners", null);
        Check("l9-10-all-npc-owners-is-npc", RestoreGuard.OwnerKind(new long[] { 900, 901 }, steam, npcId, noBuilder, out src) == "npc", null);
        Check("l9-10-removed-identity-is-unknown-not-npc", RestoreGuard.OwnerKind(new long[] { 555 }, steam, npcId, noBuilder, out src) == "unknown", null);
        Check("l9-10-npc-plus-removed-identity-is-unknown", RestoreGuard.OwnerKind(new long[] { 900, 555 }, steam, npcId, noBuilder, out src) == "unknown", null);
        Check("l9-10-npc-majority-built-by-a-player-is-player", RestoreGuard.OwnerKind(new long[] { 900 }, steam, npcId, playerBuilt, out src) == "player" && src == "engine.BuiltBy", null);
        Check("l9-10-ownerless-built-by-a-player-is-player", RestoreGuard.OwnerKind(new long[0], steam, npcId, playerBuilt, out src) == "player", null);
        Check("l9-10-ownerless-nobody-built-is-unowned", RestoreGuard.OwnerKind(null, steam, npcId, noBuilder, out src) == "unowned", null);
        Func<long, bool> boom = delegate (long id) { throw new InvalidOperationException("engine"); };
        Check("l9-10-an-error-is-unknown", RestoreGuard.OwnerKind(new long[] { 900 }, boom, npcId, noBuilder, out src) == "unknown"
            && RestoreGuard.OwnerKind(new long[] { 900 }, steam, boom, noBuilder, out src) == "unknown", null);
        // L2-24b (L9-10 #3): a station (1) with its rotor head (2); a ship (10) with its piston
        // part (11) docked by connector; a second ship (20) on landing gear.
        Func<long, IList<long>> mech = delegate (long id)
        {
            if (id == 1 || id == 2) return new List<long> { 1, 2 };
            if (id == 10 || id == 11) return new List<long> { 10, 11 };
            return new List<long> { id };
        };
        List<List<long>> parts24 = RestoreGuard.SplitAtStations(new long[] { 1, 2, 10, 11, 20 }, mech, new long[] { 1 });
        Check("l2-24b-docked-ships-split-from-the-station", parts24.Count == 3
            && parts24.Exists(delegate (List<long> p) { return p.Count == 2 && p.Contains(1) && p.Contains(2); })
            && parts24.Exists(delegate (List<long> p) { return p.Count == 2 && p.Contains(10) && p.Contains(11); })
            && parts24.Exists(delegate (List<long> p) { return p.Count == 1 && p.Contains(20); }), parts24.Count.ToString());
        Check("l2-24b-no-station-keeps-the-group-whole", RestoreGuard.SplitAtStations(new long[] { 10, 11, 20 }, mech, new long[] { 1 }).Count == 1, null);
        Check("l2-24b-unknown-mechanical-group-keeps-the-grid", RestoreGuard.SplitAtStations(new long[] { 1, 30 }, delegate (long id) { return null; }, new long[] { 1 }).Count == 2, null);
        Check("l2-23-candidates-drop-zeros-and-repeats", RestoreGuard.AttackerCandidates(77, 77, new long[] { 0, 77, 900 }, 77).Count == 2, null);
        Check("l2-22-legacy-grind-entry-counts", RestoreGuard.CountsAgainst(new RestoreGuard.Departure { Source = RestoreGuard.RemovedByOwner, Kind = "grind", OwnerGround = 50 }, null, 9400), null);
        File.Delete(Path.Combine(_root, RestoreGuard.DepartedFile));

        // ---- who is limited (fail closed) ------------------------------------------
        Check("player-is-limited-by-default", RestoreGuard.IsPlayerLimited(Player, null) && RestoreGuard.IsPlayerLimited(Player, "player")
            && RestoreGuard.IsPlayerLimited(Player, "bogus"), null);
        Check("admin-and-operator-are-not", !RestoreGuard.IsPlayerLimited(Player, "admin") && !RestoreGuard.IsPlayerLimited("operator", null)
            && !RestoreGuard.IsPlayerLimited("console", null) && !RestoreGuard.IsPlayerLimited(null, null), null);
        Check("a-bad-player-id-is-refused", Restore("s-a", ChatId(), "player:not-a-number", null) == "request-invalid"
            && Restore("s-a", ChatId(), "player:", null) == "request-invalid", null);

        // ---- texts and ids -------------------------------------------------------------
        Check("already-restored-text", RestoreGuard.PlayerText("s-a", "already-restored", null).Contains("already restored for you"), null);
        Check("refusal-text-names-the-reason", RestoreGuard.PlayerText("s-a", "player-restore-used", null).Contains("Ask an admin"), null);
        Check("safe-id-rejects-a-trailing-newline", !Vault.IsSafeId("s-a\n") && Vault.IsSafeId("s-a") && !Vault.IsSafeId("S-A") && !Vault.IsSafeId("../x"), null);

        Lines.Add("backup-restore-guard checks=" + Lines.Count + " failed=" + _failed);
        foreach (string line in Lines) Console.WriteLine(line);
        if (args.Length > 0) File.WriteAllText(args[0], string.Join("\r\n", Lines.ToArray()), Encoding.UTF8);
        return _failed == 0 ? 0 : 1;
    }
}
