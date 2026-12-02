using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Commands
{
    /// <summary>One stack of a kit: Keen's definition ID without <c>MyObjectBuilder_</c>.</summary>
    public sealed class KitItem
    {
        public string Item;
        public int Amount;
    }

    /// <summary>
    /// L5-09: the world a claim is applied to (the player's credits and
    /// inventory, and the claim markers saved with the world). The game glue
    /// implements it on the game thread; the offline suite fakes it.
    /// </summary>
    public interface IKitWorld
    {
        bool HasMarker(string claimId);
        void SetMarker(string claimId, long nowUnixMs);
        bool PlayerPresent(ulong steamId);
        long Balance(ulong steamId);
        /// <summary>null when every item exists and fits; otherwise a cancel reason.</summary>
        string CheckItems(ulong steamId, IList<KitItem> items);
        bool ChangeBalance(ulong steamId, long delta);
        void AddItem(ulong steamId, KitItem item);
        void RemoveItem(ulong steamId, KitItem item);
    }

    public sealed class KitApplyResult
    {
        public string State;
        public string Reason;
        public long Charged;

        public bool Delivered
        {
            get { return State == "delivered"; }
        }
    }

    /// <summary>
    /// L5-09 (COMMANDS.md section 17): applying one reserved claim, and
    /// reconciling claims after a restart. Engine-free.
    ///
    /// <para>Apply runs in one game frame: check, debit, add every item, set
    /// the marker. All of it is in memory together, so a world save holds all
    /// of it or none of it. A failed add (or marker) undoes the items already
    /// added and refunds the debit in the same frame. A claim whose marker is
    /// already there is delivered again without a second charge.</para>
    /// </summary>
    public static class KitClaimer
    {
        public const string MarkerPrefix = "heimdall.kit.";

        /// <summary>A marker older than this is pruned (its claim settled long ago).</summary>
        public const long MarkerMaxAgeMs = 7 * 86400000L;

        /// <summary>L5-15 (L9-02 #4): at most this many markers are kept, whatever their age.</summary>
        public const int MaxMarkers = 4096;

        /// <summary>
        /// The count bound never removes a marker younger than this. After a restart the
        /// Controller lists this node's delivered claims from other sessions for 48 hours
        /// (<c>RECONCILE_WINDOW_MS</c>), and a delivered claim with no marker reconciles to
        /// <c>rolled-back</c>: released, so the kit could be claimed again (L9-03 HIGH). 72
        /// hours keeps a margin over that window. Before: 1 hour.
        /// </summary>
        public const long MarkerMinKeepMs = 72 * 3600000L;

        /// <summary>
        /// L5-15 (L9-02 #4): the kit markers to remove from the world's variables. Every
        /// marker older than <paramref name="maxAgeMs"/>; then, while more than
        /// <paramref name="maxCount"/> remain, the oldest, but never one younger than
        /// <see cref="MarkerMinKeepMs"/> (72 h): the cap is soft, and the count may grow
        /// past it on a busy server. Other variables, and markers whose value isn't a time
        /// we wrote, are left alone.
        /// </summary>
        public static List<string> MarkersToPrune(IEnumerable<KeyValuePair<string, object>> variables, long nowUnixMs, long maxAgeMs, int maxCount)
        {
            int overCap;
            return MarkersToPrune(variables, nowUnixMs, maxAgeMs, maxCount, out overCap);
        }

        /// <summary>
        /// As above; <paramref name="overCap"/> is how many markers stay above the count cap
        /// because every one left is younger than <see cref="MarkerMinKeepMs"/>.
        /// </summary>
        public static List<string> MarkersToPrune(IEnumerable<KeyValuePair<string, object>> variables, long nowUnixMs, long maxAgeMs, int maxCount, out int overCap)
        {
            overCap = 0;
            var prune = new List<string>();
            var kept = new List<KeyValuePair<long, string>>();
            foreach (var pair in variables)
            {
                long at;
                if (pair.Key == null || !pair.Key.StartsWith(MarkerPrefix, StringComparison.Ordinal) ||
                    !long.TryParse(pair.Value as string, NumberStyles.Integer, CultureInfo.InvariantCulture, out at))
                {
                    continue;
                }

                if (at < nowUnixMs - maxAgeMs)
                {
                    prune.Add(pair.Key);
                }
                else
                {
                    kept.Add(new KeyValuePair<long, string>(at, pair.Key));
                }
            }

            if (kept.Count > maxCount)
            {
                kept.Sort((a, b) => a.Key != b.Key ? a.Key.CompareTo(b.Key) : string.CompareOrdinal(a.Value, b.Value));
                for (var i = 0; i < kept.Count - maxCount; i++)
                {
                    if (kept[i].Key >= nowUnixMs - MarkerMinKeepMs)
                    {
                        overCap = kept.Count - maxCount - i;
                        break;
                    }

                    prune.Add(kept[i].Value);
                }
            }

            return prune;
        }

        public static KitApplyResult Apply(IKitWorld world, string claimId, ulong steamId, long price, IList<KitItem> items, long nowUnixMs)
        {
            if (world.HasMarker(claimId))
            {
                return Result("delivered", null, 0);
            }

            if (!world.PlayerPresent(steamId))
            {
                return Result("cancelled", "player-absent", 0);
            }

            var problem = world.CheckItems(steamId, items);
            if (problem != null)
            {
                return Result("cancelled", problem, 0);
            }

            if (price < 0)
            {
                return Result("cancelled", "node-error", 0);
            }

            if (price > 0 && (world.Balance(steamId) < price || !world.ChangeBalance(steamId, -price)))
            {
                return Result("cancelled", "insufficient-credits", 0);
            }

            var added = new List<KitItem>();
            try
            {
                foreach (var item in items)
                {
                    world.AddItem(steamId, item);
                    added.Add(item);
                }

                world.SetMarker(claimId, nowUnixMs);
            }
            catch (Exception)
            {
                for (var i = added.Count - 1; i >= 0; i--)
                {
                    try
                    {
                        world.RemoveItem(steamId, added[i]);
                    }
                    catch (Exception)
                    {
                        // Best effort: the refund below still happens.
                    }
                }

                if (price > 0)
                {
                    world.ChangeBalance(steamId, price);
                }

                return Result("cancelled", "delivery-failed-refunded", 0);
            }

            return Result("delivered", null, price);
        }

        /// <summary>
        /// After a restart, the answer for one claim from an earlier session:
        /// an open claim is delivered when its marker survived in the loaded
        /// world, otherwise cancelled (the world never kept it); a delivered
        /// claim without its marker is rolled back. null: nothing to report.
        /// </summary>
        public static KitApplyResult Reconcile(string state, bool hasMarker)
        {
            return Reconcile(state, hasMarker, false);
        }

        /// <summary>
        /// L5-14: <paramref name="stale"/> is this session's own reserve that had no
        /// outcome for 10 minutes (the reply never reached the claim's apply, or its
        /// outcome was lost): the marker says delivered, otherwise it is released
        /// (<c>reserve-expired</c>) and the player may claim again.
        /// </summary>
        public static KitApplyResult Reconcile(string state, bool hasMarker, bool stale)
        {
            if (state == "reserved")
            {
                return hasMarker ? Result("delivered", null, 0) : Result("cancelled", stale ? "reserve-expired" : "rolled-back", 0);
            }

            if (state == "delivered" && !hasMarker)
            {
                return Result("rolled-back", "rolled-back", 0);
            }

            return null;
        }

        private static KitApplyResult Result(string state, string reason, long charged)
        {
            return new KitApplyResult { State = state, Reason = reason, Charged = charged };
        }

        /// <summary>A claim's items from the Controller's JSON (<c>[{item, amount}]</c>).</summary>
        public static List<KitItem> Items(object value)
        {
            var items = new List<KitItem>();
            var list = value as System.Collections.IEnumerable;
            if (list == null || value is string)
            {
                return items;
            }

            foreach (var entry in list)
            {
                var data = entry as IDictionary<string, object>;
                if (data == null)
                {
                    continue;
                }

                object item, amount;
                data.TryGetValue("item", out item);
                data.TryGetValue("amount", out amount);
                var name = item as string;
                var count = KitJson.Long(amount, 0);
                if (!string.IsNullOrEmpty(name) && count > 0 && count <= 1000000)
                {
                    items.Add(new KitItem { Item = name, Amount = (int)count });
                }
            }

            return items;
        }
    }

    /// <summary>Small JSON readers (the serializer gives int, long, decimal or double).</summary>
    public static class KitJson
    {
        public static long Long(object value, long fallback)
        {
            if (value is int)
            {
                return (int)value;
            }

            if (value is long)
            {
                return (long)value;
            }

            if (value is decimal)
            {
                var d = (decimal)value;
                return d == Math.Floor(d) && d >= long.MinValue && d <= long.MaxValue ? (long)d : fallback;
            }

            if (value is double)
            {
                var d = (double)value;
                return d == Math.Floor(d) && Math.Abs(d) < 9.0e15 ? (long)d : fallback;
            }

            long parsed;
            var text = value as string;
            return text != null && long.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out parsed) ? parsed : fallback;
        }

        public static string Text(IDictionary<string, object> data, string key)
        {
            object value;
            return data != null && data.TryGetValue(key, out value) ? value as string : null;
        }

        public static IDictionary<string, object> Child(IDictionary<string, object> data, string key)
        {
            object value;
            return data != null && data.TryGetValue(key, out value) ? value as IDictionary<string, object> : null;
        }
    }

    /// <summary>
    /// L5-09: claim outcomes waiting to reach the Controller, kept in a file
    /// next to the bridge credential so a restart re-posts them. Written
    /// before each post; an entry leaves only when the Controller accepted or
    /// definitively refused it.
    /// </summary>
    public sealed class KitOutcomeBook
    {
        public const int MaxPending = 512;
        private readonly string _path;
        private readonly List<Dictionary<string, object>> _pending = new List<Dictionary<string, object>>();
        private readonly object _gate = new object();

        public KitOutcomeBook(string path)
        {
            _path = path;
            Load();
        }

        public int Count
        {
            get
            {
                lock (_gate)
                {
                    return _pending.Count;
                }
            }
        }

        public void Add(string claimId, string state, string reason)
        {
            lock (_gate)
            {
                _pending.RemoveAll(entry => (entry["claimId"] as string) == claimId && (entry["state"] as string) == state);
                if (_pending.Count >= MaxPending)
                {
                    _pending.RemoveAt(0);
                }

                var entry2 = new Dictionary<string, object>();
                entry2["claimId"] = claimId;
                entry2["state"] = state;
                if (!string.IsNullOrEmpty(reason))
                {
                    entry2["reason"] = reason;
                }

                _pending.Add(entry2);
                Save();
            }
        }

        public List<Dictionary<string, object>> Snapshot()
        {
            lock (_gate)
            {
                return new List<Dictionary<string, object>>(_pending);
            }
        }

        public void Remove(Dictionary<string, object> entry)
        {
            lock (_gate)
            {
                if (_pending.Remove(entry))
                {
                    Save();
                }
            }
        }

        private void Save()
        {
            if (_path == null)
            {
                return;
            }

            try
            {
                var temp = _path + ".tmp";
                File.WriteAllText(temp, new JavaScriptSerializer().Serialize(_pending), new UTF8Encoding(false));
                if (File.Exists(_path))
                {
                    File.Replace(temp, _path, null);
                }
                else
                {
                    File.Move(temp, _path);
                }
            }
            catch (Exception)
            {
                // The in-memory list still posts; only a restart before that loses it,
                // and the restart's reconcile then answers the same claims.
            }
        }

        private void Load()
        {
            if (_path == null || !File.Exists(_path))
            {
                return;
            }

            try
            {
                var text = File.ReadAllText(_path);
                if (text.Length > 512 * 1024)
                {
                    return;
                }

                var list = new JavaScriptSerializer().Deserialize<List<Dictionary<string, object>>>(text);
                foreach (var entry in list ?? new List<Dictionary<string, object>>())
                {
                    var claim = KitJson.Text(entry, "claimId");
                    var state = KitJson.Text(entry, "state");
                    if (claim != null && claim.Length == 32 && (state == "delivered" || state == "cancelled" || state == "rolled-back") && _pending.Count < MaxPending)
                    {
                        _pending.Add(entry);
                    }
                }
            }
            catch (Exception)
            {
                // A torn or foreign file: the reconcile after this restart covers its claims.
            }
        }
    }

    /// <summary>
    /// L5-09: the node's copy of the Controller's kit sync (catalog items and
    /// icons, each online player's tiles), and the snapshot the player panel
    /// reads through <c>heimdall.kits.v1.catalog</c>. Thread-safe: the worker
    /// replaces it, the game thread reads it.
    /// </summary>
    public sealed class KitCatalog
    {
        public const string Schema = "heimdall.kits.v1";
        public const int MaxIconBytes = 16 * 1024;
        public const int MaxIconSide = 64;
        public const int MaxTiles = 40;

        private readonly object _gate = new object();
        private long _revision;
        private long _syncedAtUnixMs;
        private long _controllerNowUnixMs;
        private Dictionary<string, List<KitItem>> _items = new Dictionary<string, List<KitItem>>(StringComparer.Ordinal);
        private Dictionary<string, byte[]> _icons = new Dictionary<string, byte[]>(StringComparer.Ordinal);
        private Dictionary<string, long> _revisions = new Dictionary<string, long>(StringComparer.Ordinal);
        private Dictionary<string, IDictionary<string, object>> _players = new Dictionary<string, IDictionary<string, object>>(StringComparer.Ordinal);

        public long Revision
        {
            get
            {
                lock (_gate)
                {
                    return _revision;
                }
            }
        }

        /// <summary>Apply one sync reply. A null <c>catalog</c> keeps the cached one.</summary>
        public void Apply(IDictionary<string, object> reply, long nowUnixMs)
        {
            if (reply == null)
            {
                return;
            }

            object value;
            lock (_gate)
            {
                if (reply.TryGetValue("catalog", out value) && value is System.Collections.IEnumerable && !(value is string))
                {
                    var items = new Dictionary<string, List<KitItem>>(StringComparer.Ordinal);
                    var icons = new Dictionary<string, byte[]>(StringComparer.Ordinal);
                    var revisions = new Dictionary<string, long>(StringComparer.Ordinal);
                    foreach (var entry in (System.Collections.IEnumerable)value)
                    {
                        var kit = entry as IDictionary<string, object>;
                        var id = KitJson.Text(kit, "id");
                        if (id == null)
                        {
                            continue;
                        }

                        object list;
                        kit.TryGetValue("items", out list);
                        items[id] = KitClaimer.Items(list);
                        object revision;
                        kit.TryGetValue("revision", out revision);
                        revisions[id] = KitJson.Long(revision, 0);
                        var icon = DecodeIcon(KitJson.Text(kit, "iconPng"));
                        if (icon != null)
                        {
                            icons[id] = icon;
                        }
                    }

                    _items = items;
                    _icons = icons;
                    _revisions = revisions;
                }

                object revisionValue;
                if (reply.TryGetValue("catalogRevision", out revisionValue))
                {
                    _revision = KitJson.Long(revisionValue, _revision);
                }

                object controllerNow;
                reply.TryGetValue("nowUnixMs", out controllerNow);
                _controllerNowUnixMs = KitJson.Long(controllerNow, nowUnixMs);
                _syncedAtUnixMs = nowUnixMs;
                var players = KitJson.Child(reply, "players");
                if (players != null)
                {
                    foreach (var pair in players)
                    {
                        var state = pair.Value as IDictionary<string, object>;
                        if (state != null)
                        {
                            _players[pair.Key] = state;
                        }
                    }
                }
            }
        }

        public void Forget(ICollection<string> online)
        {
            lock (_gate)
            {
                var gone = new List<string>();
                foreach (var key in _players.Keys)
                {
                    if (!online.Contains(key))
                    {
                        gone.Add(key);
                    }
                }

                foreach (var key in gone)
                {
                    _players.Remove(key);
                }
            }
        }

        public bool Knows(string steamId)
        {
            lock (_gate)
            {
                return _players.ContainsKey(steamId);
            }
        }

        public List<KitItem> ItemsOf(string kitId)
        {
            lock (_gate)
            {
                List<KitItem> items;
                return _items.TryGetValue(kitId, out items) ? items : null;
            }
        }

        public byte[] Icon(string kitId)
        {
            lock (_gate)
            {
                byte[] icon;
                return kitId != null && _icons.TryGetValue(kitId, out icon) ? (byte[])icon.Clone() : null;
            }
        }

        /// <summary>The player's tiles, for chat's <c>!kits list</c>.</summary>
        public List<IDictionary<string, object>> Tiles(string steamId)
        {
            lock (_gate)
            {
                var result = new List<IDictionary<string, object>>();
                IDictionary<string, object> player;
                object kits;
                if (_players.TryGetValue(steamId, out player) && player.TryGetValue("kits", out kits) && kits is System.Collections.IEnumerable)
                {
                    foreach (var entry in (System.Collections.IEnumerable)kits)
                    {
                        var tile = entry as IDictionary<string, object>;
                        if (tile != null && result.Count < MaxTiles)
                        {
                            result.Add(tile);
                        }
                    }
                }

                return result;
            }
        }

        /// <summary>
        /// The panel snapshot (COMMANDS.md section 17). <paramref name="balance"/>
        /// is the player's credits, or a negative value when unknown. An
        /// available tile the player can't pay for reads <c>unaffordable</c>.
        /// </summary>
        public Dictionary<string, object> Snapshot(string steamId, long balance, long nowUnixMs)
        {
            var snapshot = new Dictionary<string, object>();
            snapshot["schema"] = Schema;
            lock (_gate)
            {
                snapshot["revision"] = _revision;
                // The Controller's clock, carried forward: seasonal times in
                // the tiles are the Controller's.
                snapshot["nowUnixMs"] = _syncedAtUnixMs == 0 ? nowUnixMs : _controllerNowUnixMs + (nowUnixMs - _syncedAtUnixMs);
                snapshot["syncedAtUnixMs"] = _syncedAtUnixMs;
                snapshot["balance"] = balance >= 0 ? (object)balance : null;
                var tiles = new List<object>();
                IDictionary<string, object> player;
                var known = _players.TryGetValue(steamId ?? string.Empty, out player);
                snapshot["state"] = known ? "ready" : "loading";
                if (known)
                {
                    foreach (var tile in Tiles(steamId))
                    {
                        var copy = new Dictionary<string, object>(tile);
                        var state = KitJson.Text(copy, "state");
                        object price;
                        copy.TryGetValue("price", out price);
                        if (state == "available" && balance >= 0 && KitJson.Long(price, 0) > balance)
                        {
                            copy["state"] = "unaffordable";
                        }

                        var id = KitJson.Text(copy, "id");
                        copy["hasIcon"] = id != null && _icons.ContainsKey(id);
                        tiles.Add(copy);
                    }

                    snapshot["rank"] = KitJson.Text(player, "rank");
                }

                snapshot["kits"] = tiles;
            }

            return snapshot;
        }

        /// <summary>A PNG of at most 16 KiB and 64x64, or null.</summary>
        public static byte[] DecodeIcon(string base64)
        {
            if (string.IsNullOrEmpty(base64) || base64.Length > (MaxIconBytes / 3 + 1) * 4)
            {
                return null;
            }

            byte[] bytes;
            try
            {
                bytes = Convert.FromBase64String(base64);
            }
            catch (FormatException)
            {
                return null;
            }

            return ValidPng(bytes) ? bytes : null;
        }

        public static bool ValidPng(byte[] bytes)
        {
            byte[] signature = { 137, 80, 78, 71, 13, 10, 26, 10 };
            if (bytes == null || bytes.Length > MaxIconBytes || bytes.Length < 33)
            {
                return false;
            }

            for (var i = 0; i < signature.Length; i++)
            {
                if (bytes[i] != signature[i])
                {
                    return false;
                }
            }

            // The first chunk is IHDR: width and height, big-endian.
            if (bytes[12] != (byte)'I' || bytes[13] != (byte)'H' || bytes[14] != (byte)'D' || bytes[15] != (byte)'R')
            {
                return false;
            }

            var width = (bytes[16] << 24) | (bytes[17] << 16) | (bytes[18] << 8) | bytes[19];
            var height = (bytes[20] << 24) | (bytes[21] << 16) | (bytes[22] << 8) | bytes[23];
            return width >= 1 && height >= 1 && width <= MaxIconSide && height <= MaxIconSide;
        }
    }
}
