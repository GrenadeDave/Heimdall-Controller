using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using HeimdallClient;

namespace Heimdall.Native.Panel
{
    // Engine-free parts of the panel server: the request gate, the profile
    // arithmetic and the row formats. verification/HeimdallPanelTests.cs
    // compiles this file with the wire codec and tests it without the game.

    /// <summary>Why the gate refused a request before anything ran.</summary>
    public enum GateRefusal
    {
        None,
        Malformed,
        UnknownOp,
        Stale,
        RateLimited,
        TooManyInFlight
    }

    /// <summary>
    /// Admission for client requests, per sender (the network-authenticated
    /// Steam ID the engine gives the secure message handler). It runs before
    /// any rank check, so it must be cheap and must not trust the client:
    /// <list type="bullet">
    /// <item>sequence numbers must rise: a replayed or reordered request is stale;</item>
    /// <item>a token bucket caps bursts (default 4, refilling 1 per 500 ms);</item>
    /// <item>at most <see cref="MaxInFlight"/> request (one) waits for an answer per sender;</item>
    /// <item>an answer that arrives after <see cref="MaxAgeMs"/> is dropped as expired.</item>
    /// </list>
    /// Game thread only (no locks).
    /// </summary>
    public sealed class PanelGate
    {
        public const int MaxSenders = 512;
        public int BurstTokens = 4;
        public long RefillMs = 500;
        /// <summary>One at a time, as Heimdall Commands allows per actor.</summary>
        public int MaxInFlight = 1;
        public long MaxAgeMs = 20000;

        private readonly Dictionary<ulong, SenderState> _senders = new Dictionary<ulong, SenderState>();

        private sealed class SenderState
        {
            public uint LastSequence;
            public double Tokens;
            public long RefilledAtMs;
            public int InFlight;
            public long SeenAtMs;
        }

        /// <summary>L9-01: the panel's grid ops act only for a grid's sole big owner.</summary>
        public static bool SoleOwner(System.Collections.Generic.IList<long> bigOwners, long identity)
        {
            return identity != 0 && bigOwners != null && bigOwners.Count == 1 && bigOwners[0] == identity;
        }

        public static bool KnownOp(string op)
        {
            return op == HeimdallPanelMessage.OpGrids || op == HeimdallPanelMessage.OpPing || op == HeimdallPanelMessage.OpProfile
                || op == HeimdallPanelMessage.OpFix || op == HeimdallPanelMessage.OpKeep
                || op == HeimdallPanelMessage.OpKitIcon || PanelDefaults.WireName(op) != null
                || op == HeimdallPanelMessage.OpStaffCaps || op == HeimdallPanelMessage.OpStaffRun || op == HeimdallPanelMessage.OpStaffItems
                || op == HeimdallPanelMessage.OpGamesCmd || op == HeimdallPanelMessage.OpGamesStart || op == HeimdallPanelMessage.OpGamesLog
                || op == HeimdallPanelMessage.OpGamesFinish;
        }

        /// <summary>None when admitted; the caller must later call <see cref="Done"/> exactly once.</summary>
        public GateRefusal Admit(ulong sender, uint sequence, string op, long nowMs)
        {
            if (sender == 0 || sequence == 0)
            {
                return GateRefusal.Malformed;
            }

            if (!KnownOp(op))
            {
                return GateRefusal.UnknownOp;
            }

            SenderState state;
            if (!_senders.TryGetValue(sender, out state))
            {
                if (_senders.Count >= MaxSenders)
                {
                    Forget(nowMs);
                    if (_senders.Count >= MaxSenders)
                    {
                        return GateRefusal.RateLimited;
                    }
                }

                state = new SenderState { Tokens = BurstTokens, RefilledAtMs = nowMs };
                _senders[sender] = state;
            }

            state.SeenAtMs = nowMs;
            if (sequence <= state.LastSequence)
            {
                return GateRefusal.Stale;
            }

            var elapsed = Math.Max(0, nowMs - state.RefilledAtMs);
            state.Tokens = Math.Min(BurstTokens, state.Tokens + elapsed / (double)RefillMs);
            state.RefilledAtMs = nowMs;
            // A refused request still uses its sequence number, so it cannot be replayed later.
            state.LastSequence = sequence;
            if (state.Tokens < 1)
            {
                return GateRefusal.RateLimited;
            }

            if (state.InFlight >= MaxInFlight)
            {
                return GateRefusal.TooManyInFlight;
            }

            state.Tokens -= 1;
            state.InFlight++;
            return GateRefusal.None;
        }

