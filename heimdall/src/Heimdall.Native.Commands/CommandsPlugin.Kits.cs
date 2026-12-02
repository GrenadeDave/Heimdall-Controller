using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using Sandbox.Definitions;
using Sandbox.Game;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Character;
using Sandbox.Game.GameSystems.BankingAndCurrency;
using Sandbox.Game.World;
using Sandbox.ModAPI;
using VRage;
using VRage.Game;
using VRage.Game.Entity;
using VRage.ObjectBuilders;

namespace Heimdall.Native.Commands
{
    /// <summary>
    /// L5-09: kits, game side (COMMANDS.md section 17). <c>!kits claim</c>
    /// (from chat or the player panel's invoke) is authorized and audited like
    /// any command; then the Controller reserves the claim, this tick applies
    /// it in one frame (<see cref="KitClaimer"/>), and the outcome goes back.
    ///
    /// Slots for the player panel (Heimdall.Native.Panel, L7):
    /// <c>heimdall.kits.v1.catalog</c> = <c>Func&lt;string, IDictionary&lt;string, object&gt;&gt;</c>
    /// (Steam ID to snapshot) and <c>heimdall.kits.v1.thumb</c> =
    /// <c>Func&lt;string, byte[]&gt;</c> (kit ID to a PNG of at most 64x64 and 16 KiB).
    /// Both are read on the game thread and never block.
    /// </summary>
    public sealed partial class CommandsPlugin
    {
        public const string KitCatalogSlot = "heimdall.kits.v1.catalog";
        public const string KitThumbSlot = "heimdall.kits.v1.thumb";
        /// <summary>L5-15 (L9-02 #4): markers are pruned at load and then every hour, not only at load.</summary>
        private const long KitMarkerPruneMs = 3600000L;

        private Func<string, IDictionary<string, object>> _kitCatalog;
        private Func<string, byte[]> _kitThumb;
        private readonly Dictionary<string, KitReserveJob> _kitOpen = new Dictionary<string, KitReserveJob>(StringComparer.Ordinal);
        private readonly HashSet<string> _kitPlayersSeen = new HashSet<string>(StringComparer.Ordinal);
        private DateTime _nextKitPlayers = DateTime.MinValue;
        private long _kitMarkersPrunedAt = long.MinValue;
        private bool _kitMarkersReported;

        /// <summary>Lab only: a scripted Steam ID stands for an identity and a block's inventory.</summary>
        private readonly Dictionary<ulong, KeyValuePair<long, long>> _kitLab = new Dictionary<ulong, KeyValuePair<long, long>>();

        private void InstallKits(string bridgePath)
        {
            var directory = Path.GetDirectoryName(Path.GetFullPath(bridgePath ?? ".")) ?? ".";
            _worker.KitOutcomes = new KitOutcomeBook(Path.Combine(directory, "kit-outcomes.json"));
            _worker.Outbox = new Outbox(Path.Combine(directory, "commands-outbox.json"));
            _kitCatalog = KitSnapshot;
            _kitThumb = _worker.Kits.Icon;
            AppDomain.CurrentDomain.SetData(KitCatalogSlot, _kitCatalog);
            AppDomain.CurrentDomain.SetData(KitThumbSlot, _kitThumb);
            _worker.RequestKitReconcile();
        }

        private void UninstallKits()
        {
            var domain = AppDomain.CurrentDomain;
            if (_kitCatalog != null && ReferenceEquals(domain.GetData(KitCatalogSlot), _kitCatalog))
            {
                domain.SetData(KitCatalogSlot, null);
            }

            if (_kitThumb != null && ReferenceEquals(domain.GetData(KitThumbSlot), _kitThumb))
            {
                domain.SetData(KitThumbSlot, null);
            }

            _kitCatalog = null;
            _kitThumb = null;
        }

        private IDictionary<string, object> KitSnapshot(string steamId)
        {
            ulong steam;
            if (_worker == null || !ulong.TryParse(steamId, NumberStyles.None, CultureInfo.InvariantCulture, out steam) || steam == 0)
            {
                return null;
            }

            if (!_worker.Kits.Knows(steamId))
            {
                // First look: sync this player at once.
                _nextKitPlayers = DateTime.MinValue;
            }

            long balance = -1;
            try
            {
                var world = new KeenKitWorld(this);
                balance = world.Identity(steam) != 0 ? world.Balance(steam) : -1;
            }
            catch (Exception)
            {
                balance = -1;
            }

            return _worker.Kits.Snapshot(steamId, balance, UnixNowMs());
        }

