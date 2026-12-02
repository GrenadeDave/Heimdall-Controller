using System;
using System.Collections.Generic;
using System.Globalization;
using System.Threading;
using VRage.Plugins;

namespace Heimdall.Native.Destination
{
    /// <summary>
    /// D4/L1: the receiving half of a live transfer (the plugin Keen loads).
    ///
    /// L1-14a: a node receives any number of transfers in one boot. Each
    /// arriving transfer (logical grid and attempt) gets its own
    /// <see cref="ArrivalHost"/>, with its own channel folder, worker, claim and
    /// receipt, so a grid lands exactly once however the arrivals interleave.
    ///
    /// Two modes:
    /// - <b>Arrivals</b> (channel mode, no <c>HEIMDALL_DEST_LOGICAL_GRID</c>): a
    ///   background thread polls <c>GET /v1/nodes/{node}/arrivals</c> (about 2 s
    ///   while anything is pending, about 10 s idle, jittered, backing off when
    ///   the Controller is down) and starts one host per new key, at most
    ///   <c>HEIMDALL_DEST_MAX_ARRIVALS</c> (default 2) busy at once. A key's
    ///   folder marker makes it known across a restart: an unfinished key
    ///   resumes from its journal, a finished one never starts again.
    /// - <b>Environment</b> (the harness override, and the legacy grant-file and
    ///   inbox modes): one host from the environment, exactly as before.
    ///
    /// The restart lobby (L1-11) belongs to the node, not to an arrival, so it
    /// lives here.
    /// </summary>
    public sealed class DestinationPlugin : IPlugin, IDisposable
    {
        private const string LogicalGridVariable = "HEIMDALL_DEST_LOGICAL_GRID";
        private const string ChannelVariable = "HEIMDALL_DEST_CHANNEL";
        private const string NodeVariable = "HEIMDALL_DEST_NODE";
        private const string AfterVariable = "HEIMDALL_DEST_AFTER";
        private const string BridgeVariable = "HEIMDALL_BRIDGE_FILE";
        private const string CapVariable = "HEIMDALL_DEST_MAX_ARRIVALS";

        /// <summary>Settled hosts are checked every this many ticks (about 5 s).</summary>
        private const int SettleEveryTicks = 300;

        /// <summary>
        /// The protected set, under the name the lab's <c>parked</c> command
        /// reaches by reflection (CommandsPlugin.Pve).
        /// </summary>
        private static readonly HashSet<long> Parked = ParkedKeeper.Protected;

        private readonly List<ArrivalHost> _hosts = new List<ArrivalHost>();
        private ParkedKeeper _keeper;
        private readonly Dictionary<string, int> _settledChecks = new Dictionary<string, int>(StringComparer.Ordinal);
        private readonly object _bookGate = new object();
        private readonly Queue<ArrivalEntry> _arrived = new Queue<ArrivalEntry>();
        private readonly Queue<string> _resume = new Queue<string>();
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private BridgeCredential _credential;
        private LobbyAgent _lobby;
        private ArrivalBook _book;
        private Thread _poller;
        private long _updates;
        private long _after = 120;
        private bool _started;

        public void Init(object gameInstance)
        {
            if (LabSwitch.On("HEIMDALL_LAB_SDK_SUBSCRIBE"))
            {
                ArrivalHost.WritePlugin("lab-sdk-subscribe", "registered", SdkEvents.LabSubscribe(ArrivalHost.WritePlugin) ? "true" : "false");
            }

            long after;
            long.TryParse(Environment.GetEnvironmentVariable(AfterVariable), out after);
            _after = after <= 0 ? 120 : after;

            // The node's credential (the lobby and the arrivals list). A file that
            // is set but unusable, or names another node, leaves both off; the
            // environment host reports the same reason as before.
            var bridgePath = Environment.GetEnvironmentVariable(BridgeVariable);
            if (!string.IsNullOrEmpty(bridgePath))
            {
                string reason;
                var credential = BridgeCredential.Load(bridgePath, out reason);
                var node = Environment.GetEnvironmentVariable(NodeVariable) ?? string.Empty;
                if (credential != null && (node.Length == 0 || string.Equals(node, credential.Node, StringComparison.Ordinal)))
                {
                    _credential = credential;
                }
            }

            if (_credential != null)
            {
                // L1-11 restart lobby: its own client (one attempt per poll; a
                // missed poll is simply the next one).
                _lobby = new LobbyAgent(
                    new BridgeClient(_credential, new HttpBridgeTransport(), null, 1, 0, 3000),
                    ArrivalHost.WritePlugin);
            }

            var channel = Environment.GetEnvironmentVariable(ChannelVariable);
            StartKeeper(channel);
            var harness = !string.IsNullOrEmpty(Environment.GetEnvironmentVariable(LogicalGridVariable));
            if (harness || string.IsNullOrEmpty(bridgePath) || _credential == null || string.IsNullOrEmpty(channel))
            {
                // The environment host: the harness override, the legacy modes,
                // and a channel that is set but unusable (read-only, as before).
                var host = new ArrivalHost();
                host.Init(ArrivalHost.FromEnvironment());
                _hosts.Add(host);
                ArrivalHost.WritePlugin("dest-arrivals-mode", "mode", "environment", "harness", harness ? "true" : "false");
                return;
            }

            _book = new ArrivalBook(channel, _credential.Node, ArrivalBook.ParseCap(Environment.GetEnvironmentVariable(CapVariable)));
            foreach (var known in _book.Known())
            {
                if (!known.Value)
                {
                    _resume.Enqueue(known.Key);
                }
            }

            ArrivalHost.WritePlugin(
                "dest-arrivals-mode",
                "mode", "arrivals",
                "node", _credential.Node,
                "cap", _book.Cap.ToString(CultureInfo.InvariantCulture),
                "resume", _resume.Count.ToString(CultureInfo.InvariantCulture),
                "autoGrant", Environment.GetEnvironmentVariable("HEIMDALL_DEST_AUTO_GRANT") == "1" ? "true" : "false");
        }