        public void Done(ulong sender)
        {
            SenderState state;
            if (_senders.TryGetValue(sender, out state) && state.InFlight > 0)
            {
                state.InFlight--;
            }
        }

        /// <summary>A sender reconnecting starts a fresh client, numbering from 1 again.</summary>
        /// <summary>
        /// A new client session numbers from 1 again. L9-01: only the sequence
        /// restarts; the tokens stay, so a client that sends nothing but sequence 1
        /// can no longer refill its burst with every frame (before, Reset dropped
        /// the whole state and the rate limit never applied).
        /// </summary>
        public void Reset(ulong sender)
        {
            SenderState state;
            if (_senders.TryGetValue(sender, out state))
            {
                state.LastSequence = 0;
            }
        }

        public bool Expired(long admittedAtMs, long nowMs)
        {
            return nowMs - admittedAtMs > MaxAgeMs;
        }

        /// <summary>As <see cref="Expired(long, long)"/>, with the op's own wait (a fix waits for its backup).</summary>
        public bool Expired(string op, long admittedAtMs, long nowMs)
        {
            return nowMs - admittedAtMs > Math.Max(MaxAgeMs, HeimdallPanelMessage.AnswerMs(op));
        }

        public int InFlight(ulong sender)
        {
            SenderState state;
            return _senders.TryGetValue(sender, out state) ? state.InFlight : 0;
        }

        private void Forget(long nowMs)
        {
            var old = new List<ulong>();
            foreach (var pair in _senders)
            {
                if (pair.Value.InFlight == 0 && nowMs - pair.Value.SeenAtMs > 60000)
                {
                    old.Add(pair.Key);
                }
            }

            foreach (var key in old)
            {
                _senders.Remove(key);
            }
        }

        public static string Code(GateRefusal refusal)
        {
            switch (refusal)
            {
                case GateRefusal.Malformed: return "malformed";
                case GateRefusal.UnknownOp: return "unknown-op";
                case GateRefusal.Stale: return "stale";
                case GateRefusal.RateLimited: return "rate-limited";
                case GateRefusal.TooManyInFlight: return "too-many-in-flight";
                default: return "none";
            }
        }
    }

    /// <summary>One grid the player owns, as the My grids page shows it.</summary>
    /// <summary>Why a frame was not queued at all (L7-09).</summary>
    public enum InboxRefusal
    {
        None,
        SenderFull,
        QueueFull
    }

    /// <summary>
    /// L7-09 (L9-01 finding #10): the shared inbound queue, counted per sender.
    /// The engine hands frames to the plugin faster than the tick takes them, so
    /// one client flooding the channel used to fill all 128 places and every other
    /// player got "inbound-full". Now each Steam ID may have at most
    /// <see cref="MaxPerSender"/> frames waiting; the rest of a flood is dropped at
    /// the door and only that sender loses frames. A client that waits for its
    /// answers (the panel does: one request at a time) never comes near the cap.
    /// Game thread only (no locks).
    /// </summary>
    public sealed class PanelInbox
    {
        public const int MaxQueued = 128;
        public const int MaxPerSender = 4;

        private readonly Dictionary<ulong, int> _queued = new Dictionary<ulong, int>();
        private int _total;

        public int Total
        {
            get { return _total; }
        }

        public int Queued(ulong sender)
        {
            int count;
            return _queued.TryGetValue(sender, out count) ? count : 0;
        }

