using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace Heimdall.Native.Panel
{
    // L7-06: the engine-free half of the Games page (the arcade wallet). L8's
    // arcade owns the token ledger, gifts, buying, cashing out and every game;
    // the panel only shows L8's snapshot (heimdall.arcade.v1.wallet, design
    // section 11b, WalletCache in ArcadeCore.cs). Read-only: no buy, sell,
    // claim or bet action is wired here. C# 5.

    /// <summary>One wallet history row: newest first.</summary>
    public sealed class GamesHistoryRow
    {
        public long AtUnixMs;
        public string Kind = string.Empty;
        public long Amount;
        public long BalanceAfter;
    }

    /// <summary>
    /// One game in the list: L8-A2's wallet field "games", five strings per row
    /// (id, title, category, players, state "open" or "closed"); absent while the
    /// wallet is loading or unavailable.
    /// </summary>
    public sealed class GamesGameRow
    {
        public string Id = string.Empty;
        public string Title = string.Empty;
        public string Category = string.Empty;
        public string Players = string.Empty;
        /// <summary>open, soon or closed (anything else is shown as soon).</summary>
        public string State = "soon";
        /// <summary>L7-14: L8's chat usage for the game ("!arcade blackjack <stake>"), for a game the panel has no view for.</summary>
        public string Play = string.Empty;
    }

    /// <summary>The player's arcade wallet, read from L8's snapshot.</summary>
    public sealed class GamesSnapshot
    {
        /// <summary>ready, loading or unavailable.</summary>
        public string State = "unavailable";
        public long Balance;
        public long Free;
        public long Bought;
        public long Arriving;
        public long Held;
        public long DailyGift;
        public bool GiftClaimedToday;
        public long FreeCap;
        /// <summary>L8's prizesThisWeek (the owner's weekly prize switch): "on", "off", or empty when the snapshot does not say.</summary>
        public string Prizes = string.Empty;
        public readonly List<string> Notices = new List<string>();
        public readonly List<GamesHistoryRow> History = new List<GamesHistoryRow>();
        public readonly List<GamesGameRow> Games = new List<GamesGameRow>();
    }

    public static class GamesView
    {
        /// <summary>L8's slot: Func&lt;string steamId, IDictionary&lt;string, object&gt;&gt;, never blocks.</summary>
        public const string WalletSlot = "heimdall.arcade.v1.wallet";
        public const string WalletSchema = "heimdall.arcade.wallet.v1";

        /// <summary>The page is off unless the owner sets HEIMDALL_PANEL_GAMES=1 (or on, true) on the node.</summary>
        public const string SwitchVariable = "HEIMDALL_PANEL_GAMES";
        public const string OffText = "The arcade is not open on this server.";
        public const string PlayMoneyText = "Chips are arcade play money. They are not real money and cannot be bought with real money.";
        public const int CooldownSeconds = 3;

        public const int MaxNotices = 4;
        public const int MaxHistory = 20;
        /// <summary>L7-14: every game is listed (the page pages them); A4 brings the count past 12.</summary>
        public const int MaxGames = 64;

        /// <summary>Rows are tagged by their first cell: notice, history or game.</summary>
        public static readonly string[] Header = { "kind", "a", "b", "c", "d" };
        public const int Columns = 5;

        /// <summary>Off unless "1", "on" or "true" (any case, spaces ignored).</summary>
        public static bool SwitchOn(string value)
        {
            if (value == null)
            {
                return false;
            }

            var word = value.Trim();
            return word == "1" || string.Equals(word, "on", StringComparison.OrdinalIgnoreCase) || string.Equals(word, "true", StringComparison.OrdinalIgnoreCase);
        }

        public static GamesSnapshot Read(IDictionary<string, object> data)
        {
            var snapshot = new GamesSnapshot();
            if (data == null)
            {
                return snapshot;
            }

            var schema = Text(data, "schema");
            if (schema.Length > 0 && schema != WalletSchema)
            {
                return snapshot;
            }

            var state = Text(data, "state");
            snapshot.State = state == "ready" || state == "loading" ? state : "unavailable";
            snapshot.Balance = Long(data, "balance");
            snapshot.Free = Long(data, "free");
            snapshot.Bought = Long(data, "bought");
            snapshot.Arriving = Long(data, "arriving");
            snapshot.Held = Long(data, "held");
            snapshot.DailyGift = Long(data, "dailyGift");
            snapshot.GiftClaimedToday = Flag(data, "giftClaimedToday");
            snapshot.FreeCap = Long(data, "freeCap");
            object prizes;
            if (data.TryGetValue("prizesThisWeek", out prizes) && prizes is bool)
            {
                snapshot.Prizes = (bool)prizes ? "on" : "off";
            }

            foreach (var item in List(data, "notices"))
            {
                var text = item == null ? string.Empty : GridTable.Clean(Convert.ToString(item, CultureInfo.InvariantCulture), 120);
                if (text.Length > 0 && snapshot.Notices.Count < MaxNotices)
                {
                    snapshot.Notices.Add(text);
                }
            }

            foreach (var item in List(data, "history"))
            {
                var row = item as IDictionary<string, object>;
                if (row == null || snapshot.History.Count >= MaxHistory)
                {
                    continue;
                }

                snapshot.History.Add(new GamesHistoryRow
                {
                    AtUnixMs = Long(row, "atUnixMs"),
                    Kind = GridTable.Clean(Text(row, "kind"), 24),
                    Amount = Long(row, "amount"),
                    BalanceAfter = Long(row, "balanceAfter")
                });
            }

            foreach (var item in List(data, "games"))
            {
                var row = item as IDictionary<string, object>;
                if (row == null || snapshot.Games.Count >= MaxGames)
                {
                    continue;
                }

                var id = Text(row, "id");
                var title = GridTable.Clean(Text(row, "title"), 32);
                if (id.Length == 0 || title.Length == 0)
                {
                    continue;
                }

                var gameState = Text(row, "state");
                snapshot.Games.Add(new GamesGameRow
                {
                    Id = GridTable.Clean(id, 32),
                    Title = title,
                    Category = GridTable.Clean(Text(row, "category"), 20),
                    Players = GridTable.Clean(Text(row, "players"), 12),
                    State = gameState == "open" || gameState == "closed" ? gameState : "soon",
                    Play = GridTable.Clean(Text(row, "play"), 120)
                });
            }

            return snapshot;
        }

        public static string Meta(GamesSnapshot snapshot)
        {
            return "state=" + snapshot.State + ";balance=" + N(snapshot.Balance) + ";free=" + N(snapshot.Free) + ";bought=" + N(snapshot.Bought)
                + ";arriving=" + N(snapshot.Arriving) + ";held=" + N(snapshot.Held) + ";dailyGift=" + N(snapshot.DailyGift)
                + ";giftToday=" + (snapshot.GiftClaimedToday ? "1" : "0") + ";freeCap=" + N(snapshot.FreeCap)
                + ";notices=" + N(snapshot.Notices.Count) + ";history=" + N(snapshot.History.Count) + ";gameCount=" + N(snapshot.Games.Count)
                + (snapshot.Prizes.Length > 0 ? ";prizes=" + snapshot.Prizes : string.Empty);
        }

        public static string[] Cells(GamesSnapshot snapshot)
        {
            var cells = new List<string>();
            foreach (var notice in snapshot.Notices)
            {
                cells.AddRange(new[] { "notice", notice, string.Empty, string.Empty, string.Empty });
            }

            foreach (var row in snapshot.History)
            {
                cells.AddRange(new[] { "history", N(row.AtUnixMs), row.Kind, N(row.Amount), N(row.BalanceAfter) });
            }

            foreach (var game in snapshot.Games)
            {
                cells.AddRange(new[] { "game", game.Id, game.Title, game.Category + (game.Players.Length > 0 ? "|" + game.Players : string.Empty), game.State });
                if (game.Play.Length > 0)
                {
                    // L7-14: the row after a game is its chat usage (older clients skip unknown kinds).
                    cells.AddRange(new[] { "play", game.Id, game.Play, string.Empty, string.Empty });
                }
            }

            return cells.ToArray();
        }

        /// <summary>The ledger's kinds in plain words (grant.daily, buy.*, sell.*, admin.*, debt.*).</summary>
        public static string KindLabel(string kind)
        {
            if (kind == "grant.daily")
            {
                return "Daily gift";
            }

            if (kind.StartsWith("buy.", StringComparison.Ordinal) || kind == "buy")
            {
                return kind == "buy.void" ? "Purchase voided" : "Bought";
            }

            if (kind.StartsWith("sell.", StringComparison.Ordinal) || kind == "sell")
            {
                return kind == "sell.release" ? "Cash-out returned" : "Cashed out";
            }

            if (kind.StartsWith("admin.", StringComparison.Ordinal))
            {
                return "Staff adjustment";
            }

            if (kind.StartsWith("debt.", StringComparison.Ordinal))
            {
                return "Debt";
            }

            return kind.Length == 0 ? "Change" : kind;
        }

        public static string Chips(long chips)
        {
            return chips.ToString("#,0", CultureInfo.InvariantCulture) + (chips == 1 || chips == -1 ? " chip" : " chips");
        }

        public static string ChatText(GamesSnapshot snapshot)
        {
            if (snapshot.State == "unavailable")
            {
                return "Your arcade wallet is unavailable right now.";
            }

            if (snapshot.State == "loading" && snapshot.Balance == 0 && snapshot.History.Count == 0)
            {
                return "Loading your arcade wallet...";
            }

            var text = new StringBuilder();
            text.Append("Arcade chips: ").Append(Chips(snapshot.Balance)).Append(" (free ").Append(N(snapshot.Free)).Append(", bought ").Append(N(snapshot.Bought));
            if (snapshot.Arriving > 0)
            {
                text.Append(", arriving ").Append(N(snapshot.Arriving));
            }

            text.Append("). Play money only.");
            if (snapshot.DailyGift > 0)
            {
                text.Append(snapshot.GiftClaimedToday ? " Daily gift claimed today." : " Daily gift: " + Chips(snapshot.DailyGift) + " (!arcade gift).");
            }

            if (snapshot.Games.Count > 0)
            {
                text.Append("\nGames: ");
                for (var i = 0; i < snapshot.Games.Count; i++)
                {
                    text.Append(i == 0 ? string.Empty : ", ").Append(snapshot.Games[i].Title).Append(snapshot.Games[i].State == "open" ? string.Empty : " (" + snapshot.Games[i].State + ")");
                }
            }

            return text.ToString();
        }

        private static string N(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        private static string Text(IDictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }

        private static bool Flag(IDictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value is bool && (bool)value;
        }

        private static long Long(IDictionary<string, object> data, string key)
        {
            object value;
            if (!data.TryGetValue(key, out value) || value == null || value is bool)
            {
                return 0;
            }

            try
            {
                return Convert.ToInt64(value, CultureInfo.InvariantCulture);
            }
            catch (Exception)
            {
                return 0;
            }
        }

        private static IEnumerable List(IDictionary<string, object> data, string key)
        {
            object value;
            if (data.TryGetValue(key, out value) && value is IEnumerable && !(value is string))
            {
                return (IEnumerable)value;
            }

            return new object[0];
        }
    }
}
