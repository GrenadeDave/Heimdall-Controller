// L1-14a offline proof: the destination's arrivals book and poller
// (Heimdall.Native.Destination/ArrivalBook.cs), against a scripted Controller.
// Two arrivals in one boot, the cap, a duplicate key, a restart (resume an
// unfinished key, never a finished one), the wrong node, a marker conflict,
// the Controller down then up, and the poll pacing.
using System;
using System.Collections.Generic;
using System.IO;
using System.Web.Script.Serialization;
using Heimdall.Native.Destination;

internal static class HeimdallArrivalsTests
{
    private static int _passed, _failed;
    private static readonly JavaScriptSerializer Json = new JavaScriptSerializer();
    private const string World = "00000000000000000000000000000008";
    private const string Session = "00000000000000000000000000000012";

    private static void Check(string name, bool ok, string detail)
    {
        if (ok) _passed++; else _failed++;
        Console.WriteLine((ok ? "pass " : "FAIL ") + name + (string.IsNullOrEmpty(detail) ? string.Empty : " " + detail));
    }

    private sealed class Controller : IBridgeTransport
    {
        public int Status = 200;
        public string Body = "{}";
        public int Calls;
        public string LastUrl;

        public BridgeResponse Send(string method, string url, string authorization, string body, int timeoutMilliseconds)
        {
            Calls++;
            LastUrl = url;
            return new BridgeResponse { Status = Status, Body = Status == 0 ? null : Body, Error = Status == 0 ? "connection refused" : null };
        }
    }

    private static string Hex(int value)
    {
        return value.ToString("x32");
    }

    private static Dictionary<string, object> Row(int logical, int attempt, string destination)
    {
        return new Dictionary<string, object>
        {
            { "logicalGrid", Hex(logical) },
            { "revision", "3" },
            { "phase", "SourceFenced" },
            { "kind", "grid" },
            { "proposal", new Dictionary<string, object>
                {
                    { "cluster", Hex(1) }, { "logicalGrid", Hex(logical) }, { "origin", "alpha" },
                    { "sequence", attempt.ToString() }, { "attempt", Hex(attempt) },
                    { "source", new Dictionary<string, object> { { "node", "alpha" }, { "world", Hex(6) }, { "session", Hex(16) } } },
                    { "sourceLocalEntity", "41" },
                    { "destination", new Dictionary<string, object> { { "node", destination }, { "world", World }, { "session", Session } } },
                    { "expectedEpoch", "3" }
                }
            }
        };
    }

    private static string Listing(string node, params Dictionary<string, object>[] rows)
    {
        return Json.Serialize(new Dictionary<string, object>
        {
            { "schema", ArrivalBook.Schema }, { "node", node }, { "truncated", false }, { "arrivals", rows }
        });
    }

    private static BridgeClient Client(Controller controller)
    {
        string reason;
        var credential = BridgeCredential.Parse(Json.Serialize(new Dictionary<string, object>
        {
            { "schema", BridgeCredential.SchemaName }, { "controller", "http://127.0.0.1:1" },
            { "cluster", Hex(1) }, { "node", "beta" }, { "world", World }, { "session", Session },
            { "sequence", "1" }, { "credential", new string('b', 64) }
        }), out reason);
        if (credential == null) throw new InvalidOperationException("credential: " + reason);
        return new BridgeClient(credential, controller, null, 1, 0, 1000);
    }

    private static string Keys(List<ArrivalEntry> entries)
    {
        var keys = new List<string>();
        foreach (var entry in entries) keys.Add(entry.LogicalGrid.TrimStart('0') + "/" + entry.Attempt.TrimStart('0'));
        return string.Join(",", keys.ToArray());
    }