        /// <summary>None when the frame may be queued; the caller must later call <see cref="Leave"/> once for it.</summary>
        public InboxRefusal TryEnter(ulong sender)
        {
            int count;
            _queued.TryGetValue(sender, out count);
            if (count >= MaxPerSender)
            {
                return InboxRefusal.SenderFull;
            }

            // A sender with nothing waiting always gets its first place, so even many
            // flooders together can't lock out a player who sends one request at a
            // time. The total then stays under MaxQueued plus one per connected player
            // (senders are network-authenticated Steam IDs).
            if (_total >= MaxQueued && count > 0)
            {
                return InboxRefusal.QueueFull;
            }

            _queued[sender] = count + 1;
            _total++;
            return InboxRefusal.None;
        }

        public void Leave(ulong sender)
        {
            int count;
            if (!_queued.TryGetValue(sender, out count))
            {
                return;
            }

            _total = Math.Max(0, _total - 1);
            if (count <= 1)
            {
                // Empty senders are forgotten, so the map never holds more than MaxQueued keys.
                _queued.Remove(sender);
            }
            else
            {
                _queued[sender] = count - 1;
            }
        }

        public static string Code(InboxRefusal refusal)
        {
            switch (refusal)
            {
                case InboxRefusal.SenderFull: return "sender-full";
                case InboxRefusal.QueueFull: return "queue-full";
                default: return "none";
            }
        }
    }

    /// <summary>
    /// L7-09: keeps a flood from rewriting the panel report. The report rotates
    /// past 16 MB and keeps one older copy, so a client that could make the server
    /// write a line per junk frame could push real requests out of the audit trail.
    /// Repeated lines of one kind from one sender are written once per
    /// <see cref="QuietMs"/>; the ones held back are counted and reported by
    /// <see cref="TakeQuieted"/> when the window ends, so the trail keeps how many
    /// there were. Admitted requests never go through this: only refusals do.
    /// Game thread only (no locks).
    /// </summary>
    public sealed class PanelNoise
    {
        public const long QuietMs = 10000;
        public const int MaxKeys = 1024;
        /// <summary>When too many senders are noisy at once they share this one key.</summary>
        public const string Overflow = "*";

        private readonly Dictionary<string, Window> _windows = new Dictionary<string, Window>(StringComparer.Ordinal);

        private sealed class Window
        {
            public string Sender;
            public string Kind;
            public long StartedMs;
            public int Held;
        }

        /// <summary>One line held back by <see cref="Allow"/>, reported when its window ends.</summary>
        public sealed class Quieted
        {
            public string Sender;
            public string Kind;
            public int Held;
            public long ForMs;
        }

        public int Keys
        {
            get { return _windows.Count; }
        }

        /// <summary>True when this line should be written now; false when it is counted instead.</summary>
        public bool Allow(string sender, string kind, long nowMs, List<Quieted> ended)
        {
            var key = sender + "|" + kind;
            if (!_windows.ContainsKey(key) && _windows.Count >= MaxKeys)
            {
                Expire(nowMs, ended);
                if (_windows.Count >= MaxKeys)
                {
                    // Full of open windows: share one window per kind (a few keys beyond the cap at most).
                    sender = Overflow;
                    key = Overflow + "|" + kind;
                }
            }

            Window window;
            if (_windows.TryGetValue(key, out window))
            {
                if (nowMs - window.StartedMs < QuietMs)
                {
                    window.Held++;
                    return false;
                }

                Close(key, window, nowMs, ended);
            }

            _windows[key] = new Window { Sender = sender, Kind = kind, StartedMs = nowMs };
            return true;
        }

        /// <summary>Ends every window older than <see cref="QuietMs"/>; held lines go to <paramref name="ended"/>.</summary>
        public void Expire(long nowMs, List<Quieted> ended)
        {
            List<string> old = null;
            foreach (var pair in _windows)
            {
                if (nowMs - pair.Value.StartedMs >= QuietMs)
                {
                    if (old == null)
                    {
                        old = new List<string>();
                    }

                    old.Add(pair.Key);
                }
            }

            if (old == null)
            {
                return;
            }

            foreach (var key in old)
            {
                Close(key, _windows[key], nowMs, ended);
            }
        }

