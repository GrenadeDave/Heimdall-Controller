using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using System.Threading;
using Heimdall.Native.Destination;

namespace Heimdall.Native.Arcade
{
    /// <summary>The player's Space Credits on this node (game thread only).</summary>
    public interface IBank
    {
        /// <summary>False when the identity has no bank account here.</summary>
        bool TryGetBalance(long identity, out long balance);

        /// <summary>Change the balance by <paramref name="delta"/>; false if nothing changed.</summary>
        bool Change(long identity, long delta);
    }

    /// <summary>The world-saved <c>bank_seq</c> (design §2.7a), game thread only.</summary>
    public interface IWorldSeq
    {
        long Read();
        void Write(long seq);
    }

    /// <summary>One banking order from the Controller.</summary>
    public sealed class Ticket
    {
        public long Seq;
        public string Kind;
        public string Steam;
        public long Identity;
        public long Tokens;
        public long CreditDelta;
        public bool Reapply;

        public static Ticket FromJson(Dictionary<string, object> json)
        {
            if (json == null)
            {
                return null;
            }

            try
            {
                var ticket = new Ticket
                {
                    Seq = Convert.ToInt64(json["seq"], CultureInfo.InvariantCulture),
                    Kind = Convert.ToString(json["kind"], CultureInfo.InvariantCulture),
                    Steam = Convert.ToString(json["steam"], CultureInfo.InvariantCulture),
                    Identity = long.Parse(Convert.ToString(json["identity"], CultureInfo.InvariantCulture), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture),
                    Tokens = Convert.ToInt64(json["tokens"], CultureInfo.InvariantCulture),
                    CreditDelta = Convert.ToInt64(json["creditDelta"], CultureInfo.InvariantCulture),
                    Reapply = json.ContainsKey("reapply") && Convert.ToBoolean(json["reapply"], CultureInfo.InvariantCulture)
                };
                return ticket.Seq > 0 && (ticket.Kind == "buy" || ticket.Kind == "sell") ? ticket : null;
            }
            catch (Exception)
            {
                return null;
            }
        }
    }

    /// <summary>What the game thread did with a ticket.</summary>
    public sealed class ApplyResult
    {
        public bool Done;
        public long WorldBankSeq;
        public long CreditsMoved;
        public string Reason;
    }

    /// <summary>
    /// The one game-tick step of design §2.6/§2.7: change the credits, read the
    /// balance back, and write the order's number into the world, all in the
    /// same tick, so any save holds both or neither.
    /// </summary>
    public static class TicketApplier
    {
        public static ApplyResult Apply(Ticket ticket, IBank bank, IWorldSeq world)
        {
            var current = world.Read();
            if (ticket.Seq <= current)
            {
                // Already in the world (a report was lost): never twice.
                return new ApplyResult { Done = true, WorldBankSeq = ticket.Seq, CreditsMoved = Math.Abs(ticket.CreditDelta), Reason = "already-applied" };
            }

            long before;
            if (!bank.TryGetBalance(ticket.Identity, out before))
            {
                return new ApplyResult { Reason = "no-account" };
            }

            var delta = ticket.CreditDelta;
            if (delta < 0)
            {
                var due = -delta;
                if (before < due)
                {
                    if (!ticket.Reapply)
                    {
                        return new ApplyResult { Reason = "not-enough-credits" };
                    }

                    // A purchase charged again after a backup restore: take what
                    // is there; the Controller claws back the rest.
                    delta = -before;
                }
            }

            if (delta != 0 && !bank.Change(ticket.Identity, delta))
            {
                return new ApplyResult { Reason = "banking-refused" };
            }

            long after;
            if (!bank.TryGetBalance(ticket.Identity, out after) || after != before + delta)
            {
                // The read-back disagrees. Report what really moved; the
                // Controller refuses a mismatch and banking stays closed.
                var moved = Math.Abs(after - before);
                world.Write(ticket.Seq);
                return new ApplyResult { Done = true, WorldBankSeq = ticket.Seq, CreditsMoved = moved, Reason = "read-back-mismatch" };
            }

            world.Write(ticket.Seq);
            return new ApplyResult { Done = true, WorldBankSeq = ticket.Seq, CreditsMoved = Math.Abs(delta) };
        }
    }

    /// <summary>
    /// Reads the saved <c>bank_seq</c> from a world's <c>Sandbox.sbc</c>
    /// (the checkpoint's <c>ScriptManagerData/variables</c>, where ModAPI
    /// <c>SetVariable</c> values are saved). Only a complete file counts.
    /// </summary>
    public static class CheckpointSeq
    {
        public const string Variable = "heimdall.arcade.bank_seq";
        public const string RootClose = "</MyObjectBuilder_Checkpoint>";