        /// <summary>
        /// L1-22: the node's parked book lives in the channel folder, next to
        /// the arrivals it came from. Without a channel there is nothing to
        /// keep (and no parked arrival can land).
        /// </summary>
        private void StartKeeper(string channel)
        {
            if (string.IsNullOrEmpty(channel))
            {
                return;
            }

            try
            {
                var client = _credential == null ? null : new BridgeClient(_credential, new HttpBridgeTransport(), null, 1, 0, 5000);
                _keeper = new ParkedKeeper(new ParkedBook(channel), client, _credential == null ? string.Empty : _credential.Node, ArrivalHost.WritePlugin);
                ParkedKeeper.Current = _keeper;
                _keeper.Start();
            }
            catch (Exception error)
            {
                _keeper = null;
                ArrivalHost.WritePlugin("parked-error", "reason", "start: " + error.GetType().Name + ": " + error.Message);
            }
        }

        /// <summary>The lab's <c>parked</c> command calls this by reflection.</summary>
        private void HookParkedDamage()
        {
            GC.KeepAlive(Parked);
            ParkedKeeper.HookDamage();
        }

        public void Update()
        {
            _updates++;

            // Parked characters are re-applied from the first tick, before
            // Keen's offline-character cleanup can act.
            if (_keeper != null)
            {
                try
                {
                    _keeper.Update();
                }
                catch (Exception error)
                {
                    ArrivalHost.WritePlugin("parked-error", "reason", "update: " + error.GetType().Name + ": " + error.Message);
                }
            }

            if (_updates < _after)
            {
                return;
            }

            if (!_started)
            {
                _started = true;
                if (_lobby != null)
                {
                    _lobby.Start();
                }

                if (_book != null)
                {
                    _poller = new Thread(PollLoop) { IsBackground = true, Name = "heimdall-arrivals" };
                    _poller.Start();
                }
            }

            if (_lobby != null)
            {
                try
                {
                    _lobby.Tick();
                }
                catch (Exception error)
                {
                    ArrivalHost.WritePlugin("lobby-error", "reason", error.GetType().Name + ": " + error.Message);
                }
            }

            if (_book != null)
            {
                StartArrivals();
            }

            for (var index = 0; index < _hosts.Count; index++)
            {
                try
                {
                    _hosts[index].Update();
                }
                catch (Exception error)
                {
                    ArrivalHost.WritePlugin("dest-error", "arrival", _hosts[index].Key, "reason", "update: " + error.GetType().Name + ": " + error.Message);
                }
            }

            if (_book != null && _updates % SettleEveryTicks == 0)
            {
                ReleaseSettled();
            }
        }

        /// <summary>Game thread: resumed keys first (within the cap), then new arrivals.</summary>
        private void StartArrivals()
        {
            while (true)
            {
                string key = null;
                lock (_bookGate)
                {
                    if (_resume.Count > 0 && _book.Busy < _book.Cap)
                    {
                        key = _resume.Dequeue();
                        if (!_book.Resume(key))
                        {
                            continue;
                        }
                    }
                }

                if (key == null)
                {
                    break;
                }

                var attemptKey = _book.AttemptKeyOf(key);
                if (string.IsNullOrEmpty(attemptKey))
                {
                    lock (_bookGate)
                    {
                        _book.Release(key);
                    }

                    ArrivalHost.WritePlugin("dest-arrival-refused", "arrival", key, "reason", "marker-unreadable");
                    continue;
                }

                StartHost(key, key.Substring(0, 32), attemptKey, true);
            }

            while (true)
            {
                ArrivalEntry entry;
                lock (_bookGate)
                {
                    if (_arrived.Count == 0)
                    {
                        break;
                    }

                    entry = _arrived.Dequeue();
                }

                StartHost(entry.Key, entry.LogicalGrid, entry.AttemptKey, false);
            }
        }