        private void Close(string key, Window window, long nowMs, List<Quieted> ended)
        {
            _windows.Remove(key);
            if (window.Held > 0 && ended != null)
            {
                ended.Add(new Quieted { Sender = window.Sender, Kind = window.Kind, Held = window.Held, ForMs = nowMs - window.StartedMs });
            }
        }
    }

    public sealed class GridRow
    {
        public long EntityId;
        public string Name = string.Empty;
        public int Blocks;
        public int Pcu;
        /// <summary>Metres from the player's character or cockpit; negative when the player has no body here.</summary>
        public double DistanceM = -1;
        /// <summary>1 powered, 0 unpowered, -1 unknown.</summary>
        public int Powered = -1;
        public int WorkingBeacons;
        public bool IsStatic;
        public int GroupSize = 1;
        /// <summary>Days until cleanup may remove it; negative when no cleanup policy applies or none is known.</summary>
        public int CleanupDays = -1;
        /// <summary>A respawn ship or rover (IMyCubeGrid.IsRespawnGrid): the respawn cleanup may remove it.</summary>
        public bool IsRespawn;
        /// <summary>L7-15: concealed by L4's plugin (paused, far from players); power is as of conceal time.</summary>
        public bool Concealed;
    }

    public static class GridTable
    {
        /// <summary>L7-15 added "concealed" at the end; a client that reads 10 still reads the first 10.</summary>
        public const int Columns = 11;
        public const int MaxRows = 100;
        public static readonly string[] Header = { "id", "name", "blocks", "pcu", "distanceM", "powered", "beacons", "static", "cleanupDays", "respawn", "concealed" };

        /// <summary>Nearest first, then name, then id, so the order is stable.</summary>
        public static void Sort(List<GridRow> rows)
        {
            rows.Sort(delegate(GridRow a, GridRow b)
            {
                var da = a.DistanceM < 0 ? double.MaxValue : a.DistanceM;
                var db = b.DistanceM < 0 ? double.MaxValue : b.DistanceM;
                var c = da.CompareTo(db);
                if (c != 0) return c;
                c = string.Compare(a.Name, b.Name, StringComparison.OrdinalIgnoreCase);
                return c != 0 ? c : a.EntityId.CompareTo(b.EntityId);
            });
        }

        public static string[] Cells(List<GridRow> rows)
        {
            var count = Math.Min(rows.Count, MaxRows);
            var cells = new string[count * Columns];
            for (var i = 0; i < count; i++)
            {
                var r = rows[i];
                var at = i * Columns;
                cells[at] = r.EntityId.ToString(CultureInfo.InvariantCulture);
                cells[at + 1] = Clean(r.Name, 64);
                cells[at + 2] = r.Blocks.ToString(CultureInfo.InvariantCulture);
                cells[at + 3] = r.Pcu.ToString(CultureInfo.InvariantCulture);
                cells[at + 4] = r.DistanceM < 0 ? "-1" : Math.Round(r.DistanceM).ToString(CultureInfo.InvariantCulture);
                cells[at + 5] = r.Powered.ToString(CultureInfo.InvariantCulture);
                cells[at + 6] = r.WorkingBeacons.ToString(CultureInfo.InvariantCulture);
                cells[at + 7] = r.IsStatic ? "1" : "0";
                cells[at + 8] = r.CleanupDays.ToString(CultureInfo.InvariantCulture);
                cells[at + 9] = r.IsRespawn ? "1" : "0";
                cells[at + 10] = r.Concealed ? "1" : "0";
            }

            return cells;
        }