        /// <summary>On the tick: player list, reserve replies, reconcile, marker pruning.</summary>
        private void KitTick()
        {
            if (_worker == null || MySession.Static == null)
            {
                return;
            }

            var now = DateTime.UtcNow;
            if (now >= _nextKitPlayers)
            {
                _nextKitPlayers = now.AddSeconds(5);
                var online = new List<string>();
                foreach (var player in MySession.Static.Players.GetOnlinePlayers())
                {
                    if (player != null && player.Id.SteamId != 0 && online.Count < 256)
                    {
                        online.Add(player.Id.SteamId.ToString(CultureInfo.InvariantCulture));
                    }
                }

                foreach (var lab in _kitLab.Keys)
                {
                    online.Add(lab.ToString(CultureInfo.InvariantCulture));
                }

                var changed = online.Count != _kitPlayersSeen.Count || online.Exists(id => !_kitPlayersSeen.Contains(id));
                _kitPlayersSeen.Clear();
                foreach (var id in online)
                {
                    _kitPlayersSeen.Add(id);
                }

                _worker.SetKitPlayers(online.ToArray(), changed);
                _worker.Kits.Forget(_kitPlayersSeen);
            }

            var nowUnix = UnixNowMs();
            if (_kitMarkersPrunedAt == long.MinValue || nowUnix - _kitMarkersPrunedAt >= KitMarkerPruneMs || nowUnix < _kitMarkersPrunedAt)
            {
                _kitMarkersPrunedAt = nowUnix;
                Guard("kit-markers", PruneKitMarkers);
            }

            KitReserveReply reply;
            var taken = 0;
            while (taken++ < 8 && _worker.TryTakeKitReply(out reply))
            {
                var current = reply;
                Guard("kit-claim", delegate { KitReserved(current); });
            }

            IDictionary<string, object> claim;
            taken = 0;
            while (taken++ < 16 && _worker.TryTakeReconciled(out claim))
            {
                var current = claim;
                Guard("kit-reconcile", delegate { KitReconcile(current); });
            }
        }

        // ---- the commands --------------------------------------------------------

        private bool KitsList(CommandJob job, out string text, out string detail)
        {
            var tiles = _worker.Kits.Tiles(job.Actor);
            var lines = new StringBuilder();
            var shown = 0;
            foreach (var tile in tiles)
            {
                var state = KitJson.Text(tile, "state");
                if (state != "available")
                {
                    continue;
                }

                object price;
                tile.TryGetValue("price", out price);
                lines.Append(shown == 0 ? string.Empty : "\n").Append(KitJson.Text(tile, "id")).Append(": ").Append(KitJson.Text(tile, "title"));
                var credits = KitJson.Long(price, 0);
                if (credits > 0)
                {
                    lines.Append(" (").Append(credits.ToString("N0", CultureInfo.InvariantCulture)).Append(" credits)");
                }

                shown++;
            }

            text = shown == 0
                ? "No kits to claim right now. The Heimdall panel shows every kit, with when each opens."
                : "Kits you can claim (!kits claim <id>):\n" + lines;
            detail = "listed=" + shown.ToString(CultureInfo.InvariantCulture);
            return true;
        }

        private void KitClaimStart(CommandVerdict verdict)
        {
            var job = verdict.Job;
            var args = job.Command.Args;
            var kitId = args.Length > 0 ? args[0].ToLowerInvariant() : string.Empty;
            long revision = 0;
            if (args.Length > 1 && (!long.TryParse(args[1], NumberStyles.None, CultureInfo.InvariantCulture, out revision) || revision < 1))
            {
                KitDone(job, false, "invalid-revision", "The kit revision must be a whole number.");
                return;
            }

            if (job.ActorSteamId == 0)
            {
                KitDone(job, false, "console-cannot-claim", "Only a player can claim a kit.");
                return;
            }

            var request = new KitReserveJob { Verdict = verdict, KitId = kitId, KitRevision = revision };
            if (!_worker.TrySubmitKitReserve(request))
            {
                KitDone(job, false, "busy", "The server is busy; try again.");
                return;
            }

            _kitOpen[job.RequestId] = request;
        }

