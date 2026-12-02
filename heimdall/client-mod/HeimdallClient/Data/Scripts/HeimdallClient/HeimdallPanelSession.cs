using System;
using System.Collections.Generic;
using System.Text;
using Sandbox.ModAPI;
using VRage.Game.Components;

namespace HeimdallClient
{
    /// <summary>
    /// The client half of the Heimdall player panel (lane L7). Type <c>!panel</c>
    /// in chat to open it; the text is not sent. Requests go to the server on
    /// secure channel 18515; answers come back on the same channel and are
    /// accepted only from the server.
    ///
    /// The client never decides anything: it shows what the server answered.
    /// A server without the Heimdall panel never answers, so a request times
    /// out with a plain message.
    ///
    /// Same guards as <see cref="HeimdallClientSession"/>: multiplayer client
    /// only, never on a server or in single player.
    /// </summary>
    [MySessionComponentDescriptor(MyUpdateOrder.AfterSimulation)]
    public class HeimdallPanelSession : MySessionComponentBase
    {
        public const int TimeoutMs = 20000;
        public static HeimdallPanelSession Instance;

        private readonly Dictionary<uint, Pending> _pending = new Dictionary<uint, Pending>();
        /// <summary>The server answers one request at a time per player: the rest wait here, in order.</summary>
        private readonly List<Pending> _queued = new List<Pending>();
        private const int MaxQueued = 6;
        private bool _registered;
        private bool _preview;
        private uint _sequence;
        private HeimdallPanelScreen _screen;

        /// <summary>0.2.0: seconds after the player's character first exists before the join check is sent.</summary>
        public const int JoinDelaySeconds = 8;
        /// <summary>A "loading" answer (L5 still reading this player's flags) is asked again this many times, 3 s apart.</summary>
        public const int JoinTries = 10;
        /// <summary>0 waiting for a character, 1 scheduled, 2 asked, 3 done (once per session).</summary>
        private int _joinState;
        private DateTime _joinAtUtc;
        private int _joinTries;
        /// <summary>The welcome.show in flight is the join check (a page's own Refresh cannot overlap it: one per op).</summary>
        private bool _joinWaiting;

        private sealed class Pending
        {
            public string Op;
            public string[] Args;
            public DateTime SentUtc;
        }

        public override void LoadData()
        {
            var multiplayer = MyAPIGateway.Multiplayer;
            if (multiplayer == null || MyAPIGateway.Utilities == null)
            {
                return;
            }

            if (!multiplayer.MultiplayerActive)
            {
                // Offline world: a preview with sample data and no network, so the
                // window can be checked with a local mod (servers refuse local mods).
                _preview = true;
                MyAPIGateway.Utilities.MessageEnteredSender += OnChat;
                Instance = this;
                return;
            }

            if (multiplayer.IsServer)
            {
                return;
            }

            multiplayer.RegisterSecureMessageHandler(HeimdallPanelMessage.Channel, OnMessage);
            MyAPIGateway.Utilities.MessageEnteredSender += OnChat;
            _registered = true;
            Instance = this;
        }

        protected override void UnloadData()
        {
            if (_preview && MyAPIGateway.Utilities != null)
            {
                MyAPIGateway.Utilities.MessageEnteredSender -= OnChat;
            }

            if (_registered)
            {
                if (MyAPIGateway.Multiplayer != null)
                {
                    MyAPIGateway.Multiplayer.UnregisterSecureMessageHandler(HeimdallPanelMessage.Channel, OnMessage);
                }

                if (MyAPIGateway.Utilities != null)
                {
                    MyAPIGateway.Utilities.MessageEnteredSender -= OnChat;
                }
            }

            if (_screen != null && _screen.IsOpen)
            {
                _screen.CloseNow();
            }

            _screen = null;
            _registered = false;
            _preview = false;
            _joinState = 0;
            _joinTries = 0;
            _joinWaiting = false;
            _pending.Clear();
            _queued.Clear();
            Instance = null;
        }