        private void StartHost(string key, string logicalGrid, string attemptKey, bool resumed)
        {
            var host = new ArrivalHost();
            host.Init(new ArrivalSettings
            {
                Key = key,
                Channel = _book.Directory(key),
                Attempt = attemptKey,
                LogicalGrid = logicalGrid,
                After = 1,
                Harness = false
            });
            _hosts.Add(host);
            ArrivalHost.WritePlugin(
                "dest-arrival-start",
                "arrival", key,
                "logicalGrid", logicalGrid,
                "resumed", resumed ? "true" : "false",
                "hosts", _hosts.Count.ToString(CultureInfo.InvariantCulture));
        }

        /// <summary>
        /// Game thread, every ~5 s: a host that is settled on two checks in a row
        /// gives back its slot and is disposed off the game thread. Its key never
        /// starts again in this boot.
        /// </summary>
        private void ReleaseSettled()
        {
            for (var index = _hosts.Count - 1; index >= 0; index--)
            {
                var host = _hosts[index];
                if (host.Key.Length == 0)
                {
                    continue;
                }

                int checks;
                _settledChecks.TryGetValue(host.Key, out checks);
                if (!host.Settled)
                {
                    _settledChecks[host.Key] = 0;
                    continue;
                }

                if (++checks < 2)
                {
                    _settledChecks[host.Key] = checks;
                    continue;
                }

                _settledChecks.Remove(host.Key);
                _hosts.RemoveAt(index);
                lock (_bookGate)
                {
                    _book.Release(host.Key);
                }

                ArrivalHost.WritePlugin(
                    "dest-arrival-settled",
                    "arrival", host.Key,
                    "acknowledged", host.Acknowledged ? "true" : "false",
                    "hosts", _hosts.Count.ToString(CultureInfo.InvariantCulture));
                host.DetachSaves();
                ThreadPool.QueueUserWorkItem(delegate { host.Dispose(); });
            }
        }

        /// <summary>Background thread: poll, claim folders, hand new arrivals to the tick.</summary>
        private void PollLoop()
        {
            var client = new BridgeClient(_credential, new HttpBridgeTransport(), _stop, 1, 0, 5000);
            var poller = new ArrivalPoller(client, _book, _bookGate);
            var random = new Random();
            var lastState = string.Empty;
            while (true)
            {
                var ok = false;
                var active = false;
                try
                {
                    var poll = poller.PollOnce();
                    ok = poll.Ok;
                    var state = poll.Ok ? "ok" : "status-" + poll.Status.ToString(CultureInfo.InvariantCulture);
                    if (state != lastState)
                    {
                        lastState = state;
                        ArrivalHost.WritePlugin(
                            poll.Ok ? "dest-arrivals-ok" : "dest-arrivals-unavailable",
                            "status", poll.Status.ToString(CultureInfo.InvariantCulture),
                            "detail", poll.Detail ?? string.Empty);
                    }

                    if (poll.Stop)
                    {
                        ArrivalHost.WritePlugin("dest-arrivals-refused", "status", poll.Status.ToString(CultureInfo.InvariantCulture), "error", poll.Detail ?? string.Empty);
                        ArrivalHost.FlushPlugin();
                        return;
                    }

                    foreach (var refused in poll.Refused)
                    {
                        ArrivalHost.WritePlugin("dest-arrival-refused", "arrival", refused);
                    }

                    lock (_bookGate)
                    {
                        foreach (var entry in poll.Start)
                        {
                            _arrived.Enqueue(entry);
                        }

                        active = poll.Listed > 0 || _book.Busy > 0;
                    }

                }
                catch (Exception error)
                {
                    ArrivalHost.WritePlugin("dest-arrivals-error", "reason", error.GetType().Name + ": " + error.Message);
                }

                ArrivalHost.FlushPlugin();
                int delay;
                lock (_bookGate)
                {
                    delay = _book.NextDelay(ok, active, random);
                }

                if (_stop.WaitOne(delay))
                {
                    return;
                }
            }
        }

        public void Dispose()
        {
            _stop.Set();
            if (_poller != null)
            {
                _poller.Join(6000);
            }

            if (_lobby != null)
            {
                _lobby.Dispose();
            }

            foreach (var host in _hosts)
            {
                host.Dispose();
            }

            if (_keeper != null)
            {
                _keeper.Dispose();
            }

            ArrivalHost.FlushPlugin();
        }
    }
}