        private void KitReserved(KitReserveReply reply)
        {
            var job = reply.Request.Verdict.Job;
            _kitOpen.Remove(job.RequestId);
            if (reply.State == "refused")
            {
                KitDone(job, false, reply.Reason ?? "refused", KitRefusalText(reply.Request.KitId, reply.Reason, reply.NextClaimAtUnixMs));
                return;
            }

            if (reply.State != "reserved" || reply.Claim == null)
            {
                KitDone(job, false, reply.Reason ?? "controller-error",
                    "The kit could not be claimed (" + (reply.Reason ?? "controller-error") + "). Nothing was charged.");
                return;
            }

            var claimId = KitJson.Text(reply.Claim, "claimId") ?? job.RequestId;
            object priceValue, itemsValue;
            reply.Claim.TryGetValue("price", out priceValue);
            reply.Claim.TryGetValue("items", out itemsValue);
            var price = KitJson.Long(priceValue, -1);
            var items = KitClaimer.Items(itemsValue);
            var world = new KeenKitWorld(this);
            var result = items.Count == 0
                ? new KitApplyResult { State = "cancelled", Reason = "unknown-item" }
                : KitClaimer.Apply(world, claimId, job.ActorSteamId, price, items, UnixNowMs());
            _worker.QueueKitOutcome(claimId, result.State, result.Reason);
            _worker.Report("kits-applied", "claim", claimId, "actor", job.Actor, "kit", reply.Request.KitId, "state", result.State,
                "reason", result.Reason ?? string.Empty, "charged", result.Charged.ToString(CultureInfo.InvariantCulture));
            if (result.Delivered)
            {
                var text = "Claimed " + KitTitle(job.Actor, reply.Request.KitId) + ": " + DescribeItems(items) + "." +
                           (result.Charged > 0 ? " " + result.Charged.ToString("N0", CultureInfo.InvariantCulture) + " credits taken." : string.Empty);
                KitDone(job, true, "delivered;claim=" + claimId + ";charged=" + result.Charged.ToString(CultureInfo.InvariantCulture), text);
                return;
            }

            KitDone(job, false, result.Reason, KitRefusalText(reply.Request.KitId, result.Reason, 0) + " Nothing was charged.");
        }

        private void KitDone(CommandJob job, bool ok, string reason, string text)
        {
            _worker.ReportOutcome(job, ok, Truncate(reason ?? (ok ? "ok" : "failed"), 200));
            _invokes.Mark(job.RequestId, ok ? "ok" : "failed", ok ? string.Empty : (reason ?? "failed"), null);
            Send(job.ActorSteamId, job.RequestId, text);
        }

        private static string Truncate(string text, int max)
        {
            return CommandWorker.Truncate(text, max);
        }

        private string KitTitle(string actor, string kitId)
        {
            foreach (var tile in _worker.Kits.Tiles(actor))
            {
                if (KitJson.Text(tile, "id") == kitId)
                {
                    return KitJson.Text(tile, "title") ?? kitId;
                }
            }

            return kitId;
        }

        private static string DescribeItems(IList<KitItem> items)
        {
            var parts = new List<string>();
            foreach (var item in items)
            {
                var slash = item.Item.IndexOf('/');
                parts.Add(item.Amount.ToString(CultureInfo.InvariantCulture) + " x " + (slash >= 0 ? item.Item.Substring(slash + 1) : item.Item));
            }

            return string.Join(", ", parts.ToArray());
        }

        private static string KitRefusalText(string kitId, string reason, long nextAtUnixMs)
        {
            switch (reason)
            {
                case "unknown-kit":
                    return "There is no kit '" + kitId + "'.";
                case "kit-changed":
                    return "That kit just changed. Look at it again, then claim.";
                case "not-in-season":
                    return "That kit is not available now.";
                case "not-yet-open":
                    return "That kit is coming soon, not open yet.";
                case "rank-too-low":
                    return "Your rank can't claim that kit.";
                case "claim-pending":
                    return "Your last claim of that kit is still being delivered.";
                case "already-claimed":
                    return "You have already claimed that kit.";
                case "cooldown":
                    if (nextAtUnixMs > 0)
                    {
                        var wait = Math.Max(1, (nextAtUnixMs - DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() + 59999) / 60000);
                        return "You can claim that kit again in " + wait.ToString(CultureInfo.InvariantCulture) + " min.";
                    }

                    return "That kit is on cooldown for you.";
                case "insufficient-credits":
                    return "You don't have enough credits for that kit.";
                case "inventory-full":
                    return "Your inventory has no room for that kit.";
                case "player-absent":
                    return "You need to be in the world (not dead or respawning) to receive a kit.";
                case "unknown-item":
                    return "That kit holds an item this server doesn't have.";
                case "delivery-failed-refunded":
                    return "The kit could not be delivered and your credits were refunded.";
                default:
                    return "The kit could not be claimed (" + (reason ?? "refused") + ").";
            }
        }