        /// <summary>-1: incomplete file; 0: no variable (no order yet); otherwise the number.</summary>
        public static long Parse(string text)
        {
            if (string.IsNullOrEmpty(text) || text.LastIndexOf(RootClose, StringComparison.Ordinal) < 0)
            {
                return -1;
            }

            var key = text.IndexOf("<Key>" + Variable + "</Key>", StringComparison.Ordinal);
            if (key < 0)
            {
                return 0;
            }

            var value = text.IndexOf("<Value", key, StringComparison.Ordinal);
            if (value < 0)
            {
                return -1;
            }

            var start = text.IndexOf('>', value);
            var end = start < 0 ? -1 : text.IndexOf("</Value>", start, StringComparison.Ordinal);
            if (end < 0)
            {
                return -1;
            }

            long seq;
            return long.TryParse(text.Substring(start + 1, end - start - 1).Trim(), NumberStyles.None, CultureInfo.InvariantCulture, out seq) ? seq : -1;
        }
    }

    /// <summary>Plain-language text for the player (chat and panel).</summary>
    public static class ArcadeText
    {
        public static string Refusal(string code)
        {
            switch (code)
            {
                case "arcade-disabled": return "The arcade is switched off on this cluster.";
                case "already-claimed": return "You have already claimed today's gift. Come back tomorrow.";
                case "at-free-cap": return "Your free tokens are at the cap. Play some games first.";
                case "not-home-node": return "Tokens can be bought and cashed out only on a home server, not here.";
                case "banking-reconnecting": return "Banking is reconnecting after a server start. Try again in a minute.";
                case "banking-busy": return "Another banking order is in progress. Try again in a moment.";
                case "buying-disabled": return "Buying tokens is switched off on this cluster.";
                case "not-enough-cashable": return "You don't have that many bought tokens to cash out.";
                case "not-enough-credits": return "You don't have enough Space Credits.";
                case "cashout-blocked": return "Cash-out is blocked for your account. Ask an admin.";
                case "tokens-range": return "That amount is out of range.";
                case "buy-daily-cap": return "That would pass today's purchase limit.";
                case "cashout-daily-cap": return "That would pass today's cash-out limit.";
                case "cashout-cluster-cap": return "The cluster's cash-out limit for today is reached.";
                case "node-retired": return "This server is retired from banking.";
                case "no-identity": return "Spawn in first, then try again.";
                case "banking-unavailable": return "Banking is unavailable on this server build.";
                case "game-closed": return "That game is not open yet.";
                case "game-not-here": return "That game is not open on this server.";
                case "hand-in-progress": return "Finish your blackjack hand first: !arcade hit or !arcade stand.";
                case "hand-settled": return "That hand is over. Deal a new one with !arcade blackjack <stake>.";
                case "no-hand": return "You have no blackjack hand. Deal one with !arcade blackjack <stake>.";
                case "bet-range": return "That stake is outside this table's limits.";
                case "not-enough-tokens": return "You don't have that many tokens.";
                case "not-enough-bought": return "A wager takes bought tokens, and you don't have that many.";
                case "loss-limit": return "That would pass your daily loss limit.";
                case "self-excluded": return "You have excluded yourself from games with a stake.";
                case "exclusion-days": return "Exclude yourself for 1, 7 or 30 days, or forever.";
                case "limit-range": return "That limit is out of range.";
                case "level": return "Pick a level: easy, medium or hard.";
                case "illegal-move": return "That move is not legal here.";
                case "not-your-turn": return "It is not your move.";
                case "not-seated": return "You are not playing in that game.";
                case "game-over": return "That game is over.";
                case "not-invited": return "You have no invitation to that game.";
                case "invite-expired": return "That invitation has expired.";
                case "too-many-rooms": return "You are already in 3 games. Finish one first.";
                case "no-room": return "No chess game found. Start one with !arcade chess ai easy.";
                case "opponent": return "Invite someone else, by Steam ID.";
                case "no-run": return "That snake run is unknown on this server.";
                case "run-finished": return "That run has already been counted.";
                case "not-your-run": return "That run is someone else's.";
                case "no-game": return "There is no such game.";
                case "no-puzzle": return "Start a game first (new).";
                case "peg": return "Pegs are numbered 1 to 3.";
                case "same-peg": return "Pick two different pegs.";
                case "empty-peg": return "That peg is empty.";
                case "bigger-on-smaller": return "A bigger disk can't go on a smaller one.";
                case "cell": return "Name a cell on the board, for example E5.";
                case "flagged": return "That cell is flagged. Flag it again to take the flag off.";
                case "already-open": return "That cell is already open.";
                case "action": return "That action is not known.";
                case "bets": return "Place 1 to 8 bets, each as <bet> <tokens>, for example: !arcade roulette red 10 17 5.";
                case "bet": return "Bets: a number 0-36, red, black, odd, even, low, high, dozen1-3 or column1-3.";
                case "tokens": return "Each bet needs at least 1 token.";
                case "hilo-in-progress": return "Finish your Hi-Lo hand first: !arcade hilo higher, lower or cash.";
                case "no-hilo": return "You have no Hi-Lo hand. Deal one with !arcade hilo <stake>.";
                case "no-higher": return "No card left is higher: call lower or cash out.";
                case "no-lower": return "No card left is lower: call higher or cash out.";
                case "no-call-yet": return "Make a call first: !arcade hilo higher or lower.";
                case "not-your-node": return "That game was started on another server. Finish it there.";
                case "dice-in-progress": return "Finish your game of 10,000 first: !arcade dice roll <dice> or !arcade dice bank.";
                case "no-dice": return "You have no game of 10,000. Start one with !arcade dice <entry>.";
                case "not-rolled": return "Those dice are not all in your roll.";
                case "not-scoring": return "Every die you set aside must score (1s, 5s, three of a kind or a straight).";
                case "nothing-to-bank": return "Nothing to bank yet: set some scoring dice aside.";
                case "already-seated": return "You are already at a hold'em table. Leave it first: !arcade holdem leave.";
                case "buy-in-range": return "That buy-in is outside this table's range (20 to 200 big blinds).";
                case "table-full": return "That table is full.";
                case "not-started": return "The game starts when every seat is taken.";
                case "already-bet": return "Your bets for this spin are down. Wait for the spin: !arcade wheel spin.";
                case "no-bets": return "Place a bet first: !arcade wheel bet <bet> <tokens>.";
                case "betting-closed": return "Betting on this spin has closed. Bet on the next one after the spin.";
                case "wheel-full": return "Every place at this spin is taken. Bet on the next one.";
                case "stale-action": return "The hand has moved on. Look again: !arcade holdem.";
                case "leaving": return "You are leaving this table when the hand ends.";
                case "table-closed": return "That table has closed.";
                case "no-table": return "No such table. See !arcade holdem tables.";
                case "cannot-check": return "You can't check: call, raise or fold.";
                case "nothing-to-call": return "Nothing to call: check or raise.";
                case "raise-too-small": return "That raise is too small (at least the last raise, or all-in).";
                case "cannot-raise": return "The betting isn't open to you again (a short all-in): call or fold.";
                case "not-enough-chips": return "You don't have that many chips on the table.";
                case "blinds": return "The small blind must be 1 to 1,000 tokens.";
                case "seats": return "A table has 2 to 8 seats.";
                default: return "The arcade could not do that (" + code + ").";
            }
        }