        /// <summary>The chat fallback for players without the mod: the nearest few, one line each.</summary>
        public static string ChatText(List<GridRow> rows, int max)
        {
            if (rows.Count == 0)
            {
                return "You own no grids on this server.";
            }

            var text = new StringBuilder();
            text.Append("Your grids (").Append(rows.Count.ToString(CultureInfo.InvariantCulture)).Append("):");
            for (var i = 0; i < rows.Count && i < max; i++)
            {
                var r = rows[i];
                text.Append('\n').Append(Clean(r.Name, 40)).Append(" [").Append(r.EntityId.ToString(CultureInfo.InvariantCulture)).Append("] ")
                    .Append(r.Blocks.ToString(CultureInfo.InvariantCulture)).Append(" blocks, ")
                    .Append(r.DistanceM < 0 ? "far" : Math.Round(r.DistanceM).ToString(CultureInfo.InvariantCulture) + " m")
                    .Append(r.Concealed ? ", concealed" : r.Powered == 1 ? ", powered" : r.Powered == 0 ? ", unpowered" : string.Empty)
                    .Append(r.WorkingBeacons > 0 ? ", beacon" : string.Empty);
            }

            if (rows.Count > max)
            {
                text.Append("\n...and ").Append((rows.Count - max).ToString(CultureInfo.InvariantCulture)).Append(" more. Use the Heimdall panel to see all.");
            }

            return text.ToString();
        }

        /// <summary>Names come from players: no control, bidi or zero-width characters, bounded length.</summary>
        public static string Clean(string text, int max)
        {
            if (string.IsNullOrEmpty(text))
            {
                return string.Empty;
            }

            var builder = new StringBuilder(Math.Min(text.Length, max));
            foreach (var c in text)
            {
                if (builder.Length >= max)
                {
                    break;
                }

                var bad = c < 0x20 || c == 0x7F || (c >= 0x80 && c <= 0x9F) || (c >= 0x200B && c <= 0x200F)
                    || (c >= 0x202A && c <= 0x202E) || (c >= 0x2066 && c <= 0x2069) || c == 0xFEFF || c == 0x061C
                    || char.IsSurrogate(c);
                builder.Append(bad ? ' ' : c);
            }

            return builder.ToString().Trim();
        }
    }

    /// <summary>How often the engine updates a block, from its update flags.</summary>
    [Flags]
    public enum UpdateFlags
    {
        None = 0,
        EachFrame = 1,
        Each10th = 2,
        Each100th = 4
    }

    /// <summary>
    /// A per-grid cost breakdown by block type. It is an estimate of update
    /// load: how many block updates per second the engine schedules for the
    /// player's grid, by type, plus PCU. It is not a timed capture, and the
    /// panel says so. A timed profile needs the profiler work in a later slice.
    /// </summary>
    public sealed class GridProfile
    {
        public const int Columns = 5;
        public const int MaxRows = 24;
        public const int MaxBlocks = 60000;
        /// <summary>
        /// L7-14 (L4's audit): "Grid info". Column 3 is no longer an update-rate estimate (always empty):
        /// a real per-tick cost needs a timed profiler, which comes after 0.2.0. Share is of the PCU.
        /// </summary>
        public static readonly string[] Header = { "type", "count", "pcu", "unused", "pcuSharePercent" };

        private readonly Dictionary<string, TypeCost> _types = new Dictionary<string, TypeCost>(StringComparer.Ordinal);

        public int Grids;
        public int Blocks;
        public int Pcu;
        public int Programmable;
        public bool Truncated;
        /// <summary>L7-15: the root grid is concealed (L4); shown instead of speed and power.</summary>
        public bool Concealed;
        /// <summary>L4's words for a concealed grid (CONCEALMENT.md 5.2).</summary>
        public const string ConcealedText = "Concealed (paused, far from players)";

        public sealed class TypeCost
        {
            public string Type;
            public int Count;
            public int Pcu;
            public double UpdatesPerSecond;
        }

        /// <summary>Engine updates per second for one block's flags: 60, 6 and 0.6 per frame, 10th and 100th.</summary>
        public static double UpdatesPerSecond(UpdateFlags flags)
        {
            var rate = 0.0;
            if ((flags & UpdateFlags.EachFrame) != 0) rate += 60;
            if ((flags & UpdateFlags.Each10th) != 0) rate += 6;
            if ((flags & UpdateFlags.Each100th) != 0) rate += 0.6;
            return rate;
        }