        private void KitReconcile(IDictionary<string, object> claim)
        {
            var claimId = KitJson.Text(claim, "claimId");
            var state = KitJson.Text(claim, "state");
            if (claimId == null || claimId.Length != 32)
            {
                return;
            }

            // L5-14: a claim whose reserve reply this node is still handling is not
            // stale; its apply (on this same thread) settles it.
            if (_kitOpen.ContainsKey(claimId))
            {
                _worker.Report("kits-reconciled", "claim", claimId, "was", state ?? string.Empty, "now", "in-flight");
                return;
            }

            object staleValue;
            var stale = claim.TryGetValue("stale", out staleValue) && staleValue is bool && (bool)staleValue;
            var world = new KeenKitWorld(this);
            var marker = world.HasMarker(claimId);
            var result = KitClaimer.Reconcile(state, marker, stale);
            _worker.Report("kits-reconciled", "claim", claimId, "was", state ?? string.Empty, "marker", marker ? "true" : "false",
                "stale", stale ? "true" : "false", "now", result == null ? "unchanged" : result.State);
            if (result != null)
            {
                _worker.QueueKitOutcome(claimId, result.State, result.State == "rolled-back" ? null : result.Reason);
            }
        }

        private void PruneKitMarkers()
        {
            var variables = MyAPIUtilities.Static != null ? MyAPIUtilities.Static.Variables : null;
            if (variables == null)
            {
                return;
            }

            // L5-15: bounded by age (7 days) and by count (KitClaimer.MaxMarkers), engine-free.
            int overCap;
            var old = KitClaimer.MarkersToPrune(variables, UnixNowMs(), KitClaimer.MarkerMaxAgeMs, KitClaimer.MaxMarkers, out overCap);
            foreach (var key in old)
            {
                variables.Remove(key);
            }

            if (old.Count > 0 || overCap > 0 || !_kitMarkersReported)
            {
                // L9-03: over the cap means more claims in 72 h than the cap; kept, never pruned early.
                _kitMarkersReported = true;
                _worker.Report("kits-markers", "pruned", old.Count.ToString(CultureInfo.InvariantCulture),
                    "overCap", overCap.ToString(CultureInfo.InvariantCulture));
            }
        }

        // ---- lab verbs (HEIMDALL_COMMANDS_LAB_INJECT only) -------------------------