        public static long Number(Dictionary<string, object> json, string key)
        {
            object value;
            return json != null && json.TryGetValue(key, out value) && value != null ? Convert.ToInt64(value, CultureInfo.InvariantCulture) : 0;
        }

        public static string Wallet(Dictionary<string, object> wallet)
        {
            var text = new StringBuilder();
            // Switched off: say so first and keep the balances (they are kept),
            // but offer no gift and no prices.
            object enabledValue;
            var enabled = wallet == null || !wallet.TryGetValue("enabled", out enabledValue) || enabledValue == null
                || Convert.ToBoolean(enabledValue, CultureInfo.InvariantCulture);
            if (!enabled)
            {
                text.Append(Refusal("arcade-disabled")).Append('\n');
            }

            text.Append("Tokens: ").Append(Number(wallet, "bonus")).Append(" free, ")
                .Append(Number(wallet, "cashable")).Append(" bought");
            var arriving = Number(wallet, "arriving");
            if (arriving > 0)
            {
                text.Append(", ").Append(arriving).Append(" arriving with the next server save");
            }

            var held = Number(wallet, "held");
            if (held > 0)
            {
                text.Append(", ").Append(held).Append(" being cashed out");
            }

            text.Append('.');
            var debt = Number(wallet, "debtCredits");
            if (debt > 0)
            {
                text.Append(" You owe ").Append(debt.ToString("N0", CultureInfo.InvariantCulture)).Append(" SC, repaid from your next cash-out.");
            }

            object claimed;
            if (enabled && wallet != null && wallet.TryGetValue("giftClaimedToday", out claimed) && !Convert.ToBoolean(claimed, CultureInfo.InvariantCulture))
            {
                text.Append(" Today's gift is waiting: !arcade gift");
            }

            if (enabled)
            {
                text.Append("\nBuy ").Append(Number(wallet, "buyRateSc").ToString("N0", CultureInfo.InvariantCulture))
                    .Append(" SC, cash out ").Append(Number(wallet, "sellRateSc").ToString("N0", CultureInfo.InvariantCulture)).Append(" SC per token.");
            }
            object notices;
            var list = wallet != null && wallet.TryGetValue("notices", out notices) ? notices as object[] : null;
            if (list == null && wallet != null && wallet.TryGetValue("notices", out notices))
            {
                var array = notices as System.Collections.ArrayList;
                list = array != null ? array.ToArray() : null;
            }

            if (list != null)
            {
                foreach (var item in list)
                {
                    var notice = item as Dictionary<string, object>;
                    if (notice != null)
                    {
                        text.Append("\nNotice: ").Append(Convert.ToString(notice["text"], CultureInfo.InvariantCulture));
                    }
                }
            }

            return text.ToString();
        }