    private static int Main(string[] args)
    {
        var root = Path.Combine(args.Length > 0 ? args[0] : Path.GetTempPath(), "channel-beta");
        Directory.CreateDirectory(root);
        var gate = new object();
        var controller = new Controller();
        var client = Client(controller);

        // ---- two arrivals in one boot, and the cap
        var book = new ArrivalBook(root, "beta", 2);
        var poller = new ArrivalPoller(client, book, gate);
        controller.Body = Listing("beta", Row(0x21, 0x101, "beta"), Row(0x22, 0x102, "beta"), Row(0x23, 0x103, "beta"));
        var poll = poller.PollOnce();
        Check("lists-own-node-route", controller.LastUrl.EndsWith("/v1/nodes/beta/arrivals"), controller.LastUrl);
        Check("two-arrivals-start-in-one-boot", poll.Ok && poll.Listed == 3 && poll.Start.Count == 2 && Keys(poll.Start) == "21/101,22/102", Keys(poll.Start));
        Check("cap-holds-the-third", book.Busy == 2 && book.Cap == 2, "busy=" + book.Busy);
        var first = poll.Start[0];
        var marker = Path.Combine(book.Directory(first.Key), ArrivalBook.MarkerFile);
        Check("folder-claimed-before-start", File.Exists(marker) && File.ReadAllText(marker).Contains(first.AttemptKey), marker);
        Check("attempt-key-is-canonical", first.AttemptKey.StartsWith(ActivationGrant.AttemptSchema + ":" + Hex(1) + ":alpha:257:"), first.AttemptKey);

        // ---- duplicate key: listed again, listed twice
        poll = poller.PollOnce();
        Check("a-key-being-handled-never-starts-twice", poll.Ok && poll.Start.Count == 0, Keys(poll.Start));
        controller.Body = Listing("beta", Row(0x24, 0x104, "beta"), Row(0x24, 0x104, "beta"));
        book.Release(first.Key);
        poll = poller.PollOnce();
        Check("a-key-listed-twice-starts-once", poll.Start.Count == 1 && poll.Skipped == 1, "start=" + poll.Start.Count + " skipped=" + poll.Skipped);
        controller.Body = Listing("beta", Row(0x21, 0x101, "beta"));
        book.Release(poll.Start[0].Key);
        poll = poller.PollOnce();
        Check("a-settled-key-never-restarts-in-this-boot", poll.Start.Count == 0, Keys(poll.Start));
        controller.Body = Listing("beta", Row(0x21, 0x105, "beta"));
        poll = poller.PollOnce();
        Check("the-same-grid-with-a-new-attempt-is-a-new-arrival", poll.Start.Count == 1 && poll.Start[0].Attempt.EndsWith("105"), Keys(poll.Start));

        // ---- restart: an unfinished key resumes, a finished one never starts
        var secondKey = Hex(0x22) + "-" + Hex(0x102);
        File.WriteAllText(Path.Combine(book.Directory(first.Key), DestinationWorker.AcknowledgedFile), "{}");
        var restarted = new ArrivalBook(root, "beta", 2);
        var known = restarted.Known();
        var finished = known.Find(pair => pair.Key == first.Key);
        var unfinished = known.Find(pair => pair.Key == secondKey);
        Check("restart-knows-every-claimed-key", known.Count == 4, "known=" + known.Count);
        Check("restart-sees-the-finished-key", finished.Key == first.Key && finished.Value, null);
        Check("restart-resumes-the-unfinished-key", unfinished.Key == secondKey && !unfinished.Value && restarted.Resume(secondKey)
            && restarted.AttemptKeyOf(secondKey) != null && restarted.AttemptKeyOf(secondKey).EndsWith(":" + Hex(0x102)), restarted.AttemptKeyOf(secondKey));
        Check("restart-never-resumes-a-finished-key", !restarted.Resume(first.Key), null);
        var poller2 = new ArrivalPoller(client, restarted, gate);
        controller.Body = Listing("beta", Row(0x21, 0x101, "beta"), Row(0x22, 0x102, "beta"));
        poll = poller2.PollOnce();
        Check("listed-after-restart-a-finished-key-is-not-started", poll.Start.Count == 0 && restarted.Busy == 1, Keys(poll.Start) + " busy=" + restarted.Busy);

        // ---- marker conflict: a folder already claimed for something else
        var conflictBook = new ArrivalBook(Path.Combine(root, "..", "channel-conflict"), "beta", 2);
        var conflictKey = Hex(0x30) + "-" + Hex(0x130);
        Directory.CreateDirectory(conflictBook.Directory(conflictKey));
        File.WriteAllText(Path.Combine(conflictBook.Directory(conflictKey), ArrivalBook.MarkerFile), "{\"schema\":\"other\"}");
        controller.Body = Listing("beta", Row(0x30, 0x130, "beta"));
        poll = new ArrivalPoller(client, conflictBook, gate).PollOnce();
        Check("marker-conflict-refuses-and-frees-the-slot", poll.Start.Count == 0 && poll.Refused.Count == 1 && poll.Refused[0].Contains("marker-conflict") && conflictBook.Busy == 0,
            string.Join(";", poll.Refused.ToArray()));

        // ---- the wrong node
        var wrongBook = new ArrivalBook(Path.Combine(root, "..", "channel-wrong"), "beta", 2);
        var wrong = new ArrivalPoller(client, wrongBook, gate);
        controller.Body = Listing("alpha", Row(0x40, 0x140, "beta"));
        poll = wrong.PollOnce();
        Check("a-listing-for-another-node-is-not-used", !poll.Ok && poll.Detail == "listing-not-for-this-node" && poll.Start.Count == 0, poll.Detail);
        controller.Body = Listing("beta", Row(0x41, 0x141, "alpha"), Row(0x42, 0x142, "beta"));
        poll = wrong.PollOnce();
        Check("a-row-for-another-destination-is-skipped", poll.Ok && poll.Skipped == 1 && poll.Start.Count == 1 && poll.Start[0].LogicalGrid == Hex(0x42), Keys(poll.Start));
        controller.Status = 403;
        controller.Body = "{\"error\":\"forbidden\"}";
        poll = wrong.PollOnce();
        Check("forbidden-stops-polling", poll.Stop && !poll.Ok && poll.Start.Count == 0, "status=" + poll.Status);

        // ---- the Controller down, then up
        var downBook = new ArrivalBook(Path.Combine(root, "..", "channel-down"), "beta", 2);
        var down = new ArrivalPoller(client, downBook, gate);
        var random = new Random(7);
        controller.Status = 0;
        poll = down.PollOnce();
        var delay1 = downBook.NextDelay(poll.Ok, false, random);
        poll = down.PollOnce();
        var delay2 = downBook.NextDelay(poll.Ok, false, random);
        Check("controller-down-is-not-a-stop", !poll.Ok && !poll.Stop && poll.Start.Count == 0, "status=" + poll.Status);
        Check("controller-down-backs-off", delay1 >= 3200 && delay1 <= 4800 && delay2 >= 6400 && delay2 <= 9600, delay1 + "," + delay2);
        controller.Status = 503;
        poll = down.PollOnce();
        Check("controller-busy-is-not-a-stop", !poll.Ok && !poll.Stop, "status=" + poll.Status);
        controller.Status = 200;
        controller.Body = Listing("beta", Row(0x50, 0x150, "beta"));
        poll = down.PollOnce();
        var delay3 = downBook.NextDelay(poll.Ok, true, random);
        Check("controller-back-up-starts-the-arrival", poll.Ok && poll.Start.Count == 1, Keys(poll.Start));
        Check("back-up-polls-fast-again", downBook.Failures == 0 && delay3 >= 1600 && delay3 <= 2400, delay3.ToString());

        // ---- pacing
        var pace = new ArrivalBook(null, "beta", 2);
        var idleOk = true; var busyOk = true;
        for (var i = 0; i < 200; i++)
        {
            var idle = pace.NextDelay(true, false, random);
            var busy = pace.NextDelay(true, true, random);
            idleOk &= idle >= 8000 && idle <= 12000;
            busyOk &= busy >= 1600 && busy <= 2400;
        }
        Check("idle-polls-about-10s-with-jitter", idleOk, null);
        Check("busy-polls-about-2s-with-jitter", busyOk, null);
        var capped = new ArrivalBook(null, "beta", 2);
        for (var i = 0; i < 12; i++) capped.NextDelay(false, false, random);
        var longest = capped.NextDelay(false, false, random);
        Check("backoff-is-capped-at-60s", longest <= 72000 && longest >= 48000, longest.ToString());
        Check("cap-setting", ArrivalBook.ParseCap(null) == 2 && ArrivalBook.ParseCap("4") == 4 && ArrivalBook.ParseCap("0") == 2 && ArrivalBook.ParseCap("99") == 16 && ArrivalBook.ParseCap("x") == 2, null);
        Check("key-shape", ArrivalBook.ValidKey(first.Key) && !ArrivalBook.ValidKey("..") && !ArrivalBook.ValidKey(Hex(1) + "/" + Hex(2)), first.Key);

        Console.WriteLine("arrivals-tests passed=" + _passed + " failed=" + _failed);
        return _failed == 0 ? 0 : 1;
    }
}