        /// <summary>False once <see cref="MaxBlocks"/> were counted: the rest is marked truncated.</summary>
        public bool Add(string type, int pcu, UpdateFlags flags)
        {
            if (Blocks >= MaxBlocks)
            {
                Truncated = true;
                return false;
            }

            type = string.IsNullOrEmpty(type) ? "Unknown" : type;
            TypeCost cost;
            if (!_types.TryGetValue(type, out cost))
            {
                cost = new TypeCost { Type = type };
                _types[type] = cost;
            }

            cost.Count++;
            cost.Pcu += Math.Max(0, pcu);
            cost.UpdatesPerSecond += UpdatesPerSecond(flags);
            Blocks++;
            Pcu += Math.Max(0, pcu);
            if (type.EndsWith("ProgrammableBlock", StringComparison.Ordinal))
            {
                Programmable++;
            }

            return true;
        }

        public double TotalUpdatesPerSecond
        {
            get
            {
                var total = 0.0;
                foreach (var cost in _types.Values) total += cost.UpdatesPerSecond;
                return total;
            }
        }

        /// <summary>Most PCU first, then most blocks, then type name.</summary>
        public List<TypeCost> Ranked()
        {
            var list = new List<TypeCost>(_types.Values);
            list.Sort(delegate(TypeCost a, TypeCost b)
            {
                var c = b.Pcu.CompareTo(a.Pcu);
                if (c != 0) return c;
                c = b.Count.CompareTo(a.Count);
                return c != 0 ? c : string.CompareOrdinal(a.Type, b.Type);
            });
            return list;
        }

        public string[] Cells()
        {
            var ranked = Ranked();
            var total = Pcu;
            var count = Math.Min(ranked.Count, MaxRows);
            var cells = new string[count * Columns];
            for (var i = 0; i < count; i++)
            {
                var c = ranked[i];
                var at = i * Columns;
                cells[at] = GridTable.Clean(DisplayType(c.Type), 48);
                cells[at + 1] = c.Count.ToString(CultureInfo.InvariantCulture);
                cells[at + 2] = c.Pcu.ToString(CultureInfo.InvariantCulture);
                cells[at + 3] = string.Empty;
                cells[at + 4] = total <= 0 ? "0" : Math.Round(100.0 * c.Pcu / total).ToString(CultureInfo.InvariantCulture);
            }

            return cells;
        }

        /// <summary>"MyObjectBuilder_Thrust" and "MyThrust" both read "Thrust"; "MyObjectBuilder_MyProgrammableBlock" reads "ProgrammableBlock".</summary>
        public static string DisplayType(string type)
        {
            if (string.IsNullOrEmpty(type)) return "Unknown";
            if (type.StartsWith("MyObjectBuilder_", StringComparison.Ordinal)) type = type.Substring(16);
            if (type.Length > 2 && type.StartsWith("My", StringComparison.Ordinal) && char.IsUpper(type[2])) return type.Substring(2);
            return type;
        }

        public string ChatText(string gridName)
        {
            var text = new StringBuilder();
            text.Append("Grid info for ").Append(GridTable.Clean(gridName, 40)).Append(": ")
                .Append(Blocks.ToString(CultureInfo.InvariantCulture)).Append(" blocks, ")
                .Append(Pcu.ToString(CultureInfo.InvariantCulture)).Append(" PCU.");
            if (Concealed)
            {
                text.Append(' ').Append(ConcealedText).Append('.');
            }

            var ranked = Ranked();
            for (var i = 0; i < ranked.Count && i < 5; i++)
            {
                text.Append('\n').Append(DisplayType(ranked[i].Type)).Append(": ")
                    .Append(ranked[i].Count.ToString(CultureInfo.InvariantCulture)).Append(" x, ")
                    .Append(ranked[i].Pcu.ToString(CultureInfo.InvariantCulture)).Append(" PCU");
            }

            return text.ToString();
        }
    }

