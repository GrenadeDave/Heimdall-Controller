using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Destination
{
    /// <summary>One move the Controller asked this node to send (L1-11).</summary>
    public sealed class LobbyMove
    {
        public string Order;
        public ulong SteamId;
        public string Address;
        public string Kind;
    }

    /// <summary>What the lobby shows one held player now.</summary>
    public sealed class LobbyNotice
    {
        public ulong SteamId;
        public string State;
        public string Text;
    }

    public sealed class LobbyOrders
    {
        public bool Active;
        public readonly List<LobbyMove> Moves = new List<LobbyMove>();
        public readonly List<LobbyNotice> Notices = new List<LobbyNotice>();
    }

    public enum NoticeAction
    {
        None,
        Notify,

        /// <summary>The state changed (or first sight): a chat line as well as the notification.</summary>
        NotifyAndChat
    }

    /// <summary>
    /// The restart lobby's plugin-side bookkeeping, with no engine references
    /// (compiled as shipped by verification/Test-LobbyBook.ps1):
    /// - parse <c>heimdall.lobby-orders.v1</c>;
    /// - send each order once, even when a poll repeats it before its ack;
    /// - pace notices: a notification every <see cref="NotifyEvery"/>, a chat
    ///   line when a player's state changes;
    /// - build the <c>heimdall.lobby-ack.v1</c> body.
    /// Only connections move. Nothing here reads or writes a character.
    /// </summary>
    public sealed class LobbyBook
    {
        public const string OrdersSchema = "heimdall.lobby-orders.v1";
        public const string AckSchema = "heimdall.lobby-ack.v1";
        public const int MaxMoves = 512;
        public const int MaxNotices = 2048;
        public const int MaxTextChars = 400;
        public const int MaxRemembered = 8192;
        public static readonly TimeSpan NotifyEvery = TimeSpan.FromSeconds(8);

        private readonly HashSet<string> _sent = new HashSet<string>(StringComparer.Ordinal);
        private readonly Queue<string> _sentOrder = new Queue<string>();
        private readonly Dictionary<ulong, KeyValuePair<string, DateTime>> _shown = new Dictionary<ulong, KeyValuePair<string, DateTime>>();

        /// <summary>True the first time an order is seen; false for a repeat.</summary>
        public bool FirstTime(string order)
        {
            if (string.IsNullOrEmpty(order) || !_sent.Add(order))
            {
                return false;
            }

            _sentOrder.Enqueue(order);
            while (_sentOrder.Count > MaxRemembered)
            {
                _sent.Remove(_sentOrder.Dequeue());
            }

            return true;
        }

        public NoticeAction Due(ulong steam, string state, DateTime nowUtc)
        {
            KeyValuePair<string, DateTime> last;
            if (!_shown.TryGetValue(steam, out last) || !string.Equals(last.Key, state, StringComparison.Ordinal))
            {
                _shown[steam] = new KeyValuePair<string, DateTime>(state, nowUtc);
                return NoticeAction.NotifyAndChat;
            }

            if (nowUtc - last.Value < NotifyEvery)
            {
                return NoticeAction.None;
            }

            _shown[steam] = new KeyValuePair<string, DateTime>(state, nowUtc);
            return NoticeAction.Notify;
        }

        /// <summary>Forget players no longer in the notice list.</summary>
        public void Keep(ICollection<ulong> current)
        {
            var gone = new List<ulong>();
            foreach (var steam in _shown.Keys)
            {
                if (!current.Contains(steam))
                {
                    gone.Add(steam);
                }
            }

            foreach (var steam in gone)
            {
                _shown.Remove(steam);
            }
        }

        /// <summary>Null when the body is not a valid orders document.</summary>
        public static LobbyOrders Parse(Dictionary<string, object> json)
        {
            if (json == null || Text(json, "schema") != OrdersSchema)
            {
                return null;
            }

            var orders = new LobbyOrders();
            object active;
            orders.Active = json.TryGetValue("active", out active) && active is bool && (bool)active;
            foreach (var item in List(json, "moves", MaxMoves))
            {
                ulong steam;
                var move = new LobbyMove
                {
                    Order = Text(item, "order"),
                    Address = Text(item, "address"),
                    Kind = Text(item, "kind")
                };
                if (!TransferWire.IsDecimal(move.Order) || move.Order.Length > 20 ||
                    !ulong.TryParse(Text(item, "steamId"), NumberStyles.None, CultureInfo.InvariantCulture, out steam) ||
                    steam == 0 || !HeimdallClient.HeimdallMoveMessage.ValidAddress(move.Address) ||
                    (move.Kind != "to-lobby" && move.Kind != "home"))
                {
                    continue;
                }

                move.SteamId = steam;
                orders.Moves.Add(move);
            }

            foreach (var item in List(json, "notices", MaxNotices))
            {
                ulong steam;
                if (!ulong.TryParse(Text(item, "steamId"), NumberStyles.None, CultureInfo.InvariantCulture, out steam) || steam == 0)
                {
                    continue;
                }

                var text = Clean(Text(item, "text"));
                if (text.Length == 0)
                {
                    continue;
                }

                orders.Notices.Add(new LobbyNotice { SteamId = steam, State = Text(item, "state"), Text = text });
            }

            return orders;
        }

        public static string AckBody(IList<KeyValuePair<string, bool>> acks)
        {
            var list = new List<object>();
            foreach (var ack in acks)
            {
                list.Add(new Dictionary<string, object> { { "order", ack.Key }, { "sent", ack.Value } });
            }

            return new JavaScriptSerializer().Serialize(new Dictionary<string, object>
            {
                { "schema", AckSchema },
                { "orders", list }
            });
        }

        /// <summary>Display text: no control characters, capped.</summary>
        public static string Clean(string text)
        {
            if (string.IsNullOrEmpty(text))
            {
                return string.Empty;
            }

            var builder = new StringBuilder(Math.Min(text.Length, MaxTextChars));
            foreach (var character in text)
            {
                if (builder.Length >= MaxTextChars)
                {
                    break;
                }

                if (!char.IsControl(character))
                {
                    builder.Append(character);
                }
            }

            return builder.ToString().Trim();
        }

        private static IEnumerable<Dictionary<string, object>> List(Dictionary<string, object> json, string key, int cap)
        {
            object value;
            var items = json.TryGetValue(key, out value) ? value as System.Collections.IEnumerable : null;
            if (items == null || value is string)
            {
                yield break;
            }

            var count = 0;
            foreach (var item in items)
            {
                if (count++ >= cap)
                {
                    yield break;
                }

                var entry = item as Dictionary<string, object>;
                if (entry != null)
                {
                    yield return entry;
                }
            }
        }

        private static string Text(Dictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value is string ? (string)value : string.Empty;
        }
    }
}
