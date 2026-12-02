// L1-13 offline proof: the transfer source's call to L2's departed slot
// (Heimdall.Native.Fence/DepartedNotice.cs), compiled with L2's own engine-free
// RestoreGuard so the whole path is checked: transfer source → slot →
// departed.json → a player's restore on the source refused (original-departed),
// an admin's allowed. Plus: best effort (absent, wrong type, throwing slot).
using System;
using System.Collections.Generic;
using System.IO;
using Heimdall.Native.Backup;
using Heimdall.Native.Fence;

internal static class HeimdallDepartedNoticeTests
{
    private static int _passed, _failed;
    private const string Player = "player:76561190000004242";

    private static void Check(string name, bool ok, string detail)
    {
        if (ok) _passed++; else _failed++;
        Console.WriteLine((ok ? "pass " : "FAIL ") + name + (string.IsNullOrEmpty(detail) ? string.Empty : " " + detail));
    }

    private static int Main(string[] args)
    {
        string root = Path.Combine(args.Length > 0 ? args[0] : Path.GetTempPath(), "backup-root");
        Directory.CreateDirectory(root);
        long now = 1764500000000;

        // The slot exactly as Heimdall.Native.Backup's BackupLineage.Departed records it.
        var calls = new List<KeyValuePair<long[], string>>();
        Action<long[], string> backupSlot = delegate (long[] ids, string to)
        {
            calls.Add(new KeyValuePair<long[], string>(ids, to));
            RestoreGuard.RecordDeparted(root, ids, to, "transfer", now);
        };
        AppDomain.CurrentDomain.SetData(DepartedNotice.Slot, backupSlot);
        Func<object> live = delegate { return AppDomain.CurrentDomain.GetData(DepartedNotice.Slot); };

        Check("slot-name-matches-l2", DepartedNotice.Slot == "heimdall.backup.v1.departed", DepartedNotice.Slot);

        // A ship: root, a rotor top and a connector-docked grid (all physical-group members),
        // with a duplicate and a zero, as members can arrive from a reload.
        var members = new long[] { 7001, 7002, 0, 7003, 7002 };
        string error;
        string outcome = DepartedNotice.Notify(live, members, "beta", out error);
        Check("grid-transfer-calls-the-slot", outcome == DepartedNotice.Called && calls.Count == 1, outcome + " " + error);
        Check("every-member-id-once-no-zero", calls.Count == 1 && string.Join(",", Array.ConvertAll(calls[0].Key, x => x.ToString())) == "7001,7002,7003",
            calls.Count == 1 ? string.Join(",", Array.ConvertAll(calls[0].Key, x => x.ToString())) : "-");
        Check("destination-node-passed", calls.Count == 1 && calls[0].Value == "beta", calls.Count == 1 ? calls[0].Value : "-");
        Check("slot-gets-a-copy-not-the-members", calls.Count == 1 && !ReferenceEquals(calls[0].Key, members) && members[2] == 0, null);

        HashSet<long> departed = RestoreGuard.ReadDeparted(root);
        Check("departed-json-lists-root-and-subgrids", departed.Contains(7001) && departed.Contains(7002) && departed.Contains(7003), departed.Count.ToString());

        // A player restores, on the source, an archive of that ship (any member id counts: a subgrid too).
        var decision = RestoreGuard.Preflight(root, "ship-arch-1", "req-1", Player, "player",
            delegate (long id) { return false; }, delegate (string s) { return new long[0]; }, now, 0, new long[] { 7003 });
        Check("player-restore-on-source-is-original-departed", decision.Outcome == "refused" && decision.Reason == "original-departed", decision.Outcome + "/" + decision.Reason);

        var admin = RestoreGuard.Preflight(root, "ship-arch-1", "req-2", "operator", "admin",
            delegate (long id) { return false; }, delegate (string s) { return new long[0]; }, now, 0, new long[] { 7001, 7002 });
        Check("admin-may-still-restore-a-lost-ship", admin.Outcome == null && admin.Fields.ContainsKey("departedEntityIds"), admin.Outcome + "/" + admin.Reason);

        var unrelated = RestoreGuard.Preflight(root, "other-arch", "req-3", Player, "player",
            delegate (long id) { return false; }, delegate (string s) { return new long[0]; }, now, 0, new long[] { 9001 });
        Check("unrelated-archive-is-not-refused", unrelated.Outcome == null, unrelated.Outcome + "/" + unrelated.Reason);

        // Best effort: none of these may throw or stop the transfer.
        AppDomain.CurrentDomain.SetData(DepartedNotice.Slot, null);
        Check("no-backup-plugin-is-reported-not-thrown", DepartedNotice.Notify(live, members, "beta", out error) == DepartedNotice.Absent, null);
        AppDomain.CurrentDomain.SetData(DepartedNotice.Slot, "not a delegate");
        Check("wrong-slot-type-is-reported", DepartedNotice.Notify(live, members, "beta", out error) == DepartedNotice.WrongType, null);
        AppDomain.CurrentDomain.SetData(DepartedNotice.Slot, new Action<long[], string>(delegate (long[] ids, string to) { throw new IOException("disk full"); }));
        string failed = DepartedNotice.Notify(live, members, "beta", out error);
        Check("throwing-slot-is-caught", failed == DepartedNotice.Failed && error == "IOException", failed + " " + error);
        Check("getter-that-throws-is-caught", DepartedNotice.Notify(delegate { throw new InvalidOperationException(); }, members, "beta", out error) == DepartedNotice.Failed, error);
        Check("null-getter-is-absent", DepartedNotice.Notify(null, members, "beta", out error) == DepartedNotice.Absent, null);
        calls.Clear();
        AppDomain.CurrentDomain.SetData(DepartedNotice.Slot, backupSlot);
        Check("no-members-does-not-call", DepartedNotice.Notify(live, new long[] { 0 }, "beta", out error) == DepartedNotice.Empty
            && DepartedNotice.Notify(live, null, "beta", out error) == DepartedNotice.Empty && calls.Count == 0, null);
        Check("null-node-is-passed-as-empty", DepartedNotice.Notify(live, new long[] { 7100 }, null, out error) == DepartedNotice.Called
            && calls.Count == 1 && calls[0].Value == string.Empty, null);

        Console.WriteLine("departed-notice-tests passed=" + _passed + " failed=" + _failed);
        return _failed == 0 ? 0 : 1;
    }
}