    /// <summary>Server-side defaults. Cooldowns are enforced by Heimdall Commands per player.</summary>
    public static class PanelDefaults
    {
        public const string PluginWord = "panel";
        public const int GridsCooldownSeconds = 3;
        public const int PingCooldownSeconds = 10;
        public const int ProfileCooldownSeconds = 120;
        public const int PingSeconds = 300;
        public const int MaxPingsPerPlayer = 5;

        /// <summary>The SDK wire name each panel op runs as (ranks, cooldown, audit).</summary>
        public static string WireName(string op)
        {
            switch (op)
            {
                case HeimdallPanelMessage.OpGrids: return "ext.panel.grids";
                case HeimdallPanelMessage.OpPing: return "ext.panel.ping";
                case HeimdallPanelMessage.OpProfile: return "ext.panel.profile";
                case HeimdallPanelMessage.OpFix: return "ext.panel.fix";
                case HeimdallPanelMessage.OpKeep: return "ext.panel.keep";
                case HeimdallPanelMessage.OpLimits: return "ext.panel.limits";
                case HeimdallPanelMessage.OpSpawnInfo: return "ext.panel.spawninfo";
                case HeimdallPanelMessage.OpSpawn: return "ext.panel.spawn";
                case HeimdallPanelMessage.OpFaction: return "ext.panel.faction";
                case HeimdallPanelMessage.OpRules: return "ext.panel.rules";
                // L5's and L2's own catalog commands: their ranks, cooldowns, guards and audit.
                case HeimdallPanelMessage.OpMotd: return "motd";
                case HeimdallPanelMessage.OpBackups: return "backup.list";
                case HeimdallPanelMessage.OpRestore: return "backup.restore";
                case HeimdallPanelMessage.OpKits: return "ext.panel.kits";
                // L5's own claim: price, cooldown, season, rank and delivery are L5's.
                case HeimdallPanelMessage.OpKitClaim: return "kits.claim";
                case HeimdallPanelMessage.OpGames: return "ext.panel.games";
                // 0.2.0: the Welcome page and the tour flags (L5's welcome slot).
                case HeimdallPanelMessage.OpWelcome: return "ext.panel.welcome";
                case HeimdallPanelMessage.OpTour: return "ext.panel.tour";
                // Staff (MinimumRank Moderator): ranks checked by Commands and the Controller.
                case HeimdallPanelMessage.OpAdminPlayers: return "ext.panel.players";
                case HeimdallPanelMessage.OpAdminGrids: return "ext.panel.playergrids";
                case HeimdallPanelMessage.OpAdminInspect: return "ext.panel.inspect";
                case HeimdallPanelMessage.OpAdminGoto: return "ext.panel.goto";
                default: return null;
            }
        }

        /// <summary>
        /// L7-14: a games.cmd request as the arcade command it runs: ext.arcade.&lt;name&gt; and the rest as
        /// its chat arguments. Null when the name is not a plain lowercase word (1 to 16 letters) or an
        /// argument is empty or over 64 characters. Commands refuses unknown names and checks everything else.
        /// </summary>
        public static string ArcadeCommand(string[] args, out string[] rest)
        {
            rest = null;
            if (args == null || args.Length < 1 || args[0] == null || args[0].Length == 0 || args[0].Length > 16)
            {
                return null;
            }

            foreach (var c in args[0])
            {
                if (c < 'a' || c > 'z')
                {
                    return null;
                }
            }

            rest = new string[args.Length - 1];
            for (var i = 1; i < args.Length; i++)
            {
                if (string.IsNullOrEmpty(args[i]) || args[i].Length > 64)
                {
                    rest = null;
                    return null;
                }

                rest[i - 1] = args[i];
            }

            return "ext.arcade." + args[0];
        }

        /// <summary>A grid argument: a positive decimal entity ID.</summary>
        public static bool TryEntityId(IList<string> args, out long entityId)
        {
            entityId = 0;
            return args != null && args.Count == 1
                && long.TryParse(args[0], NumberStyles.None, CultureInfo.InvariantCulture, out entityId) && entityId > 0;
        }
    }
}
