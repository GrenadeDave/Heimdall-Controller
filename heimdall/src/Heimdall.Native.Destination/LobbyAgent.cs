using System;
using System.Collections.Generic;
using System.Threading;
using Sandbox.Game;
using Sandbox.Game.World;
using Sandbox.ModAPI;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// L1-11 restart lobby, the node side. A background thread polls
    /// <c>GET /v1/lobby/orders</c> with this node's bridge credential and
    /// posts acknowledgements. The game thread (<see cref="Tick"/>) sends each
    /// move as a Heimdall client-mod move message (channel 18514) and shows the
    /// notices to held players.
    ///
    /// The home node gets "to-lobby" moves when its countdown ends; the lobby
    /// node gets "home" moves and the notices. Only the connection moves: the
    /// character stays saved on its home node.
    ///
    /// A Controller without <c>--player-transfer</c> answers 404; the agent
    /// then stops polling for this boot.
    /// </summary>
    public sealed class LobbyAgent : IDisposable
    {
        private const int FastPollMs = 2000;
        private const int SlowPollMs = 15000;
        private const int TickEveryFrames = 15;
        private const int NotifyMs = 9000;

        private readonly BridgeClient _client;
        private readonly Action<string, string[]> _report;
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private readonly object _gate = new object();
        private readonly LobbyBook _book = new LobbyBook();
        private readonly List<LobbyMove> _moves = new List<LobbyMove>();
        private readonly List<KeyValuePair<string, bool>> _acks = new List<KeyValuePair<string, bool>>();
        private List<LobbyNotice> _notices = new List<LobbyNotice>();
        private Thread _thread;
        private long _frames;
        private volatile bool _disabled;

        public LobbyAgent(BridgeClient client, Action<string, string[]> report)
        {
            _client = client;
            _report = report ?? delegate { };
        }

        public void Start()
        {
            if (_thread != null || _client == null)
            {
                return;
            }

            _thread = new Thread(Loop) { IsBackground = true, Name = "heimdall-lobby" };
            _thread.Start();
            _report("lobby-start", new[] { "node", _client.Credential.Node });
        }

        private void Loop()
        {
            var wait = FastPollMs;
            while (!_stop.WaitOne(wait))
            {
                try
                {
                    wait = Poll();
                }
                catch (Exception error)
                {
                    _report("lobby-error", new[] { "reason", error.GetType().Name });
                    wait = SlowPollMs;
                }

                if (_disabled)
                {
                    return;
                }
            }
        }

        /// <summary>One round: flush acks, then fetch orders. Returns the next wait.</summary>
        private int Poll()
        {
            List<KeyValuePair<string, bool>> acks;
            lock (_gate)
            {
                acks = new List<KeyValuePair<string, bool>>(_acks);
                _acks.Clear();
            }

            if (acks.Count > 0)
            {
                var posted = _client.Request("POST", "/v1/lobby/orders/ack", LobbyBook.AckBody(acks));
                if (posted.Outcome == BridgeOutcome.Uncertain)
                {
                    // Try the same acks again next round (an ack is idempotent).
                    lock (_gate)
                    {
                        _acks.InsertRange(0, acks);
                    }
                }

                _report("lobby-acked", new[] { "count", acks.Count.ToString(), "status", posted.Status.ToString() });
            }

            var result = _client.Get("/v1/lobby/orders");
            if (result.Status == 404)
            {
                _disabled = true;
                _report("lobby-off", new[] { "reason", result.Field("error") });
                return SlowPollMs;
            }

            if (result.Outcome != BridgeOutcome.Accepted)
            {
                return SlowPollMs;
            }

            var orders = LobbyBook.Parse(result.Json);
            if (orders == null)
            {
                _report("lobby-error", new[] { "reason", "orders-malformed" });
                return SlowPollMs;
            }

            lock (_gate)
            {
                _moves.Clear();
                _moves.AddRange(orders.Moves);
                _notices = orders.Notices;
            }

            return orders.Active || orders.Moves.Count > 0 || orders.Notices.Count > 0 ? FastPollMs : SlowPollMs;
        }

        /// <summary>Game thread, every frame.</summary>
        public void Tick()
        {
            if (_thread == null || ++_frames % TickEveryFrames != 0)
            {
                return;
            }

            List<LobbyMove> moves;
            List<LobbyNotice> notices;
            lock (_gate)
            {
                moves = new List<LobbyMove>(_moves);
                _moves.Clear();
                notices = _notices;
            }

            foreach (var move in moves)
            {
                if (!_book.FirstTime(move.Order))
                {
                    continue;
                }

                var sent = Send(move);
                lock (_gate)
                {
                    _acks.Add(new KeyValuePair<string, bool>(move.Order, sent));
                }

                _report("lobby-move-sent", new[]
                {
                    "order", move.Order, "steamId", move.SteamId.ToString(), "kind", move.Kind,
                    "to", move.Address, "sent", sent ? "true" : "false"
                });
            }

            var now = DateTime.UtcNow;
            var current = new HashSet<ulong>();
            foreach (var notice in notices)
            {
                current.Add(notice.SteamId);
                var action = _book.Due(notice.SteamId, notice.State, now);
                if (action == NoticeAction.None)
                {
                    continue;
                }

                var identity = Identity(notice.SteamId);
                if (identity == 0)
                {
                    continue;
                }

                MyVisualScriptLogicProvider.ShowNotification(notice.Text, NotifyMs, "White", identity);
                if (action == NoticeAction.NotifyAndChat)
                {
                    MyVisualScriptLogicProvider.SendChatMessage(notice.Text, "Heimdall", identity, "Blue");
                    _report("lobby-notice", new[] { "steamId", notice.SteamId.ToString(), "state", notice.State });
                }
            }

            _book.Keep(current);
        }

        /// <summary>Only to a player online on this server; false otherwise.</summary>
        private static bool Send(LobbyMove move)
        {
            if (Identity(move.SteamId) == 0 || MyAPIGateway.Multiplayer == null)
            {
                return false;
            }

            var bytes = HeimdallClient.HeimdallMoveMessage.Encode(move.Address, 0);
            return MyAPIGateway.Multiplayer.SendMessageTo(HeimdallClient.HeimdallMoveMessage.Channel, bytes, move.SteamId, true);
        }

        private static long Identity(ulong steam)
        {
            var session = MySession.Static;
            if (session == null || session.Players == null)
            {
                return 0;
            }

            MyPlayer player;
            if (!session.Players.TryGetPlayerBySteamId(steam, out player) || player == null || player.Identity == null)
            {
                return 0;
            }

            return player.Identity.IdentityId;
        }

        public void Dispose()
        {
            _stop.Set();
            if (_thread != null && !_thread.Join(3000))
            {
                _report("lobby-error", new[] { "reason", "stop-timeout" });
            }
        }
    }
}