        /// <summary>The highest notice number in a wallet, to acknowledge after showing it.</summary>
        public static long LastNotice(Dictionary<string, object> wallet)
        {
            object notices;
            if (wallet == null || !wallet.TryGetValue("notices", out notices) || notices == null)
            {
                return 0;
            }

            long last = 0;
            foreach (var item in (System.Collections.IEnumerable)notices)
            {
                var notice = item as Dictionary<string, object>;
                if (notice != null)
                {
                    last = Math.Max(last, Number(notice, "seq"));
                }
            }

            return last;
        }
    }

    /// <summary>
    /// The wallet snapshot slot for L7's panel (<see cref="Slot"/> =
    /// <c>Func&lt;string, IDictionary&lt;string, object&gt;&gt;</c>, keyed by Steam ID).
    /// Never blocks: it answers from a cache, and a missing or stale entry
    /// starts one background fetch and answers <c>state = "loading"</c> (with
    /// the old values, if any). Actions stay on <c>ext.arcade.*</c> through
    /// Commands' invoke; <see cref="Invalidate"/> runs after each one.
    /// Snapshot: <c>schema</c>, <c>state</c> ("ready" | "loading" | "unavailable"),
    /// <c>steamId</c>, <c>balance</c> (free + bought + arriving), <c>free</c>,
    /// <c>bought</c>, <c>arriving</c>, <c>held</c>, <c>debtCredits</c>,
    /// <c>buyPrice</c> and <c>sellPrice</c> (SC per token), <c>buyingEnabled</c>,
    /// <c>banking</c> ("open" | "reconnecting" | "closed" | "unavailable"),
    /// <c>giftClaimedToday</c>, <c>dailyGift</c>, <c>freeCap</c>, <c>notices</c>
    /// (texts), <c>atUnixMs</c>, and <c>history</c>: up to 20 rows
    /// <c>{atUnixMs, kind, amount, balanceAfter}</c>, newest first.
    /// A2 adds <c>games</c>: <c>{id, title, category, players, state}</c> per
    /// game, <c>state</c> "open" or "closed" on this node (cached 30 s).
    /// A3 adds <c>prizesThisWeek</c> (bool): the owner's prize switch, from the same fetch; absent when unknown.
    /// </summary>
    public sealed class WalletCache
    {
        public const string Slot = "heimdall.arcade.v1.wallet";
        public const string Schema = "heimdall.arcade.wallet.v1";
        public const int MaxEntries = 256;
        public const long FreshMs = 10000;
        public const int HistoryRows = 20;

        private sealed class Entry
        {
            public Dictionary<string, object> Snapshot;
            public long FetchedMs;
            public bool Fetching;
        }

        private readonly Dictionary<string, Entry> _entries = new Dictionary<string, Entry>(StringComparer.Ordinal);
        private readonly object _gate = new object();

        /// <summary>Fetches (wallet, history) for a Steam ID, on a worker thread. A null wallet means unavailable.</summary>
        public Func<string, KeyValuePair<Dictionary<string, object>, System.Collections.IList>> Fetch;

        /// <summary>The node's banking state for the snapshot.</summary>
        public Func<string> Banking;

        /// <summary>A2: the node's games list (the snapshot's <c>games</c> field); null leaves it out.</summary>
        public GamesList Games;

        /// <summary>Runs work off the caller's thread (the ThreadPool in the plugin; inline in tests).</summary>
        public Action<Action> Background = delegate(Action work) { ThreadPool.QueueUserWorkItem(delegate { work(); }); };

        public Func<long> NowMs = delegate { return DateTime.UtcNow.Ticks / TimeSpan.TicksPerMillisecond; };

        private static Dictionary<string, object> Bare(string steam, string state)
        {
            return new Dictionary<string, object> { { "schema", Schema }, { "state", state }, { "steamId", steam ?? string.Empty } };
        }