        internal void LabKits(string text)
        {
            var words = (text ?? string.Empty).Split(new[] { ' ' }, StringSplitOptions.RemoveEmptyEntries);
            var result = new List<string> { "verb", words.Length > 0 ? words[0] : string.Empty };
            try
            {
                var world = new KeenKitWorld(this);
                switch (words.Length > 0 ? words[0] : string.Empty)
                {
                    case "bind":
                    {
                        // bind <steam> <name> <blockId>: a scripted player whose "inventory" is that block's.
                        var steam = ulong.Parse(words[1], CultureInfo.InvariantCulture);
                        var block = long.Parse(words[3], CultureInfo.InvariantCulture);
                        long identity;
                        if (!_labIdentities.TryGetValue(words[2], out identity))
                        {
                            // After a restart the saved identity (and its bank account) is reused by name.
                            foreach (var known in MySession.Static.Players.GetAllIdentities())
                            {
                                if (known != null && known.DisplayName == words[2])
                                {
                                    identity = known.IdentityId;
                                }
                            }

                            if (identity == 0)
                            {
                                identity = MySession.Static.Players.CreateNewIdentity(words[2], null, null, false, false).IdentityId;
                            }

                            _labIdentities[words[2]] = identity;
                        }

                        MyAccountInfo account;
                        if (MyBankingSystem.Static != null && !MyBankingSystem.Static.TryGetAccountInfo(identity, out account))
                        {
                            MyBankingSystem.Static.CreateAccount(identity, 0);
                        }

                        _kitLab[steam] = new KeyValuePair<long, long>(identity, block);
                        _nextKitPlayers = DateTime.MinValue;
                        result.Add("identity");
                        result.Add(identity.ToString(CultureInfo.InvariantCulture));
                        result.Add("inventory");
                        result.Add(world.InventoryOf(steam) != null ? "found" : "missing");
                        break;
                    }
                    case "fund":
                    {
                        var steam = ulong.Parse(words[1], CultureInfo.InvariantCulture);
                        var delta = long.Parse(words[2], CultureInfo.InvariantCulture) - world.Balance(steam);
                        result.Add("changed");
                        result.Add(world.ChangeBalance(steam, delta) ? "true" : "false");
                        break;
                    }
                    case "state":
                    {
                        var steam = ulong.Parse(words[1], CultureInfo.InvariantCulture);
                        result.Add("balance");
                        result.Add(world.Balance(steam).ToString(CultureInfo.InvariantCulture));
                        var inventory = world.InventoryOf(steam);
                        for (var i = 2; i < words.Length; i++)
                        {
                            MyDefinitionId id;
                            result.Add("item:" + words[i]);
                            result.Add(inventory != null && KeenKitWorld.TryItem(words[i], out id)
                                ? ((double)inventory.GetItemAmount(id)).ToString(CultureInfo.InvariantCulture)
                                : "unknown");
                        }

                        break;
                    }
                    case "marker":
                        result.Add("marker");
                        result.Add(world.HasMarker(words[1]) ? "true" : "false");
                        break;
                    case "snapshot":
                    {
                        var snapshot = KitSnapshot(words[1]);
                        result.Add("snapshot");
                        result.Add(snapshot == null ? "null" : new System.Web.Script.Serialization.JavaScriptSerializer().Serialize(snapshot));
                        break;
                    }
                    case "thumb":
                    {
                        var icon = _kitThumb != null ? _kitThumb(words[1]) : null;
                        result.Add("bytes");
                        result.Add(icon == null ? "null" : icon.Length.ToString(CultureInfo.InvariantCulture));
                        break;
                    }
                    case "containers":
                    {
                        // Up to 6 blocks with an empty-enough inventory, as stand-ins for players' inventories.
                        var found = new List<string>();
                        foreach (var entity in MyEntities.GetEntities())
                        {
                            var grid = entity as MyCubeGrid;
                            if (grid == null || found.Count >= 6)
                            {
                                continue;
                            }

                            foreach (var block in grid.GetFatBlocks())
                            {
                                if (found.Count < 6 && block.HasInventory && block.InventoryCount > 0)
                                {
                                    var inventory = MyEntityExtensions.GetInventory(block, 0);
                                    MyDefinitionId plate, iron, stone;
                                    // A general store: takes plates, ingots and ore (not a refinery or generator input).
                                    if (inventory != null && (double)inventory.MaxVolume >= 0.5 && (double)inventory.CurrentVolume < 0.5 * (double)inventory.MaxVolume &&
                                        KeenKitWorld.TryItem("Component/SteelPlate", out plate) && inventory.CanItemsBeAdded(1, plate) &&
                                        KeenKitWorld.TryItem("Ingot/Iron", out iron) && inventory.CanItemsBeAdded(1, iron) &&
                                        KeenKitWorld.TryItem("Ore/Stone", out stone) && inventory.CanItemsBeAdded(1, stone))
                                    {
                                        found.Add(block.EntityId.ToString(CultureInfo.InvariantCulture) + ":" + ((double)inventory.MaxVolume).ToString("0.###", CultureInfo.InvariantCulture));
                                    }
                                }
                            }
                        }

                        result.Add("containers");
                        result.Add(string.Join(",", found.ToArray()));
                        break;
                    }
                    case "resync":
                        _nextKitPlayers = DateTime.MinValue;
                        _worker.SetKitPlayers(new string[0], true);
                        result.Add("queued");
                        result.Add("true");
                        break;
                    default:
                        result.Add("error");
                        result.Add("unknown-verb");
                        break;
                }
            }
            catch (Exception error)
            {
                result.Add("error");
                result.Add(error.GetType().Name + " " + CommandWorker.Truncate(error.Message, 200));
            }

            _worker.Report("lab-kits", result.ToArray());
        }