        /// <summary><c>!panel</c> alone opens the panel and is not sent; <c>!panel grids</c> etc. go to the server as chat.</summary>
        private void OnChat(ulong sender, string messageText, ref bool sendToOthers)
        {
            if (messageText == null || !messageText.Trim().Equals("!panel", StringComparison.OrdinalIgnoreCase))
            {
                return;
            }

            sendToOthers = false;
            Open();
        }

        public void Open()
        {
            try
            {
                if (_screen == null || !_screen.IsOpen)
                {
                    _screen = new HeimdallPanelScreen(this);
                    _screen.Open();
                }
            }
            catch (Exception)
            {
                // The native mod screen is unavailable on this client: plain text instead.
                _screen = null;
                MyAPIGateway.Utilities.ShowMissionScreen("Heimdall", string.Empty, "Player panel",
                    "This client could not open the Heimdall panel.\nPlease send the server owner your Space Engineers log file.", null, "Close");
                return;
            }

            Send(HeimdallPanelMessage.OpGrids, new string[0]);
        }

        /// <summary>0.2.0: the server said to open on join: the panel opens on the Welcome page.</summary>
        private void OpenWelcome(PanelResponse response)
        {
            try
            {
                _screen = new HeimdallPanelScreen(this);
                _screen.Open();
            }
            catch (Exception)
            {
                // No native mod screen on this client: say nothing on join (!panel explains).
                _screen = null;
                return;
            }

            _screen.ShowWelcome(response);
            Send(HeimdallPanelMessage.OpGrids, new string[0]);
        }

        /// <summary>
        /// Once per session: a few seconds after the player's character exists, ask the
        /// server whether to open the panel on the Welcome page (the owner's switch, the
        /// first join, or a tour to offer). The server decides; the client only asks.
        /// </summary>
        private void JoinTick()
        {
            var now = DateTime.UtcNow;
            if (_joinState == 0)
            {
                var player = MyAPIGateway.Session?.Player;
                if (player?.Character != null)
                {
                    _joinAtUtc = now.AddSeconds(JoinDelaySeconds);
                    _joinState = 1;
                }

                return;
            }

            if (now < _joinAtUtc)
            {
                return;
            }

            if (Send(HeimdallPanelMessage.OpWelcome, new[] { "join" }))
            {
                _joinState = 2;
                _joinWaiting = true;
            }
            else
            {
                // A Welcome page refresh is in flight, or the queue is full: a moment later.
                _joinAtUtc = now.AddSeconds(2);
            }
        }

        /// <summary>The join check's answer. True when it was handled here (the panel opened, or nothing to show).</summary>
        private bool JoinAnswer(PanelResponse response)
        {
            _joinWaiting = false;
            var ok = response.Status == HeimdallPanelMessage.StatusOk;
            var meta = HeimdallPanelMessage.ParseMeta(response.Meta);
            string state;
            meta.TryGetValue("state", out state);
            if (ok && state == "loading" && ++_joinTries < JoinTries)
            {
                _joinState = 1;
                _joinAtUtc = DateTime.UtcNow.AddSeconds(3);
            }
            else
            {
                _joinState = 3;
            }

            if (_screen != null && _screen.IsOpen)
            {
                // Already open (the player typed !panel first): the page just learns the answer.
                _screen.Deliver(response);
                return true;
            }

            string open;
            if (ok && meta.TryGetValue("open", out open) && open == "1")
            {
                OpenWelcome(response);
            }

            // Not opening: say nothing (a refusal or timeout on join is not the player's business).
            return true;
        }