        public IDictionary<string, object> Get(string steam)
        {
            ulong parsed;
            if (string.IsNullOrEmpty(steam) || !ulong.TryParse(steam, NumberStyles.None, CultureInfo.InvariantCulture, out parsed) || parsed == 0)
            {
                return Bare(steam, "unavailable");
            }

            var start = false;
            lock (_gate)
            {
                Entry entry;
                if (!_entries.TryGetValue(steam, out entry))
                {
                    if (_entries.Count >= MaxEntries)
                    {
                        Evict();
                    }

                    entry = new Entry { FetchedMs = long.MinValue / 2 };
                    _entries[steam] = entry;
                }

                if (entry.Snapshot != null && NowMs() - entry.FetchedMs < FreshMs)
                {
                    return new Dictionary<string, object>(entry.Snapshot);
                }

                if (!entry.Fetching)
                {
                    entry.Fetching = true;
                    start = true;
                }
            }

            if (start)
            {
                Background(delegate { Refresh(steam); });
            }

            lock (_gate)
            {
                Entry entry;
                if (!_entries.TryGetValue(steam, out entry) || entry.Snapshot == null)
                {
                    return Bare(steam, "loading");
                }

                var copy = new Dictionary<string, object>(entry.Snapshot);
                if (NowMs() - entry.FetchedMs >= FreshMs)
                {
                    copy["state"] = "loading";
                }

                return copy;
            }
        }

        /// <summary>Mark a player's entry stale (after a gift or an order), so the next read refetches.</summary>
        public void Invalidate(string steam)
        {
            lock (_gate)
            {
                Entry entry;
                if (steam != null && _entries.TryGetValue(steam, out entry))
                {
                    entry.FetchedMs = long.MinValue / 2;
                }
            }
        }

        private void Refresh(string steam)
        {
            Dictionary<string, object> snapshot;
            try
            {
                var fetched = Fetch(steam);
                snapshot = fetched.Key == null ? Bare(steam, "unavailable") : Build(steam, fetched.Key, fetched.Value, Banking == null ? "closed" : Banking(), NowMs());
                var games = Games == null ? null : Games.Get();
                if (games != null && fetched.Key != null)
                {
                    snapshot["games"] = games;
                    // A3: the owner's prize switch, for L7's Games page; left out when unknown.
                    var prizes = Games.PrizesThisWeek;
                    if (prizes.HasValue)
                    {
                        snapshot["prizesThisWeek"] = prizes.Value;
                    }
                }
            }
            catch (Exception)
            {
                snapshot = Bare(steam, "unavailable");
            }

            lock (_gate)
            {
                Entry entry;
                if (!_entries.TryGetValue(steam, out entry))
                {
                    entry = new Entry();
                    _entries[steam] = entry;
                }

                entry.Snapshot = snapshot;
                // An unavailable answer is retried after 2 s rather than the full freshness window.
                entry.FetchedMs = (string)snapshot["state"] == "ready" ? NowMs() : NowMs() - FreshMs + 2000;
                entry.Fetching = false;
            }
        }

        private void Evict()
        {
            string oldest = null;
            var at = long.MaxValue;
            foreach (var pair in _entries)
            {
                if (!pair.Value.Fetching && pair.Value.FetchedMs < at)
                {
                    at = pair.Value.FetchedMs;
                    oldest = pair.Key;
                }
            }

            if (oldest != null)
            {
                _entries.Remove(oldest);
            }
        }

        /// <summary>The snapshot from the Controller's wallet and history (newest first).</summary>
        public static Dictionary<string, object> Build(string steam, Dictionary<string, object> wallet, System.Collections.IList history, string banking, long nowMs)
        {
            var free = ArcadeText.Number(wallet, "bonus");
            var bought = ArcadeText.Number(wallet, "cashable");
            var arriving = ArcadeText.Number(wallet, "arriving");
            var balance = free + bought + arriving;
            var rows = new List<object>();
            var after = balance;
            if (history != null)
            {
                foreach (var item in history)
                {
                    var row = item as Dictionary<string, object>;
                    if (row == null || rows.Count >= HistoryRows)
                    {
                        continue;
                    }

                    // Tokens the player owns: free, bought and arriving (held ones are leaving).
                    var amount = ArcadeText.Number(row, "bonus") + ArcadeText.Number(row, "cashable") + ArcadeText.Number(row, "arriving");
                    rows.Add(new Dictionary<string, object>
                    {
                        { "atUnixMs", ArcadeText.Number(row, "atUnixMs") },
                        { "kind", Convert.ToString(row["kind"], CultureInfo.InvariantCulture) },
                        { "amount", amount },
                        { "balanceAfter", after }
                    });
                    after -= amount;
                }
            }

            var notices = new List<object>();
            object list;
            if (wallet.TryGetValue("notices", out list) && list is System.Collections.IEnumerable)
            {
                foreach (var item in (System.Collections.IEnumerable)list)
                {
                    var notice = item as Dictionary<string, object>;
                    if (notice != null)
                    {
                        notices.Add(Convert.ToString(notice["text"], CultureInfo.InvariantCulture));
                    }
                }
            }

            object claimed;
            object buying;
            return new Dictionary<string, object>
            {
                { "schema", Schema }, { "state", "ready" }, { "steamId", steam },
                { "balance", balance }, { "free", free }, { "bought", bought }, { "arriving", arriving },
                { "held", ArcadeText.Number(wallet, "held") }, { "debtCredits", ArcadeText.Number(wallet, "debtCredits") },
                { "buyPrice", ArcadeText.Number(wallet, "buyRateSc") }, { "sellPrice", ArcadeText.Number(wallet, "sellRateSc") },
                { "buyingEnabled", wallet.TryGetValue("buyingEnabled", out buying) && Convert.ToBoolean(buying, CultureInfo.InvariantCulture) },
                { "banking", banking },
                { "giftClaimedToday", wallet.TryGetValue("giftClaimedToday", out claimed) && Convert.ToBoolean(claimed, CultureInfo.InvariantCulture) },
                { "dailyGift", ArcadeText.Number(wallet, "dailyGift") }, { "freeCap", ArcadeText.Number(wallet, "freeCap") },
                { "notices", notices.ToArray() }, { "history", rows.ToArray() }, { "atUnixMs", nowMs }
            };
        }
    }

