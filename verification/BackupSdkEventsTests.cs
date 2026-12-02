using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using Heimdall.Native.Backup;
using Heimdall.Native.Commands;
using Heimdall.Sdk;
using Heimdall.Sdk.Wire;

// Offline proof that Backup's SDK events reach an SDK subscriber through the real
// host queue: Backup's SdkEvents -> heimdall.sdk.v1.publish (Commands' SdkHost) ->
// SdkHost.Deliver -> HeimdallEvents.Subscribe. C# 5, no engine.
internal static class BackupSdkEventsTests
{
    private static readonly List<string> Lines = new List<string>();
    private static int _failed;

    private static void Check(string name, bool ok, string detail)
    {
        Lines.Add((ok ? "ok   " : "FAIL ") + name + (detail == null ? "" : " - " + detail));
        if (!ok) _failed++;
    }

    private static int Main(string[] args)
    {
        AppDomain.CurrentDomain.SetData(SdkWire.PublishSlot, null);
        Check("no-host-skips", SdkEvents.Publish("backup.archived", "archiveId", "a1") == "no-host", null);

        var host = new SdkHost();
        host.Install("test");
        var seen = new List<HeimdallEvent>();
        IDisposable subscription = HeimdallEvents.Subscribe(delegate (HeimdallEvent e) { seen.Add(e); });

        string archived = SdkEvents.Publish("backup.archived", "archiveId", "j-0011", "reason", "operator-job", "entityIds", new long[] { 75630937908159546, 83000615734450565 });
        string run = SdkEvents.Publish("cleanup.run", "jobId", "job-00aa", "removed", 1, "archived", 2, "mode", "apply", "outcome", "cleaned");
        Check("published", archived == "published" && run == "published", archived + " " + run);
        int delivered = host.Deliver(16);
        Check("delivered-both", delivered == 2 && seen.Count == 2, "delivered=" + delivered + " seen=" + seen.Count);

        HeimdallEvent a = seen.Count > 0 ? seen[0] : null;
        Check("archived-shape", a != null && a.Kind == "backup.archived" && a.Source == SdkEvents.Source && a.AtUnixMs > 0
            && a.Text("archiveId") == "j-0011" && a.Text("reason") == "operator-job" && a.Fields["entityIds"] is long[]
            && ((long[])a.Fields["entityIds"]).Length == 2, a == null ? "none" : a.Kind + "/" + a.Source);
        HeimdallEvent c = seen.Count > 1 ? seen[1] : null;
        Check("cleanup-run-shape", c != null && c.Kind == "cleanup.run" && c.Text("jobId") == "job-00aa"
            && Convert.ToInt32(c.Fields["removed"]) == 1 && Convert.ToInt32(c.Fields["archived"]) == 2, c == null ? "none" : c.Kind);
        Check("schema-matches-sdk", SdkEvents.Schema == SdkWire.EventSchema && SdkEvents.PublishSlot == SdkWire.PublishSlot, SdkEvents.Schema);

        AppDomain.CurrentDomain.SetData(SdkWire.PublishSlot, new Action<IDictionary<string, object>>(delegate (IDictionary<string, object> d) { throw new InvalidOperationException(); }));
        Check("throwing-host-never-throws", SdkEvents.Publish("cleanup.run", "jobId", "x") == "failed:InvalidOperationException", null);

        subscription.Dispose();
        host.Uninstall();
        Lines.Add("backup-sdk-events checks=" + (Lines.Count) + " failed=" + _failed);
        foreach (string line in Lines) Console.WriteLine(line);
        if (args.Length > 0) File.WriteAllText(args[0], string.Join("\r\n", Lines.ToArray()), Encoding.UTF8);
        return _failed == 0 ? 0 : 1;
    }
}
