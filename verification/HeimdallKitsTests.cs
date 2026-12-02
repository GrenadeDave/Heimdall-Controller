using System;
using System.Collections.Generic;
using System.IO;
using Heimdall.Native.Commands;
using Heimdall.Native.Destination;

/// <summary>
/// Offline proof for L5-09 kits (KitClaimer, KitOutcomeBook, KitCatalog):
/// one frame applies all or nothing, a failed delivery refunds, a resend never
/// charges twice, and a crash before the world save leaves neither charge nor
/// items (the reconcile then releases the claim).
/// </summary>
internal static partial class CommandsTests
{
    /// <summary>A world with a saved copy: Save() keeps the state, Crash() reloads the last save.</summary>
    private sealed class FakeKitWorld : IKitWorld
    {
        public long Credits;
        public Dictionary<string, int> Items = new Dictionary<string, int>();
        public HashSet<string> Markers = new HashSet<string>();
        public bool Present = true;
        public string Problem;
        public int FailOnAdd = -1;
        public bool FailMarker;
        public int Adds;
        public int Debits;

        private long _savedCredits;
        private Dictionary<string, int> _savedItems = new Dictionary<string, int>();
        private HashSet<string> _savedMarkers = new HashSet<string>();

        public void Save()
        {
            _savedCredits = Credits;
            _savedItems = new Dictionary<string, int>(Items);
            _savedMarkers = new HashSet<string>(Markers);
        }

        public void Crash()
        {
            Credits = _savedCredits;
            Items = new Dictionary<string, int>(_savedItems);
            Markers = new HashSet<string>(_savedMarkers);
        }

        public int Count(string item)
        {
            int count;
            return Items.TryGetValue(item, out count) ? count : 0;
        }

        public bool HasMarker(string claimId) { return Markers.Contains(claimId); }

        public void SetMarker(string claimId, long nowUnixMs)
        {
            if (FailMarker)
            {
                throw new IOException("marker");
            }

            Markers.Add(claimId);
        }

        public bool PlayerPresent(ulong steamId) { return Present; }
        public long Balance(ulong steamId) { return Credits; }
        public string CheckItems(ulong steamId, IList<KitItem> items) { return Problem; }

        public bool ChangeBalance(ulong steamId, long delta)
        {
            if (Credits + delta < 0)
            {
                return false;
            }

            if (delta < 0)
            {
                Debits++;
            }

            Credits += delta;
            return true;
        }

        public void AddItem(ulong steamId, KitItem item)
        {
            if (Adds++ == FailOnAdd)
            {
                throw new InvalidOperationException("full");
            }

            Items[item.Item] = Count(item.Item) + item.Amount;
        }

        public void RemoveItem(ulong steamId, KitItem item)
        {
            Items[item.Item] = Count(item.Item) - item.Amount;
        }
    }

    private static List<KitItem> StarterItems()
    {
        return new List<KitItem>
        {
            new KitItem { Item = "Component/SteelPlate", Amount = 50 },
            new KitItem { Item = "Ingot/Iron", Amount = 100 }
        };
    }

    private const string ClaimA = "000000000000000000000000000000a1";
    private const string ClaimB = "000000000000000000000000000000b2";