    /// <summary>
    /// The node's banking lane (design §2.6, §2.7, §2.7a). One worker thread
    /// talks to the Controller; the game thread applies tickets in
    /// <see cref="GameTick"/>. Orders run strictly one at a time: begin, apply
    /// in one tick, report (retried with the same request ID until the
    /// Controller answers), then the next. Banking is closed after every boot
    /// until the reconcile and its re-applications are done.
    /// Engine-free: the offline suite runs it against the real Controller.
    /// </summary>
    public sealed class BankingLane : IDisposable
    {
        public const int ReportRetryMilliseconds = 2000;
        public const int SaveCheckMilliseconds = 15000;

        private readonly BridgeClient _client;
        private readonly Action<string, string[]> _log;
        private readonly Queue<Action> _jobs = new Queue<Action>();
        private readonly object _gate = new object();
        private readonly AutoResetEvent _wake = new AutoResetEvent(false);
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private Thread _thread;

        // The ticket handed to the game thread, and its result.
        private Ticket _pending;
        private ApplyResult _result;
        private readonly ManualResetEvent _applied = new ManualResetEvent(false);

        private volatile string _state = "closed";
        private long _worldSeq = -1;
        private long _savedSeq = -1;
        private long _lastSaveCheck;

        /// <summary>Reads the bank_seq of the newest complete save on disk (-1 when unknown). Worker thread.</summary>
        public Func<long> SavedSeqProbe;

        public BankingLane(BridgeClient client, Action<string, string[]> log)
        {
            _client = client;
            _log = log;
        }

        /// <summary><c>closed</c>, <c>reconciling</c>, <c>open</c> or <c>closed:&lt;reason&gt;</c>.</summary>
        public string State
        {
            get { return _state; }
        }

        public long WorldSeq
        {
            get { return Interlocked.Read(ref _worldSeq); }
        }

        public long SavedSeq
        {
            get { return Interlocked.Read(ref _savedSeq); }
        }

        public void Start()
        {
            _thread = new Thread(Run) { IsBackground = true, Name = "heimdall-arcade-bank" };
            _thread.Start();
        }

        /// <summary>Game thread: apply the waiting ticket, if any, in this tick.</summary>
        public void GameTick(IBank bank, IWorldSeq world)
        {
            Ticket ticket;
            lock (_gate)
            {
                ticket = _pending;
                _pending = null;
            }

            if (ticket == null)
            {
                return;
            }

            ApplyResult result;
            try
            {
                result = TicketApplier.Apply(ticket, bank, world);
            }
            catch (Exception error)
            {
                result = new ApplyResult { Reason = "error:" + error.GetType().Name };
            }

            if (result.Done)
            {
                Interlocked.Exchange(ref _worldSeq, result.WorldBankSeq);
            }

            lock (_gate)
            {
                _result = result;
            }

            _applied.Set();
        }

        /// <summary>The world is loaded: reconcile, then open banking.</summary>
        public void Reconcile(long worldSeq)
        {
            Interlocked.Exchange(ref _worldSeq, worldSeq);
            Interlocked.Exchange(ref _savedSeq, worldSeq);
            _state = "reconciling";
            Enqueue(delegate { RunReconcile(); });
        }

        /// <summary>Start a buy or cash-out; <paramref name="reply"/> gets the player's text once.</summary>
        public void Order(string requestId, string steam, long identity, string kind, long tokens, Action<bool, string> reply)
        {
            Enqueue(delegate { RunOrder(requestId, steam, identity, kind, tokens, reply); });
        }

        private void Enqueue(Action job)
        {
            lock (_gate) _jobs.Enqueue(job);
            _wake.Set();
        }

        private void Run()
        {
            while (!_stop.WaitOne(0))
            {
                Action job = null;
                lock (_gate)
                {
                    if (_jobs.Count > 0)
                    {
                        job = _jobs.Dequeue();
                    }
                }

                try
                {
                    if (job != null)
                    {
                        job();
                        continue;
                    }

                    CheckSaved(false);
                }
                catch (Exception error)
                {
                    Log("arcade-lane-error", "error", error.GetType().Name + ": " + error.Message);
                }

                WaitHandle.WaitAny(new WaitHandle[] { _stop, _wake }, 1000);
            }
        }