        /// <summary>The real world: Keen's banking, the character's inventory, script variables.</summary>
        private sealed class KeenKitWorld : IKitWorld
        {
            private readonly CommandsPlugin _plugin;

            public KeenKitWorld(CommandsPlugin plugin)
            {
                _plugin = plugin;
            }

            public long Identity(ulong steamId)
            {
                KeyValuePair<long, long> lab;
                if (_plugin._kitLab.TryGetValue(steamId, out lab))
                {
                    return lab.Key;
                }

                return MySession.Static.Players.TryGetIdentityId(steamId, 0);
            }

            public MyInventory InventoryOf(ulong steamId)
            {
                KeyValuePair<long, long> lab;
                if (_plugin._kitLab.TryGetValue(steamId, out lab))
                {
                    MyEntity entity;
                    return MyEntities.TryGetEntityById(lab.Value, out entity) && entity.HasInventory ? MyEntityExtensions.GetInventory(entity, 0) : null;
                }

                var character = CharacterOf(steamId);
                return character != null && !character.IsDead ? MyEntityExtensions.GetInventory(character, 0) : null;
            }

            public static bool TryItem(string item, out MyDefinitionId id)
            {
                id = default(MyDefinitionId);
                var slash = item.IndexOf('/');
                MyPhysicalItemDefinition definition;
                return slash > 0 && slash < item.Length - 1 &&
                       MyDefinitionId.TryParse("MyObjectBuilder_" + item.Substring(0, slash), item.Substring(slash + 1), out id) &&
                       MyDefinitionManager.Static.TryGetPhysicalItemDefinition(id, out definition);
            }

            public bool HasMarker(string claimId)
            {
                string value;
                return MyAPIGateway.Utilities.GetVariable(KitClaimer.MarkerPrefix + claimId, out value) && !string.IsNullOrEmpty(value);
            }

            public void SetMarker(string claimId, long nowUnixMs)
            {
                MyAPIGateway.Utilities.SetVariable(KitClaimer.MarkerPrefix + claimId, nowUnixMs.ToString(CultureInfo.InvariantCulture));
            }

            public bool PlayerPresent(ulong steamId)
            {
                return Identity(steamId) != 0 && InventoryOf(steamId) != null;
            }

            public long Balance(ulong steamId)
            {
                var identity = Identity(steamId);
                return identity != 0 ? MyBankingSystem.GetBalance(identity) : 0;
            }

            public string CheckItems(ulong steamId, IList<KitItem> items)
            {
                var inventory = InventoryOf(steamId);
                if (inventory == null)
                {
                    return "player-absent";
                }

                var volume = MyFixedPoint.Zero;
                foreach (var item in items)
                {
                    MyDefinitionId id;
                    MyPhysicalItemDefinition definition;
                    if (!TryItem(item.Item, out id) || !MyDefinitionManager.Static.TryGetPhysicalItemDefinition(id, out definition))
                    {
                        return "unknown-item";
                    }

                    if (!inventory.CanItemsBeAdded(item.Amount, id))
                    {
                        return "inventory-full";
                    }

                    volume += (MyFixedPoint)(definition.Volume * item.Amount);
                }

                return inventory.CurrentVolume + volume > inventory.MaxVolume ? "inventory-full" : null;
            }

            public bool ChangeBalance(ulong steamId, long delta)
            {
                var identity = Identity(steamId);
                return identity != 0 && (delta == 0 || MyBankingSystem.ChangeBalance(identity, delta));
            }

            public void AddItem(ulong steamId, KitItem item)
            {
                MyDefinitionId id;
                if (!TryItem(item.Item, out id))
                {
                    throw new InvalidOperationException("unknown-item");
                }

                var builder = MyObjectBuilderSerializer.CreateNewObject(id) as MyObjectBuilder_PhysicalObject;
                var inventory = InventoryOf(steamId);
                if (builder == null || inventory == null)
                {
                    throw new InvalidOperationException("not-physical");
                }

                inventory.AddItems(item.Amount, builder);
            }

            public void RemoveItem(ulong steamId, KitItem item)
            {
                MyDefinitionId id;
                var inventory = InventoryOf(steamId);
                if (inventory != null && TryItem(item.Item, out id))
                {
                    inventory.RemoveItemsOfType(item.Amount, id);
                }
            }
        }
    }
}