    private static void KitRules(string scratch)
    {
        const ulong Ada = 76561198000000001;

        // Delivered: debit, every item, the marker.
        var world = new FakeKitWorld { Credits = 1000 };
        var result = KitClaimer.Apply(world, ClaimA, Ada, 250, StarterItems(), 1);
        Check("kits-apply-delivers", result.Delivered && result.Charged == 250 && world.Credits == 750 &&
                                     world.Count("Component/SteelPlate") == 50 && world.Count("Ingot/Iron") == 100 && world.HasMarker(ClaimA));

        // Spam / resend of the same claim: delivered again, never charged or given twice.
        for (var i = 0; i < 5; i++)
        {
            result = KitClaimer.Apply(world, ClaimA, Ada, 250, StarterItems(), 2);
        }

        Check("kits-resend-never-charges-twice", result.Delivered && result.Charged == 0 && world.Credits == 750 &&
                                                 world.Count("Component/SteelPlate") == 50 && world.Debits == 1);

        // Insufficient balance: nothing taken, nothing given.
        var poor = new FakeKitWorld { Credits = 100 };
        result = KitClaimer.Apply(poor, ClaimB, Ada, 250, StarterItems(), 3);
        Check("kits-insufficient-balance", result.State == "cancelled" && result.Reason == "insufficient-credits" &&
                                           poor.Credits == 100 && poor.Items.Count == 0 && !poor.HasMarker(ClaimB));

        // Absent player, no room, unknown item: checked before any debit.
        var absent = new FakeKitWorld { Credits = 1000, Present = false };
        result = KitClaimer.Apply(absent, ClaimB, Ada, 250, StarterItems(), 4);
        Check("kits-player-absent", result.Reason == "player-absent" && absent.Credits == 1000 && absent.Debits == 0);
        var full = new FakeKitWorld { Credits = 1000, Problem = "inventory-full" };
        result = KitClaimer.Apply(full, ClaimB, Ada, 250, StarterItems(), 5);
        Check("kits-inventory-full", result.Reason == "inventory-full" && full.Credits == 1000 && full.Debits == 0 && full.Items.Count == 0);

        // A failure between debit and the last item (same frame): items undone, credits refunded.
        var failing = new FakeKitWorld { Credits = 1000, FailOnAdd = 1 };
        result = KitClaimer.Apply(failing, ClaimB, Ada, 250, StarterItems(), 6);
        Check("kits-failed-add-refunds", result.State == "cancelled" && result.Reason == "delivery-failed-refunded" &&
                                         failing.Credits == 1000 && failing.Count("Component/SteelPlate") == 0 && !failing.HasMarker(ClaimB));
        var noMarker = new FakeKitWorld { Credits = 1000, FailMarker = true };
        result = KitClaimer.Apply(noMarker, ClaimB, Ada, 250, StarterItems(), 7);
        Check("kits-failed-marker-refunds", result.Reason == "delivery-failed-refunded" && noMarker.Credits == 1000 &&
                                            noMarker.Count("Ingot/Iron") == 0);

        // A crash between debit and deliver (or anywhere before the world save):
        // the reloaded world has neither the charge nor the items nor the marker,
        // so the reconcile cancels the open claim (or rolls back a delivered one).
        var crash = new FakeKitWorld { Credits = 1000 };
        crash.Save();
        KitClaimer.Apply(crash, ClaimA, Ada, 250, StarterItems(), 8);
        Check("kits-applied-before-crash", crash.Credits == 750 && crash.HasMarker(ClaimA));
        crash.Crash();
        var reserved = KitClaimer.Reconcile("reserved", crash.HasMarker(ClaimA));
        var delivered = KitClaimer.Reconcile("delivered", crash.HasMarker(ClaimA));
        Check("kits-crash-before-save-takes-nothing", crash.Credits == 1000 && crash.Items.Count == 0 &&
                                                      reserved.State == "cancelled" && reserved.Reason == "rolled-back" &&
                                                      delivered.State == "rolled-back");
        // Saved after the apply: the claim stands.
        KitClaimer.Apply(crash, ClaimA, Ada, 250, StarterItems(), 9);
        crash.Save();
        crash.Crash();
        Check("kits-saved-claim-stands", crash.Credits == 750 && KitClaimer.Reconcile("delivered", crash.HasMarker(ClaimA)) == null &&
                                         KitClaimer.Reconcile("reserved", crash.HasMarker(ClaimA)).State == "delivered");
        Check("kits-free-kit", KitClaimer.Apply(new FakeKitWorld(), ClaimB, Ada, 0, StarterItems(), 10).Delivered);

        // Items from the Controller's JSON: malformed entries dropped.
        var parsed = KitClaimer.Items(new object[]
        {
            new Dictionary<string, object> { { "item", "Ore/Stone" }, { "amount", 5 } },
            new Dictionary<string, object> { { "item", "Ore/Ice" }, { "amount", 0 } },
            new Dictionary<string, object> { { "amount", 3 } },
            "junk"
        });
        Check("kits-items-parsed", parsed.Count == 1 && parsed[0].Item == "Ore/Stone" && parsed[0].Amount == 5);

        // The outcome book survives a restart and never holds a duplicate.
        var path = Path.Combine(scratch, "kit-outcomes.json");
        var book = new KitOutcomeBook(path);
        book.Add(ClaimA, "delivered", null);
        book.Add(ClaimA, "delivered", null);
        book.Add(ClaimB, "cancelled", "insufficient-credits");
        var reloaded = new KitOutcomeBook(path);
        Check("kits-outcomes-persist", reloaded.Count == 2);
        reloaded.Remove(reloaded.Snapshot()[0]);
        Check("kits-outcomes-remove", new KitOutcomeBook(path).Count == 1);
        File.WriteAllText(path, "{torn");
        Check("kits-outcomes-torn-file", new KitOutcomeBook(path).Count == 0);

        // The panel snapshot: tiles from the sync, unaffordable from the node's balance.
        var catalog = new KitCatalog();
        Check("kits-snapshot-loading", (string)catalog.Snapshot("76561198000000001", 10, 5)["state"] == "loading");
        var tile = new Dictionary<string, object> { { "id", "starter" }, { "title", "Starter" }, { "state", "available" }, { "price", 250 } };
        var free = new Dictionary<string, object> { { "id", "free" }, { "title", "Free" }, { "state", "available" }, { "price", 0 } };
        var sync = new Dictionary<string, object>
        {
            { "catalogRevision", 7 },
            { "nowUnixMs", 1000000L },
            { "catalog", new object[] { new Dictionary<string, object> { { "id", "starter" }, { "revision", 2 }, { "items", new object[0] }, { "iconPng", Convert.ToBase64String(Png(64, 64)) } } } },
            { "players", new Dictionary<string, object> { { "76561198000000001", new Dictionary<string, object> { { "rank", "player" }, { "kits", new object[] { tile, free } } } } } }
        };
        catalog.Apply(sync, 2000000L);
        var snapshot = catalog.Snapshot("76561198000000001", 100, 2000500L);
        var kits = (List<object>)snapshot["kits"];
        Check("kits-snapshot-ready", (string)snapshot["state"] == "ready" && (long)snapshot["revision"] == 7 && kits.Count == 2 &&
                                     (long)snapshot["nowUnixMs"] == 1000500L);
        Check("kits-snapshot-unaffordable", (string)((Dictionary<string, object>)kits[0])["state"] == "unaffordable" &&
                                            (string)((Dictionary<string, object>)kits[1])["state"] == "available" &&
                                            (bool)((Dictionary<string, object>)kits[0])["hasIcon"]);
        Check("kits-snapshot-unknown-balance", (string)((Dictionary<string, object>)((List<object>)catalog.Snapshot("76561198000000001", -1, 1)["kits"])[0])["state"] == "available");
        // A sync without a catalog keeps the cached icons.
        catalog.Apply(new Dictionary<string, object> { { "catalogRevision", 7 }, { "catalog", null } }, 3000000L);
        Check("kits-icon-cached", catalog.Icon("starter") != null && catalog.Icon("starter").Length == Png(64, 64).Length && catalog.Icon("none") == null);
        Check("kits-icon-rules", KitCatalog.ValidPng(Png(64, 64)) && !KitCatalog.ValidPng(Png(65, 10)) && !KitCatalog.ValidPng(Png(0, 10)) &&
                                 !KitCatalog.ValidPng(new byte[40]) && KitCatalog.DecodeIcon("!!") == null &&
                                 KitCatalog.DecodeIcon(Convert.ToBase64String(new byte[17000])) == null);
        catalog.Forget(new HashSet<string>());
        Check("kits-forget-offline", !catalog.Knows("76561198000000001"));

        // The commands: !kits / !kit, and the reserved plugin words.
        ParsedCommand command;
        string error;
        Check("kits-parse-claim", CommandParser.TryParse("!kit claim starter 3", null, out command, out error) &&
                                  command.Name == "kits.claim" && command.Args.Length == 2 && command.Args[0] == "starter");
        Check("kits-parse-list", CommandParser.TryParse("!kits list", null, out command, out error) && command.Name == "kits.list");
        Check("kits-parse-bare", !CommandParser.TryParse("!kits", null, out command, out error) && error.Contains("!kits claim"));
        Check("kits-invoke-chat-text", CommandParser.TryParse(InvokeBroker.ChatText("kits.claim", new[] { "starter", "2" }), null, out command, out error) &&
                                       command.Name == "kits.claim" && command.Args[1] == "2");
        KitWorker(scratch);
        Check("kits-words-reserved", Heimdall.Sdk.Wire.SdkWire.ReservedPlugin("kits") && Heimdall.Sdk.Wire.SdkWire.ReservedPlugin("kit"));
    }