        private void RunReconcile()
        {
            while (!_stop.WaitOne(0))
            {
                var body = new Dictionary<string, object> { { "worldBankSeq", WorldSeq } };
                var result = _client.Post("/v1/arcade/node/reconcile", body);
                if (result.Outcome == BridgeOutcome.Uncertain)
                {
                    _stop.WaitOne(ReportRetryMilliseconds);
                    continue;
                }

                if (result.Outcome == BridgeOutcome.Refused)
                {
                    _state = "closed:" + Code(result);
                    Log("arcade-reconcile-refused", "status", result.Status.ToString(CultureInfo.InvariantCulture), "error", Code(result));
                    return;
                }

                var apply = Items(result.Json, "apply");
                Log("arcade-reconcile", "worldBankSeq", WorldSeq.ToString(CultureInfo.InvariantCulture), "apply", apply.Count.ToString(CultureInfo.InvariantCulture),
                    "voided", Items(result.Json, "voided").Count.ToString(CultureInfo.InvariantCulture), "settled", Items(result.Json, "settled").Count.ToString(CultureInfo.InvariantCulture));
                foreach (var item in apply)
                {
                    var ticket = Ticket.FromJson(item as Dictionary<string, object>);
                    if (ticket == null)
                    {
                        _state = "closed:bad-ticket";
                        return;
                    }

                    var applied = ApplyOnGameThread(ticket);
                    if (applied == null)
                    {
                        return;
                    }

                    var report = Report(ticket, applied, NewRequestId());
                    if (report == null || !applied.Done)
                    {
                        // A re-application that did not happen keeps banking closed;
                        // the next boot (or a retry) repeats the reconcile.
                        _state = "closed:reapply-" + (applied.Reason ?? "refused");
                        return;
                    }

                    Log("arcade-reapplied", "seq", ticket.Seq.ToString(CultureInfo.InvariantCulture), "kind", ticket.Kind, "steam", ticket.Steam,
                        "credits", applied.CreditsMoved.ToString(CultureInfo.InvariantCulture));
                }

                _state = "open";
                Log("arcade-banking-open", "worldBankSeq", WorldSeq.ToString(CultureInfo.InvariantCulture));
                return;
            }
        }

        private void RunOrder(string requestId, string steam, long identity, string kind, long tokens, Action<bool, string> reply)
        {
            if (_state != "open")
            {
                Reply(reply, false, ArcadeText.Refusal("banking-reconnecting"));
                return;
            }

            var body = new Dictionary<string, object>
            {
                { "requestId", requestId }, { "steam", steam }, { "identity", identity.ToString(CultureInfo.InvariantCulture) },
                { "kind", kind }, { "tokens", tokens }
            };
            var begun = _client.Post("/v1/arcade/node/orders", body);
            if (begun.Outcome == BridgeOutcome.Refused)
            {
                Reply(reply, false, ArcadeText.Refusal(Code(begun)));
                return;
            }

            if (begun.Outcome == BridgeOutcome.Uncertain)
            {
                // The order may exist; the same request ID replays it on the
                // next try, and a crash leaves it to the reconcile.
                begun = Retry("/v1/arcade/node/orders", body);
                if (begun == null || begun.Outcome != BridgeOutcome.Accepted)
                {
                    Reply(reply, false, "The Controller did not answer. Nothing was charged; try again.");
                    return;
                }
            }

            var ticket = Ticket.FromJson(begun.Json != null && begun.Json.ContainsKey("ticket") ? begun.Json["ticket"] as Dictionary<string, object> : null);
            if (ticket == null)
            {
                Reply(reply, false, "The Controller sent an unreadable order.");
                return;
            }

            var applied = ApplyOnGameThread(ticket);
            if (applied == null)
            {
                return;
            }

            var report = Report(ticket, applied, NewRequestId());
            Log("arcade-order", "seq", ticket.Seq.ToString(CultureInfo.InvariantCulture), "kind", ticket.Kind, "steam", ticket.Steam,
                "tokens", ticket.Tokens.ToString(CultureInfo.InvariantCulture), "done", applied.Done ? "true" : "false", "reason", applied.Reason ?? string.Empty,
                "report", report == null ? "refused" : Convert.ToString(report["outcome"], CultureInfo.InvariantCulture));
            if (!applied.Done)
            {
                Reply(reply, false, ArcadeText.Refusal(applied.Reason == "not-enough-credits" ? "not-enough-credits" : "banking-unavailable"));
                return;
            }

            if (report == null)
            {
                _state = "closed:report-refused";
                Reply(reply, false, "The order could not be confirmed. An admin has been told.");
                return;
            }

            var wallet = report.ContainsKey("wallet") ? report["wallet"] as Dictionary<string, object> : null;
            var credits = applied.CreditsMoved.ToString("N0", CultureInfo.InvariantCulture);
            Reply(reply, true, kind == "buy"
                ? "Bought " + ticket.Tokens + " tokens for " + credits + " SC. They arrive with the next server save.\n" + ArcadeText.Wallet(wallet)
                : "Cashed out " + ticket.Tokens + " tokens: " + credits + " SC paid.\n" + ArcadeText.Wallet(wallet));
        }