        /// <summary>
        /// False when not connected, or a request of the same kind is already
        /// waiting or queued. While another request waits, this one is queued
        /// and sent when the answer comes (the server answers one at a time).
        /// </summary>
        public bool Send(string op, string[] args)
        {
            if (_preview)
            {
                if (_screen != null)
                {
                    _screen.Deliver(HeimdallPanelPreview.Answer(op, args));
                }

                return true;
            }

            if (!_registered)
            {
                return false;
            }

            if (Waiting(op))
            {
                return false;
            }

            if (_pending.Count > 0)
            {
                if (_queued.Count >= MaxQueued)
                {
                    return false;
                }

                _queued.Add(new Pending { Op = op, Args = args });
                return true;
            }

            return Transmit(op, args);
        }

        private bool Transmit(string op, string[] args)
        {
            _sequence++;
            byte[] bytes;
            try
            {
                bytes = HeimdallPanelMessage.EncodeRequest(_sequence, op, args);
            }
            catch (ArgumentException)
            {
                return false;
            }

            _pending[_sequence] = new Pending { Op = op, SentUtc = DateTime.UtcNow };
            return MyAPIGateway.Multiplayer.SendMessageToServer(HeimdallPanelMessage.Channel, bytes, true);
        }

        public bool Preview
        {
            get { return _preview; }
        }

        public bool Waiting(string op)
        {
            foreach (var pending in _pending.Values)
            {
                if (pending.Op == op)
                {
                    return true;
                }
            }

            foreach (var queued in _queued)
            {
                if (queued.Op == op)
                {
                    return true;
                }
            }

            return false;
        }

        /// <summary>After an answer or a timeout: send the next queued request.</summary>
        private void Next()
        {
            while (_pending.Count == 0 && _queued.Count > 0)
            {
                var next = _queued[0];
                _queued.RemoveAt(0);
                if (Transmit(next.Op, next.Args))
                {
                    return;
                }
            }
        }

        private void OnMessage(ushort channel, byte[] data, ulong sender, bool fromServer)
        {
            if (!fromServer || channel != HeimdallPanelMessage.Channel)
            {
                return;
            }

            uint sequence;
            PanelResponse response;
            if (!HeimdallPanelMessage.TryDecodeResponse(data, out sequence, out response))
            {
                return;
            }

            Pending pending;
            if (!_pending.TryGetValue(sequence, out pending) || pending.Op != response.Op)
            {
                // Not an answer to anything we asked (late, or after a timeout).
                return;
            }

            _pending.Remove(sequence);
            if (response.Op == HeimdallPanelMessage.OpWelcome && _joinWaiting && JoinAnswer(response))
            {
                Next();
                return;
            }

            if (_screen != null)
            {
                _screen.Deliver(response);
            }
            else if (response.Text.Length > 0)
            {
                MyAPIGateway.Utilities.ShowNotification(response.Text, 5000, "White");
            }

            Next();
        }

        public override void UpdateAfterSimulation()
        {
            if (_registered && _joinState < 2)
            {
                JoinTick();
            }

            if (_pending.Count == 0)
            {
                return;
            }

            var now = DateTime.UtcNow;
            List<uint> late = null;
            foreach (var pair in _pending)
            {
                if ((now - pair.Value.SentUtc).TotalMilliseconds > HeimdallPanelMessage.AnswerMs(pair.Value.Op))
                {
                    if (late == null)
                    {
                        late = new List<uint>();
                    }

                    late.Add(pair.Key);
                }
            }

            if (late == null)
            {
                return;
            }

            foreach (var key in late)
            {
                var op = _pending[key].Op;
                _pending.Remove(key);
                if (op == HeimdallPanelMessage.OpWelcome && _joinWaiting)
                {
                    // No answer to the join check: the server may not run the panel. Ask no more.
                    _joinWaiting = false;
                    _joinState = 3;
                    if (_screen == null || !_screen.IsOpen)
                    {
                        continue;
                    }
                }

                if (_screen != null)
                {
                    _screen.Deliver(new PanelResponse
                    {
                        Op = op,
                        Status = "timeout",
                        Text = "No answer from the server. It may not run the Heimdall panel yet.",
                        Meta = string.Empty,
                        Columns = 0,
                        Cells = new string[0]
                    });
                }
            }

            Next();
        }
    }
}