    private static void KitWorker(string scratch)
    {
        var transport = new Scripted();
        var outcomes = 0;
        transport.Answer = delegate(string method, string url, string body)
        {
            if (url.EndsWith("/v1/kits/claims"))
            {
                return new BridgeResponse { Status = 201, Body = "{\"state\":\"reserved\",\"claim\":{\"claimId\":\"" + ClaimA + "\",\"price\":250,\"items\":[{\"item\":\"Ore/Stone\",\"amount\":5}]}}" };
            }

            if (url.Contains("/outcome"))
            {
                // The first pass gets no answer (every retry fails): the entry stays for the next pass.
                return outcomes++ < 3 ? new BridgeResponse { Status = 503, Body = "{\"error\":\"store-timeout\"}" } : Ok("{\"replayed\":false}");
            }

            if (url.EndsWith("/v1/kits/sync"))
            {
                return Ok("{\"catalogRevision\":3,\"nowUnixMs\":10,\"catalog\":[],\"players\":{\"76561198000000001\":{\"rank\":\"player\",\"kits\":[{\"id\":\"starter\",\"state\":\"cooldown\"}]}}}");
            }

            if (url.EndsWith("/v1/kits/reconcile"))
            {
                return Ok("{\"claims\":[{\"claimId\":\"" + ClaimB + "\",\"state\":\"reserved\"}]}");
            }

            return new BridgeResponse { Status = 404, Body = "{\"error\":\"not-scripted\"}" };
        };
        var worker = new CommandWorker(Credential("http://127.0.0.1:27452"), transport, null);
        worker.KitOutcomes = new KitOutcomeBook(Path.Combine(scratch, "kit-worker-outcomes.json"));
        // Idle: no players, nothing asked for, no traffic.
        worker.Step(Environment.TickCount);
        Check("kits-worker-idle", !transport.Requests.Exists(r => r.Contains("/v1/kits/")), string.Join(" | ", transport.Requests.ToArray()));
        var job = Job("76561198000000001", "!kits claim starter 2", null);
        Check("kits-worker-reserve-queued", worker.TrySubmitKitReserve(new KitReserveJob { Verdict = new CommandVerdict { Job = job, Allowed = true }, KitId = "starter", KitRevision = 2 }));
        worker.RequestKitReconcile();
        worker.SetKitPlayers(new[] { "76561198000000001" }, true);
        worker.Step(Environment.TickCount);
        KitReserveReply reply;
        IDictionary<string, object> reconciled;
        Check("kits-worker-reserved", worker.TryTakeKitReply(out reply) && reply.State == "reserved" && KitJson.Text(reply.Claim, "claimId") == ClaimA);
        Check("kits-worker-reserve-body", transport.Requests.Exists(r => r.Contains("/v1/kits/claims") && r.Contains("\"requestId\":\"" + job.RequestId + "\"") && r.Contains("\"kitRevision\":2")));
        Check("kits-worker-reconciled", worker.TryTakeReconciled(out reconciled) && KitJson.Text(reconciled, "claimId") == ClaimB);
        Check("kits-worker-synced", worker.Kits.Revision == 3 && worker.Kits.Knows("76561198000000001"));
        worker.QueueKitOutcome(ClaimA, "delivered", null);
        worker.Step(Environment.TickCount);
        Check("kits-worker-outcome-kept-when-uncertain", worker.KitOutcomes.Count == 1);
        worker.Step(Environment.TickCount);
        Check("kits-worker-outcome-posted", worker.KitOutcomes.Count == 0 && outcomes >= 4);
        worker.Dispose();
    }

    /// <summary>A PNG header with this IHDR size (enough for the size checks).</summary>
    private static byte[] Png(int width, int height)
    {
        var bytes = new byte[64];
        var head = new byte[] { 137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, (byte)'I', (byte)'H', (byte)'D', (byte)'R' };
        Array.Copy(head, bytes, head.Length);
        bytes[16] = (byte)(width >> 24); bytes[17] = (byte)(width >> 16); bytes[18] = (byte)(width >> 8); bytes[19] = (byte)width;
        bytes[20] = (byte)(height >> 24); bytes[21] = (byte)(height >> 16); bytes[22] = (byte)(height >> 8); bytes[23] = (byte)height;
        return bytes;
    }
}