        /// <summary>Hand the ticket to the game thread and wait for its tick. Null when stopping.</summary>
        private ApplyResult ApplyOnGameThread(Ticket ticket)
        {
            _applied.Reset();
            lock (_gate)
            {
                _pending = ticket;
                _result = null;
            }

            while (WaitHandle.WaitAny(new WaitHandle[] { _stop, _applied }) != 0)
            {
                lock (_gate)
                {
                    if (_result != null)
                    {
                        return _result;
                    }
                }
            }

            return null;
        }

        /// <summary>Report until the Controller answers. Null when refused or stopping.</summary>
        private Dictionary<string, object> Report(Ticket ticket, ApplyResult applied, string requestId)
        {
            var body = applied.Done
                ? new Dictionary<string, object> { { "requestId", requestId }, { "worldBankSeq", applied.WorldBankSeq }, { "creditsMoved", applied.CreditsMoved } }
                : new Dictionary<string, object> { { "requestId", requestId }, { "failed", true } };
            var path = "/v1/arcade/node/orders/" + ticket.Seq.ToString(CultureInfo.InvariantCulture) + "/applied";
            var result = Retry(path, body);
            if (result == null || result.Outcome != BridgeOutcome.Accepted)
            {
                Log("arcade-report-refused", "seq", ticket.Seq.ToString(CultureInfo.InvariantCulture), "status", result == null ? "stop" : result.Status.ToString(CultureInfo.InvariantCulture),
                    "error", result == null ? string.Empty : Code(result));
                return null;
            }

            return result.Json;
        }

        /// <summary>Post until Accepted or Refused, same bytes each time. Null when stopping.</summary>
        private BridgeResult Retry(string path, Dictionary<string, object> body)
        {
            while (true)
            {
                var result = _client.Post(path, body);
                if (result.Outcome != BridgeOutcome.Uncertain)
                {
                    return result;
                }

                if (_stop.WaitOne(ReportRetryMilliseconds))
                {
                    return null;
                }
            }
        }

        /// <summary>Settle orders a save on disk now holds (worker thread).</summary>
        public void CheckSaved(bool force)
        {
            var now = Environment.TickCount;
            if (!force && unchecked(now - _lastSaveCheck) < SaveCheckMilliseconds)
            {
                return;
            }

            _lastSaveCheck = now;
            if (_state != "open" || SavedSeqProbe == null || SavedSeq >= WorldSeq)
            {
                return;
            }

            var saved = SavedSeqProbe();
            if (saved <= SavedSeq || saved > WorldSeq)
            {
                return;
            }

            var result = _client.Post("/v1/arcade/node/saved", new Dictionary<string, object> { { "savedBankSeq", saved } });
            if (result.Outcome == BridgeOutcome.Accepted)
            {
                Interlocked.Exchange(ref _savedSeq, saved);
                Log("arcade-saved", "savedBankSeq", saved.ToString(CultureInfo.InvariantCulture), "settled", Items(result.Json, "settled").Count.ToString(CultureInfo.InvariantCulture));
            }
        }

        private static void Reply(Action<bool, string> reply, bool ok, string text)
        {
            try
            {
                reply(ok, text);
            }
            catch (Exception)
            {
            }
        }

        public static string Code(BridgeResult result)
        {
            var code = result != null && result.Json != null && result.Json.ContainsKey("error") ? Convert.ToString(result.Json["error"], CultureInfo.InvariantCulture) : null;
            return string.IsNullOrEmpty(code) ? "http-" + (result == null ? 0 : result.Status).ToString(CultureInfo.InvariantCulture) : code;
        }

        public static System.Collections.IList Items(Dictionary<string, object> json, string key)
        {
            object value;
            if (json != null && json.TryGetValue(key, out value))
            {
                var list = value as System.Collections.IList;
                if (list != null)
                {
                    return list;
                }
            }

            return new object[0];
        }

        public static string NewRequestId()
        {
            return Guid.NewGuid().ToString("N");
        }

        private void Log(string name, params string[] pairs)
        {
            try
            {
                if (_log != null)
                {
                    _log(name, pairs);
                }
            }
            catch (Exception)
            {
            }
        }

        public void Dispose()
        {
            _stop.Set();
            _applied.Set();
            if (_thread != null && !_thread.Join(5000))
            {
                Log("arcade-lane-stop-timeout");
            }
        }
    }
}
