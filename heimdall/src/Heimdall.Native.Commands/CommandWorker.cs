using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using Heimdall.Native.Destination;
using Heimdall.Native.Shared.Engine;

namespace Heimdall.Native.Commands
{
    /// <summary>One chat command the tick parsed and resolved, waiting for the Controller.</summary>
    public sealed class CommandJob
    {
        public string RequestId;
        /// <summary>"console" or a Steam ID (decimal).</summary>
        public string Actor;
        /// <summary>0 for the console (Keen Remote API chat).</summary>
        public ulong ActorSteamId;
        public ParsedCommand Command;
        public string Target;
        public string TargetSubject;
        public string[] Arguments;
        /// <summary>L7: "panel" for a request from the player panel (SDK invoke); null for chat.</summary>
        public string Origin;
        /// <summary>L5-15: the cooldown this job started when accepted (0: none), given back if it doesn't run.</summary>
        public long CooldownUntil;
    }

    /// <summary>The Controller's answer, handed back to the tick.</summary>
    public sealed class CommandVerdict
    {
        public CommandJob Job;
        public bool Allowed;
        public string Reason = string.Empty;
        public string Rank = string.Empty;
        public string[] Commands = new string[0];
        public string Motd = string.Empty;

        /// <summary>No definitive answer: the command must not run.</summary>
        public bool Unavailable;

        /// <summary>ban/unban/promote/demote: the Controller committed the change (outcome accepted).</summary>
        public bool Committed;

        /// <summary>promote/demote: the rank the Controller decided.</summary>
        public string NewRank = string.Empty;
        public string Error = string.Empty;
    }

    public sealed class Reply
    {
        public ulong SteamId;
        public string RequestId;
        public string Text;
    }

    /// <summary>A save the tick started; the worker waits for it to reach disk.</summary>
    public sealed class SaveWatch
    {
        public CommandJob Job;
        public string WorldDirectory;
        /// <summary>Entities the rewritten sector file must show present (or, with ExpectAbsent, absent).</summary>
        public long[] Entities;
        public bool ExpectAbsent;
        public DateTime BeganUtc;
        public DateTime DeadlineUtc;
        public string LastDetail = string.Empty;
        /// <summary>Prefix of the succeeded detail, e.g. "deleted;archive=..;".</summary>
        public string DetailPrefix = string.Empty;
        public string DurableReply = "World saved and confirmed on disk.";
        /// <summary>vote.restart with restartMode "exit": ask the tick to exit after the outcome.</summary>
        public bool ExitAfter;

        public long SentinelEntity
        {
            set { Entities = new[] { value }; }
        }
    }

    /// <summary>A lab-only injection (HEIMDALL_COMMANDS_LAB_INJECT): never set in production.</summary>
    public sealed class LabInjection
    {
        public string Kind;
        public ulong Author;
        public string Text;
        public string File;
    }

    /// <summary>
    /// The plugin's only I/O thread ("heimdall-commands-io"). It owns the
    /// Controller client, the report file and save-evidence reads. The tick
    /// talks to it only through bounded queues and never blocks on it.
    /// Engine-free: compiled as shipped by verification/Test-Commands.ps1.
    /// </summary>
    public sealed partial class CommandWorker : IDisposable
    {
        public const int MaxQueued = 64;

        /// <summary>Slice G: the report file is rotated past this size (one older copy kept).</summary>
        public const long MaxReportBytes = 32L * 1024 * 1024;
        public const int BanRefreshMilliseconds = 30000;
        public const string AuthorizeSchema = "heimdall.command-authorize.v1";
        public const string OutcomeSchema = "heimdall.command-outcome-report.v1";

        private readonly BridgeClient _client;
        private readonly string _reportPath;
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private readonly AutoResetEvent _wake = new AutoResetEvent(false);
        private readonly object _gate = new object();
        private readonly Queue<CommandJob> _jobs = new Queue<CommandJob>();
        private readonly Queue<KeyValuePair<CommandJob, KeyValuePair<bool, string>>> _outcomes =
            new Queue<KeyValuePair<CommandJob, KeyValuePair<bool, string>>>();
        private readonly List<SaveWatch> _saves = new List<SaveWatch>();
        private readonly Queue<CommandVerdict> _verdicts = new Queue<CommandVerdict>();
        private readonly Queue<Reply> _replies = new Queue<Reply>();
        private readonly Queue<string> _lines = new Queue<string>();
        private volatile HashSet<string> _bans = new HashSet<string>();
        private volatile HashSet<string> _mutes = new HashSet<string>();
        private volatile bool _engineSaving;
        private volatile CommandSettings _settings = new CommandSettings();
        private volatile bool _exitRequested;
        private readonly string _injectDirectory;
        private readonly Queue<LabInjection> _injections = new Queue<LabInjection>();
        private Thread _thread;
        private long _lastBanRefresh = long.MinValue;
        private int _dropped;
        private Dictionary<string, object> _registration;
        private bool _registrationDirty;
        private volatile object[] _sectors = new object[0];
        private long _sectorsAtUnixMs;
        private volatile string _controllerState = "unknown";

        /// <summary>SDK events (kind, field pairs); set by the plugin to <see cref="SdkHost.Publish"/>. Never blocks.</summary>
        public Action<string, object[]> Publish;

        /// <summary>The atlas sectors (SDK shape) and when they were read, Unix ms (0 = never).</summary>
        public object[] Sectors
        {
            get { return _sectors; }
        }

        public long SectorsAtUnixMs
        {
            get { return System.Threading.Interlocked.Read(ref _sectorsAtUnixMs); }
        }

        /// <summary>reachable, unreachable, no-bridge or unknown.</summary>
        public string ControllerState
        {
            get { return _client == null ? "no-bridge" : _controllerState; }
        }

        // ---- slice H: shared faction respawn --------------------------------

        public const string RespawnReportSchema = "heimdall.respawn-report.v1";
        private Dictionary<string, object> _respawnReport;
        private bool _respawnDirty;
        private readonly Queue<long> _respawnRevokes = new Queue<long>();

        /// <summary>Any thread: this node's whole spawn-point list plus events (posted on the next pass).</summary>
        public void SetRespawnReport(Dictionary<string, object> body)
        {
            lock (_gate)
            {
                // L5-14: events a previous run never got acknowledged come first, once.
                if (!_respawnCarried)
                {
                    _respawnCarried = true;
                    var carried = CarriedRespawnEvents();
                    if (carried != null)
                    {
                        MergeEvents(carried, body);
                    }
                }

                // A report not sent yet keeps its events: they move into this one.
                if (_respawnDirty && _respawnReport != null)
                {
                    MergeEvents(_respawnReport, body);
                }

                _respawnReport = body;
                _respawnDirty = true;
            }

            _wake.Set();
        }

        public const int MaxRespawnEvents = 64;

        /// <summary>Put <paramref name="older"/>'s events before <paramref name="newer"/>'s, keeping the newest 64.</summary>
        public static void MergeEvents(Dictionary<string, object> older, Dictionary<string, object> newer)
        {
            object a, b;
            var merged = new List<object>();
            if (older.TryGetValue("events", out a) && a is System.Collections.IEnumerable)
            {
                foreach (var item in (System.Collections.IEnumerable)a)
                {
                    merged.Add(item);
                }
            }

            if (newer.TryGetValue("events", out b) && b is System.Collections.IEnumerable)
            {
                foreach (var item in (System.Collections.IEnumerable)b)
                {
                    merged.Add(item);
                }
            }

            if (merged.Count > MaxRespawnEvents)
            {
                merged.RemoveRange(0, merged.Count - MaxRespawnEvents);
            }

            newer["events"] = merged;
        }

        /// <summary>Tick side: an operator revoke the Controller handed back.</summary>
        public bool TryTakeRespawnRevoke(out long block)
        {
            lock (_gate)
            {
                block = _respawnRevokes.Count > 0 ? _respawnRevokes.Dequeue() : 0;
                return block != 0;
            }
        }

        private void PostRespawn()
        {
            Dictionary<string, object> body;
            lock (_gate)
            {
                if (!_respawnDirty || _client == null)
                {
                    return;
                }

                body = _respawnReport;
                _respawnDirty = false;
            }

            var result = _client.Post("/v1/respawn/points", body);
            var revokes = Strings(result.Json, "revoke");
            Report("respawn-posted", "status", result.Status.ToString(CultureInfo.InvariantCulture), "points", result.Field("points"),
                "audited", result.Field("audited"), "revoke", string.Join(",", revokes), "error", result.Field("error"));
            if (result.Outcome == BridgeOutcome.Uncertain)
            {
                // L5-14: keep the unacknowledged events across a restart. Each one has
                // its own audit key at the Controller, so a resend lands once.
                object events;
                if (Outbox != null && body.TryGetValue("events", out events) && events is System.Collections.ICollection &&
                    ((System.Collections.ICollection)events).Count > 0)
                {
                    Outbox.Put(RespawnOutboxKey, "/v1/respawn/points", new JavaScriptSerializer().Serialize(events), UnixNowMs());
                }

                lock (_gate)
                {
                    // Not sent: try again next pass. If a newer report came in
                    // meanwhile, it carries this one's events too.
                    if (ReferenceEquals(_respawnReport, body))
                    {
                        _respawnDirty = true;
                    }
                    else
                    {
                        MergeEvents(body, _respawnReport);
                    }
                }

                return;
            }

            if (Outbox != null)
            {
                Outbox.Remove(RespawnOutboxKey);
            }

            lock (_gate)
            {
                foreach (var text in revokes)
                {
                    long block;
                    if (long.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out block) && block > 0 && _respawnRevokes.Count < 256)
                    {
                        _respawnRevokes.Enqueue(block);
                    }
                }
            }
        }

        // ---- L5-16 (L9-05): warnings about this node, for the Controller (the app) ----

        /// <summary>The world runs in OFFLINE mode: Keen ranks every player Owner there.</summary>
        public const string WorldOfflineMode = "world-offline-mode";
        private readonly Queue<KeyValuePair<string, string>> _warnings = new Queue<KeyValuePair<string, string>>();

        /// <summary>
        /// Thread-safe: report <paramref name="code"/> in the node's log now, and to the Controller
        /// (<c>POST /v1/commands/node-warning</c>, audited as <c>node.warning</c>) on the next pass.
        /// Unacknowledged, it goes to the outbox; the Controller records it once per session.
        /// </summary>
        public void WarnController(string code, string detail)
        {
            detail = Truncate(detail ?? string.Empty, 500);
            lock (_gate)
            {
                if (_warnings.Count < 8)
                {
                    _warnings.Enqueue(new KeyValuePair<string, string>(code, detail));
                }
            }

            Report("node-warning", "code", code, "detail", detail);
        }

        private void DrainWarnings()
        {
            while (true)
            {
                KeyValuePair<string, string> warning;
                lock (_gate)
                {
                    if (_warnings.Count == 0)
                    {
                        return;
                    }

                    warning = _warnings.Dequeue();
                }

                if (_client == null)
                {
                    return;
                }

                var body = new Dictionary<string, object>();
                body["code"] = warning.Key;
                body["detail"] = warning.Value;
                var json = new JavaScriptSerializer().Serialize(body);
                var result = _client.Request("POST", "/v1/commands/node-warning", json);
                Report("node-warning-sent", "code", warning.Key, "status", result.Status.ToString(CultureInfo.InvariantCulture),
                    "replayed", result.Field("replayed"), "error", result.Field("error"));
                if (result.Outcome == BridgeOutcome.Uncertain)
                {
                    KeepInOutbox("warning:" + warning.Key, "/v1/commands/node-warning", json);
                }
            }
        }

        // ---- L5-14: the outbox --------------------------------------------------

        /// <summary>Writes the Controller didn't acknowledge, re-sent until it does (set by the plugin).</summary>
        public Outbox Outbox;
        public const string RespawnOutboxKey = "respawn-events";
        /// <summary>After an unacknowledged send, the outbox waits this long before the next.</summary>
        public const int OutboxRetryMilliseconds = 30000;
        private long _outboxWaitUntil = long.MinValue;
        private bool _outboxJustKept;
        private bool _respawnCarried;

        private static long UnixNowMs()
        {
            return DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        }

        private void KeepInOutbox(string key, string path, string json)
        {
            if (Outbox == null)
            {
                Report("outbox-unavailable", "key", key);
                return;
            }

            foreach (var dropped in Outbox.Add(key, path, json, UnixNowMs()))
            {
                Report("outbox-dropped", "key", dropped.Key, "path", dropped.Path, "why", "full",
                    "attempts", dropped.Attempts.ToString(CultureInfo.InvariantCulture));
            }

            _outboxJustKept = true;
            Report("outbox-kept", "key", key, "path", path, "pending", Outbox.Count.ToString(CultureInfo.InvariantCulture));
        }

        /// <summary>The respawn events a previous run kept, as a report body to merge, or null.</summary>
        private Dictionary<string, object> CarriedRespawnEvents()
        {
            var entry = Outbox != null ? Outbox.Find(RespawnOutboxKey) : null;
            if (entry == null)
            {
                return null;
            }

            try
            {
                var events = new JavaScriptSerializer().Deserialize<List<object>>(entry.Body);
                if (events == null || events.Count == 0)
                {
                    return null;
                }

                var carried = new Dictionary<string, object>();
                carried["events"] = events;
                Report("outbox-respawn-carried", "events", events.Count.ToString(CultureInfo.InvariantCulture));
                return carried;
            }
            catch (Exception)
            {
                return null;
            }
        }

        /// <summary>
        /// One pass: drop what is too old (reported), then send the kept writes oldest
        /// first with their stored bytes. An accepted or refused one leaves; an uncertain
        /// one stops the pass and waits <see cref="OutboxRetryMilliseconds"/>.
        /// </summary>
        public void DrainOutbox(long nowTicks)
        {
            if (Outbox == null || _client == null)
            {
                return;
            }

            foreach (var old in Outbox.Expire(UnixNowMs()))
            {
                Report("outbox-dropped", "key", old.Key, "path", old.Path, "why", "expired",
                    "attempts", old.Attempts.ToString(CultureInfo.InvariantCulture));
            }

            if (_outboxJustKept)
            {
                // It just failed three times: wait before the next try.
                _outboxJustKept = false;
                _outboxWaitUntil = unchecked(nowTicks + OutboxRetryMilliseconds);
                return;
            }

            if (_outboxWaitUntil != long.MinValue && unchecked(nowTicks - _outboxWaitUntil) < 0)
            {
                return;
            }

            foreach (var entry in Outbox.Pending(RespawnOutboxKey))
            {
                Outbox.Attempted(entry);
                var result = _client.Request("POST", entry.Path, entry.Body);
                Report("outbox-sent", "key", entry.Key, "status", result.Status.ToString(CultureInfo.InvariantCulture),
                    "attempts", entry.Attempts.ToString(CultureInfo.InvariantCulture), "replayed", result.Field("replayed"),
                    "error", result.Field("error"));
                if (result.Outcome == BridgeOutcome.Uncertain)
                {
                    _outboxWaitUntil = unchecked(nowTicks + OutboxRetryMilliseconds);
                    return;
                }

                Outbox.Remove(entry.Key);
            }

            _outboxWaitUntil = long.MinValue;
        }

        // ---- slice E: presence ------------------------------------------------

        public const string PresenceReportSchema = "heimdall.presence-report.v1";
        public const int PresenceReadMilliseconds = 15000;
        private Dictionary<string, object> _presence;
        private bool _presenceDirty;
        private long _lastPresenceRead = long.MinValue;
        private volatile object[] _clusterPlayers;
        private long _clusterPlayersAtUnixMs;
        private int _lastClusterCount = -1;

        /// <summary>Any thread: this node's whole online list (posted on the next worker pass).</summary>
        public void SetPresence(Dictionary<string, object> body)
        {
            lock (_gate)
            {
                _presence = body;
                _presenceDirty = true;
            }

            _wake.Set();
        }

        /// <summary>The Controller's cluster-wide players (SDK shape), or null when not available.</summary>
        public object[] ClusterPlayers
        {
            get { return _clusterPlayers; }
        }

        public long ClusterPlayersAtUnixMs
        {
            get { return System.Threading.Interlocked.Read(ref _clusterPlayersAtUnixMs); }
        }

        public static Dictionary<string, object> PresenceBody(string reason, List<object> players)
        {
            var body = new Dictionary<string, object>();
            body["schema"] = PresenceReportSchema;
            body["reason"] = reason;
            body["players"] = players ?? new List<object>();
            return body;
        }

        private void PostPresence(long nowTicks)
        {
            Dictionary<string, object> body = null;
            lock (_gate)
            {
                if (_presenceDirty && _client != null)
                {
                    body = _presence;
                    _presenceDirty = false;
                }
            }

            if (body != null)
            {
                var result = _client.Post("/v1/presence", body);
                Report("presence-posted", "status", result.Status.ToString(CultureInfo.InvariantCulture),
                    "reason", Convert.ToString(body["reason"], CultureInfo.InvariantCulture), "count", result.Field("count"),
                    "error", result.Field("error"));
                if (result.Outcome == BridgeOutcome.Uncertain)
                {
                    // Retry on the next pass; the next list replaces this one anyway.
                    lock (_gate)
                    {
                        _presenceDirty |= ReferenceEquals(_presence, body);
                    }
                }

                // Read the cluster list right after our own change lands.
                _lastPresenceRead = long.MinValue;
            }

            if (_client == null || (_lastPresenceRead != long.MinValue && unchecked(nowTicks - _lastPresenceRead) < PresenceReadMilliseconds))
            {
                return;
            }

            _lastPresenceRead = nowTicks;
            var read = _client.Get("/v1/presence");
            var players = read.Outcome == BridgeOutcome.Accepted ? SdkHost.PlayersFromPresence(read.Json) : null;
            _clusterPlayers = players;
            System.Threading.Interlocked.Exchange(ref _clusterPlayersAtUnixMs, players != null ? (DateTime.UtcNow.Ticks - 621355968000000000L) / TimeSpan.TicksPerMillisecond : 0);
            var count = players != null ? players.Length : -1;
            if (count != _lastClusterCount)
            {
                _lastClusterCount = count;
                Report("presence-read", "status", read.Status.ToString(CultureInfo.InvariantCulture),
                    "state", read.Field("state"), "count", count.ToString(CultureInfo.InvariantCulture));
            }
        }

        /// <summary>Any thread: the SDK command set to register (posted now, and again with every refresh).</summary>
        public void SetRegistration(Dictionary<string, object> body)
        {
            lock (_gate)
            {
                _registration = body;
                _registrationDirty = true;
            }

            _wake.Set();
        }

        public CommandWorker(BridgeCredential credential, IBridgeTransport transport, string reportPath)
            : this(credential, transport, reportPath, null)
        {
        }

        public CommandWorker(BridgeCredential credential, IBridgeTransport transport, string reportPath, string injectDirectory)
        {
            _reportPath = reportPath;
            _injectDirectory = injectDirectory;
            if (credential != null)
            {
                _client = new BridgeClient(credential, transport, _stop, 3, 200, 5000);
            }
        }

        /// <summary>False when there is no usable bridge file: every command is refused.</summary>
        public bool HasAuthority
        {
            get { return _client != null; }
        }

        /// <summary>Set by the tick every frame (MyAsyncSaving / snapshot flag).</summary>
        public bool EngineSaving
        {
            get { return _engineSaving; }
            set { _engineSaving = value; }
        }

        /// <summary>The newest operator settings (immutable snapshot).</summary>
        public CommandSettings Settings
        {
            get { return _settings; }
        }

        /// <summary>A passed restart vote in "exit" mode finished its durable save.</summary>
        public bool ExitRequested
        {
            get { return _exitRequested; }
        }

        public bool TryTakeInjection(out LabInjection injection)
        {
            lock (_gate)
            {
                injection = _injections.Count > 0 ? _injections.Dequeue() : null;
                return injection != null;
            }
        }

        public void Start()
        {
            _thread = new Thread(Run) { IsBackground = true, Name = "heimdall-commands-io" };
            _thread.Start();
        }

        public void Dispose()
        {
            _stop.Set();
            if (_thread != null && !_thread.Join(5000))
            {
                Report("worker-stop-timeout");
            }

            Flush();
        }

        // ---- tick side (never blocks) ------------------------------------

        public bool TrySubmit(CommandJob job)
        {
            lock (_gate)
            {
                if (_jobs.Count >= MaxQueued)
                {
                    _dropped++;
                    return false;
                }

                _jobs.Enqueue(job);
            }

            _wake.Set();
            return true;
        }

        public void ReportOutcome(CommandJob job, bool succeeded, string detail)
        {
            lock (_gate)
            {
                if (_outcomes.Count >= MaxQueued * 4)
                {
                    _dropped++;
                    return;
                }

                _outcomes.Enqueue(new KeyValuePair<CommandJob, KeyValuePair<bool, string>>(
                    job, new KeyValuePair<bool, string>(succeeded, Truncate(detail, 500))));
            }

            _wake.Set();
        }

        public void WatchSave(SaveWatch watch)
        {
            lock (_gate)
            {
                _saves.Add(watch);
            }

            _wake.Set();
        }

        public bool TryTakeVerdict(out CommandVerdict verdict)
        {
            lock (_gate)
            {
                verdict = _verdicts.Count > 0 ? _verdicts.Dequeue() : null;
                return verdict != null;
            }
        }

        public bool TryTakeReply(out Reply reply)
        {
            lock (_gate)
            {
                reply = _replies.Count > 0 ? _replies.Dequeue() : null;
                return reply != null;
            }
        }

        /// <summary>Queue a reply from the worker side (save confirmation).</summary>
        public void QueueReply(ulong steamId, string requestId, string text)
        {
            lock (_gate)
            {
                if (_replies.Count < MaxQueued * 4)
                {
                    _replies.Enqueue(new Reply { SteamId = steamId, RequestId = requestId, Text = text });
                }
            }
        }

        public bool IsBanned(ulong steamId)
        {
            return _bans.Contains(steamId.ToString(CultureInfo.InvariantCulture));
        }

        /// <summary>Slice D: a chat mute in force (the snapshot from GET /v1/commands/mutes).</summary>
        public bool IsMuted(ulong steamId)
        {
            return _mutes.Contains(steamId.ToString(CultureInfo.InvariantCulture));
        }

        /// <summary>Slice E, any thread: replace the mute snapshot (the chat bus reader refreshes it after each poll).</summary>
        public void ApplyMutes(HashSet<string> mutes)
        {
            if (mutes == null)
            {
                return;
            }

            var previous = _mutes;
            _mutes = mutes;
            if (!previous.SetEquals(mutes))
            {
                Report("mutes-refreshed", "count", mutes.Count.ToString(CultureInfo.InvariantCulture), "source", "chat-bus");
            }
        }

        /// <summary>Slice E, any thread: the Controller refused this author as muted; apply it locally now.</summary>
        public void MarkMuted(string subject)
        {
            if (!string.IsNullOrEmpty(subject) && !_mutes.Contains(subject))
            {
                _mutes = Updated(_mutes, subject, true);
                Report("mutes-refreshed", "count", _mutes.Count.ToString(CultureInfo.InvariantCulture), "source", "controller-refusal", "subject", subject);
            }
        }

        /// <summary>Thread-safe: the line is written by the worker.</summary>
        public void Report(string name, params string[] fields)
        {
            var data = new Dictionary<string, object>();
            data["at"] = DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture);
            data["event"] = name;
            for (var i = 0; i + 1 < fields.Length; i += 2)
            {
                data[fields[i]] = fields[i + 1] ?? string.Empty;
            }

            var line = new JavaScriptSerializer().Serialize(data);
            lock (_gate)
            {
                if (_lines.Count < 8192)
                {
                    _lines.Enqueue(line);
                }
            }

            _wake.Set();
        }

        public static string NewRequestId()
        {
            var bytes = new byte[16];
            using (var random = RandomNumberGenerator.Create())
            {
                random.GetBytes(bytes);
            }

            bytes[0] |= 0x01;
            var text = new StringBuilder(32);
            foreach (var b in bytes)
            {
                text.Append(b.ToString("x2", CultureInfo.InvariantCulture));
            }

            return text.ToString();
        }

        // ---- worker side -------------------------------------------------

        private void Run()
        {
            Report("worker-started", "authority", HasAuthority ? "true" : "false");
            while (!_stop.WaitOne(0))
            {
                try
                {
                    Step(Environment.TickCount);
                }
                catch (Exception error)
                {
                    Report("worker-error", "type", error.GetType().Name, "message", Truncate(error.Message, 300));
                }

                Flush();
                _wake.WaitOne(250);
            }
        }

        /// <summary>One pass. Public so the offline suite can drive it without a thread.</summary>
        public void Step(long nowTicks)
        {
            CommandJob job;
            while ((job = Next()) != null)
            {
                Authorize(job);
            }

            KeyValuePair<CommandJob, KeyValuePair<bool, string>> outcome;
            while (NextOutcome(out outcome))
            {
                PostOutcome(outcome.Key, outcome.Value.Key, outcome.Value.Value);
            }

            DrainWarnings();
            DrainOutbox(nowTicks);

            CheckSaves();
            if (_client != null && (_lastBanRefresh == long.MinValue || unchecked(nowTicks - _lastBanRefresh) >= BanRefreshMilliseconds))
            {
                _lastBanRefresh = nowTicks;
                RefreshBans();
                RefreshMutes();
                RefreshSettings();
                RefreshAtlas();
                lock (_gate)
                {
                    // Re-post on every refresh: the Controller keeps registrations in
                    // memory, so this is how a restarted Controller learns them again.
                    _registrationDirty |= _registration != null;
                }
            }

            PostRegistration();
            PostPresence(nowTicks);
            PostRespawn();
            PostKits(nowTicks);
            PostWelcome();
            FetchStaff();

            ScanInjections();

            int dropped;
            lock (_gate)
            {
                dropped = _dropped;
                _dropped = 0;
            }

            if (dropped > 0)
            {
                Report("queue-full", "dropped", dropped.ToString(CultureInfo.InvariantCulture));
            }
        }

        private CommandJob Next()
        {
            lock (_gate)
            {
                return _jobs.Count > 0 ? _jobs.Dequeue() : null;
            }
        }

        private bool NextOutcome(out KeyValuePair<CommandJob, KeyValuePair<bool, string>> outcome)
        {
            lock (_gate)
            {
                if (_outcomes.Count == 0)
                {
                    outcome = default(KeyValuePair<CommandJob, KeyValuePair<bool, string>>);
                    return false;
                }

                outcome = _outcomes.Dequeue();
                return true;
            }
        }

        private void Deliver(CommandVerdict verdict)
        {
            lock (_gate)
            {
                _verdicts.Enqueue(verdict);
            }
        }

        public static Dictionary<string, object> AuthorizeBody(CommandJob job)
        {
            var body = new Dictionary<string, object>();
            body["schema"] = AuthorizeSchema;
            body["requestId"] = job.RequestId;
            body["actor"] = job.Actor;
            body["command"] = job.Command.Name;
            if (!string.IsNullOrEmpty(job.Target))
            {
                body["target"] = job.Target;
            }

            if (!string.IsNullOrEmpty(job.TargetSubject))
            {
                body["targetSubject"] = job.TargetSubject;
            }

            body["arguments"] = job.Arguments ?? new string[0];
            if (!string.IsNullOrEmpty(job.Origin))
            {
                body["origin"] = job.Origin;
            }

            return body;
        }

        public static Dictionary<string, object> OutcomeBody(string requestId, bool succeeded, string detail)
        {
            var body = new Dictionary<string, object>();
            body["schema"] = OutcomeSchema;
            body["requestId"] = requestId;
            body["outcome"] = succeeded ? "succeeded" : "failed";
            body["detail"] = detail ?? string.Empty;
            return body;
        }

        private void Authorize(CommandJob job)
        {
            var verdict = new CommandVerdict { Job = job };
            if (_client == null)
            {
                verdict.Unavailable = true;
                verdict.Error = "bridge-unavailable";
                Report("command-decision", "requestId", job.RequestId, "actor", job.Actor, "command", job.Command.Name,
                    "allowed", "false", "reason", verdict.Error);
                Deliver(verdict);
                return;
            }

            var result = _client.Post("/v1/commands/authorize", AuthorizeBody(job));
            if (result.Outcome != BridgeOutcome.Accepted)
            {
                // Refused (4xx) or no definitive answer: never run the command.
                verdict.Unavailable = true;
                verdict.Error = result.Outcome == BridgeOutcome.Refused
                    ? "controller-" + (result.Field("error").Length > 0 ? result.Field("error") : result.Status.ToString(CultureInfo.InvariantCulture))
                    : "controller-unreachable";
                Report("command-decision", "requestId", job.RequestId, "actor", job.Actor, "command", job.Command.Name,
                    "allowed", "false", "reason", verdict.Error, "status", result.Status.ToString(CultureInfo.InvariantCulture));
                Deliver(verdict);
                return;
            }

            verdict.Allowed = result.Field("allowed") == "True" || result.Field("allowed") == "true";
            verdict.Reason = result.Field("reason");
            verdict.Rank = result.Field("rank");
            verdict.Commands = Strings(result.Json, "commands");
            Report("command-decision", "requestId", job.RequestId, "actor", job.Actor, "command", job.Command.Name,
                "allowed", verdict.Allowed ? "true" : "false", "reason", verdict.Reason, "rank", verdict.Rank,
                "auditSeq", result.Field("auditSeq"), "target", job.TargetSubject ?? job.Target ?? string.Empty);
            if (verdict.Allowed && job.Command.Name == "motd")
            {
                var motd = _client.Get("/v1/commands/motd");
                verdict.Motd = motd.Outcome == BridgeOutcome.Accepted ? motd.Field("motd") : string.Empty;
            }

            verdict.NewRank = result.Field("newRank");
            if (verdict.Allowed && (job.Command.Name == "ban" || job.Command.Name == "unban"))
            {
                // The Controller records the ban only with this outcome, so it is
                // committed before the tick disconnects anyone.
                var detail = job.Command.Name == "ban" ? "banned" : "unbanned";
                verdict.Committed = PostOutcome(job, true, detail, false);
                if (verdict.Committed)
                {
                    UpdateBanSnapshot(job.TargetSubject, job.Command.Name == "ban");
                }
                else
                {
                    verdict.Error = "ban-not-recorded";
                }
            }

            if (verdict.Allowed && (job.Command.Name == "mute" || job.Command.Name == "unmute"))
            {
                // Like a ban: the Controller records the mute only with this outcome.
                var detail = job.Command.Name == "mute" ? "muted" : "unmuted";
                verdict.Committed = PostOutcome(job, true, detail, false);
                if (verdict.Committed)
                {
                    _mutes = Updated(_mutes, job.TargetSubject, job.Command.Name == "mute");
                }
                else
                {
                    verdict.Error = "mute-not-recorded";
                }
            }

            if (verdict.Allowed && (job.Command.Name == "promote" || job.Command.Name == "demote"))
            {
                // The rank change is applied by the Controller with this outcome.
                verdict.Committed = PostOutcome(job, true, job.Command.Name + "d-to=" + verdict.NewRank, false);
                if (!verdict.Committed)
                {
                    verdict.Error = "rank-change-not-recorded";
                }
            }

            Deliver(verdict);
        }

        private bool PostOutcome(CommandJob job, bool succeeded, string detail)
        {
            return PostOutcome(job, succeeded, detail, true);
        }

        /// <summary>
        /// <paramref name="keep"/>: an outcome the Controller didn't acknowledge goes to the
        /// outbox and is re-sent (same bytes) until it is. Not for ban, mute and rank
        /// changes: their outcome is what records them, and the node acts (and tells the
        /// admin) on this answer, so a late record would be a ban the node never applied.
        /// </summary>
        private bool PostOutcome(CommandJob job, bool succeeded, string detail, bool keep)
        {
            if (_client == null)
            {
                return false;
            }

            var json = new JavaScriptSerializer().Serialize(OutcomeBody(job.RequestId, succeeded, detail));
            var result = _client.Request("POST", "/v1/commands/outcome", json);
            if (keep && result.Outcome == BridgeOutcome.Uncertain)
            {
                KeepInOutbox("outcome:" + job.RequestId, "/v1/commands/outcome", json);
            }
            if (result.Outcome == BridgeOutcome.Accepted)
            {
                Emit("command.completed", "requestId", job.RequestId, "command", job.Command.Name, "actor", job.Actor,
                    "outcome", succeeded ? "succeeded" : "failed", "detail", detail);
                if (job.Command.Name.StartsWith("backup.", StringComparison.Ordinal))
                {
                    Emit("backup.command-completed", "requestId", job.RequestId, "command", job.Command.Name, "actor", job.Actor,
                        "ok", succeeded, "detail", detail);
                }
            }

            Report("command-outcome", "requestId", job.RequestId, "command", job.Command.Name,
                "outcome", succeeded ? "succeeded" : "failed", "detail", detail,
                "status", result.Status.ToString(CultureInfo.InvariantCulture),
                "accepted", result.Outcome == BridgeOutcome.Accepted ? "true" : "false",
                "replayed", result.Field("replayed"));
            return result.Outcome == BridgeOutcome.Accepted;
        }

        private void CheckSaves()
        {
            List<SaveWatch> pending;
            lock (_gate)
            {
                if (_saves.Count == 0)
                {
                    return;
                }

                pending = new List<SaveWatch>(_saves);
            }

            foreach (var watch in pending)
            {
                string detail;
                var state = SaveEvidence.Check(watch.WorldDirectory, watch.Entities, !watch.ExpectAbsent, watch.BeganUtc, _engineSaving, out detail);
                watch.LastDetail = detail;
                string reply = null;
                var done = false;
                if (state == SaveDurability.Durable)
                {
                    var ids = new List<string>();
                    foreach (var id in watch.Entities)
                    {
                        ids.Add(id.ToString(CultureInfo.InvariantCulture));
                    }

                    Report("save-durable", "requestId", watch.Job.RequestId, "command", watch.Job.Command.Name, "detail", detail,
                        "sentinel", string.Join(",", ids.ToArray()), "expect", watch.ExpectAbsent ? "absent" : "present");
                    PostOutcome(watch.Job, true, CommandWorker.Truncate(watch.DetailPrefix + "durable;" + detail, 500));
                    if (watch.Job.Command.Name == "grids.delete")
                    {
                        Emit("cleanup.grids-deleted", "requestId", watch.Job.RequestId, "entityIds", watch.Entities,
                            "detail", watch.DetailPrefix, "durable", true);
                    }
                    reply = watch.DurableReply;
                    done = true;
                    if (watch.ExitAfter)
                    {
                        _exitRequested = true;
                        Report("exit-requested", "requestId", watch.Job.RequestId);
                    }
                }
                else if (state == SaveDurability.Contradicted)
                {
                    Report("save-contradicted", "requestId", watch.Job.RequestId, "detail", detail);
                    PostOutcome(watch.Job, false, "contradicted;" + detail);
                    reply = "Save finished but the world file does not show the expected state. Not confirmed.";
                    done = true;
                }
                else if (DateTime.UtcNow > watch.DeadlineUtc)
                {
                    Report("save-timeout", "requestId", watch.Job.RequestId, "detail", detail);
                    PostOutcome(watch.Job, false, "timeout;" + detail);
                    reply = "Save not confirmed on disk in time.";
                    done = true;
                }

                if (done)
                {
                    lock (_gate)
                    {
                        _saves.Remove(watch);
                    }

                    QueueReply(watch.Job.ActorSteamId, watch.Job.RequestId, reply);
                }
            }
        }

        private void RefreshBans()
        {
            var result = _client.Get("/v1/commands/bans");
            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
            {
                Report("bans-refresh-failed", "status", result.Status.ToString(CultureInfo.InvariantCulture));
                return;
            }

            var next = new HashSet<string>();
            object list;
            if (result.Json.TryGetValue("bans", out list) && list is System.Collections.ArrayList)
            {
                foreach (var item in (System.Collections.ArrayList)list)
                {
                    var entry = item as Dictionary<string, object>;
                    object subject;
                    if (entry != null && entry.TryGetValue("subject", out subject) && subject is string)
                    {
                        next.Add((string)subject);
                    }
                }
            }

            _bans = next;
        }

        private void Emit(string kind, params object[] pairs)
        {
            var publish = Publish;
            if (publish != null)
            {
                publish(kind, pairs);
            }
        }

        private void PostRegistration()
        {
            Dictionary<string, object> body;
            lock (_gate)
            {
                if (!_registrationDirty || _client == null)
                {
                    return;
                }

                body = _registration;
                _registrationDirty = false;
            }

            var result = _client.Post("/v1/commands/extensions", body);
            var refused = new List<string>();
            object value;
            if (result.Json != null && result.Json.TryGetValue("refused", out value) && value is System.Collections.ArrayList)
            {
                foreach (var item in (System.Collections.ArrayList)value)
                {
                    var entry = item as Dictionary<string, object>;
                    if (entry != null)
                    {
                        refused.Add(Convert.ToString(entry["name"], CultureInfo.InvariantCulture) + "=" + Convert.ToString(entry["error"], CultureInfo.InvariantCulture));
                    }
                }
            }

            Report("extensions-registered", "status", result.Status.ToString(CultureInfo.InvariantCulture),
                "accepted", string.Join(",", Strings(result.Json, "accepted")), "refused", string.Join(",", refused.ToArray()));
        }

        private void RefreshAtlas()
        {
            var result = _client.Get("/v1/atlas");
            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
            {
                _controllerState = "unreachable";
                return;
            }

            _sectors = SdkHost.SectorsFromAtlas(result.Json);
            System.Threading.Interlocked.Exchange(ref _sectorsAtUnixMs, (DateTime.UtcNow.Ticks - 621355968000000000L) / TimeSpan.TicksPerMillisecond);
            _controllerState = "reachable";
        }

        private void RefreshSettings()
        {
            var result = _client.Get("/v1/commands/settings");
            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
            {
                Report("settings-refresh-failed", "status", result.Status.ToString(CultureInfo.InvariantCulture));
                return;
            }

            var previous = _settings;
            var next = CommandSettings.Parse(result.Json, previous);
            _settings = next;
            if (next.Panel.Source == "kept" && previous.Panel.Source != "kept")
            {
                Report("panel-settings-invalid", "kept", next.Panel.Describe());
            }

            if (!next.Panel.SameSwitches(previous.Panel))
            {
                Report("panel-settings", "from", previous.Panel.Describe(), "to", next.Panel.Describe());
            }

            if (!previous.Loaded)
            {
                Report("settings-loaded", "votes", next.VotesEnabled ? "enabled" : "disabled",
                    "threshold", next.ThresholdPercent.ToString(CultureInfo.InvariantCulture),
                    "auto", next.AutoEnabled ? next.Auto.Count.ToString(CultureInfo.InvariantCulture) : "disabled",
                    "joinMotd", next.JoinMotd ? "true" : "false");
            }
        }

        /// <summary>
        /// Lab only: read *.json injection files (worker thread), hand them to the
        /// tick, rename each to .done. Never configured outside a lab run.
        /// </summary>
        private void ScanInjections()
        {
            if (string.IsNullOrEmpty(_injectDirectory) || !Directory.Exists(_injectDirectory))
            {
                return;
            }

            string[] files;
            try
            {
                files = Directory.GetFiles(_injectDirectory, "*.json");
            }
            catch (IOException)
            {
                return;
            }

            Array.Sort(files, StringComparer.Ordinal);
            foreach (var file in files)
            {
                try
                {
                    var info = new FileInfo(file);
                    if (info.Length > 4096)
                    {
                        File.Move(file, file + ".refused");
                        continue;
                    }

                    var data = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(File.ReadAllText(file, new UTF8Encoding(false)));
                    File.Move(file, file + ".done");
                    var injection = new LabInjection
                    {
                        Kind = data != null && data.ContainsKey("kind") ? Convert.ToString(data["kind"], CultureInfo.InvariantCulture) : string.Empty,
                        Text = data != null && data.ContainsKey("text") ? Convert.ToString(data["text"], CultureInfo.InvariantCulture) : string.Empty,
                        File = Path.GetFileName(file)
                    };
                    ulong author;
                    if (data != null && data.ContainsKey("author") &&
                        ulong.TryParse(Convert.ToString(data["author"], CultureInfo.InvariantCulture), NumberStyles.None, CultureInfo.InvariantCulture, out author))
                    {
                        injection.Author = author;
                    }

                    lock (_gate)
                    {
                        if (_injections.Count < MaxQueued)
                        {
                            _injections.Enqueue(injection);
                        }
                    }
                }
                catch (Exception error)
                {
                    // Live finding (presence-e-20261128-232254): an IOException means the
                    // file was still being moved into place. Leave it for the next scan
                    // (up to 20 tries) instead of refusing it.
                    if (error is IOException && BusyRetry(file))
                    {
                        continue;
                    }

                    Report("lab-inject-unreadable", "file", Path.GetFileName(file), "type", error.GetType().Name);
                    try
                    {
                        File.Move(file, file + ".refused");
                    }
                    catch (Exception)
                    {
                    }
                }
            }
        }

        private readonly Dictionary<string, int> _busyInjections = new Dictionary<string, int>(StringComparer.OrdinalIgnoreCase);

        /// <summary>Lab only: true while a busy injection file should be retried rather than refused.</summary>
        private bool BusyRetry(string file)
        {
            int tries;
            _busyInjections.TryGetValue(file, out tries);
            _busyInjections[file] = ++tries;
            return tries < 20;
        }

        private void RefreshMutes()
        {
            var result = _client.Get("/v1/commands/mutes");
            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
            {
                Report("mutes-refresh-failed", "status", result.Status.ToString(CultureInfo.InvariantCulture));
                return;
            }

            _mutes = Subjects(result.Json, "mutes");
        }

        /// <summary>The subjects of a bans or mutes listing.</summary>
        public static HashSet<string> Subjects(Dictionary<string, object> json, string key)
        {
            var next = new HashSet<string>();
            object list;
            if (json != null && json.TryGetValue(key, out list) && list is System.Collections.ArrayList)
            {
                foreach (var item in (System.Collections.ArrayList)list)
                {
                    var entry = item as Dictionary<string, object>;
                    object subject;
                    if (entry != null && entry.TryGetValue("subject", out subject) && subject is string)
                    {
                        next.Add((string)subject);
                    }
                }
            }

            return next;
        }

        private static HashSet<string> Updated(HashSet<string> current, string subject, bool present)
        {
            var next = new HashSet<string>(current);
            if (!string.IsNullOrEmpty(subject))
            {
                if (present)
                {
                    next.Add(subject);
                }
                else
                {
                    next.Remove(subject);
                }
            }

            return next;
        }

        private void UpdateBanSnapshot(string subject, bool banned)
        {
            if (string.IsNullOrEmpty(subject))
            {
                return;
            }

            var next = new HashSet<string>(_bans);
            if (banned)
            {
                next.Add(subject);
            }
            else
            {
                next.Remove(subject);
            }

            _bans = next;
        }

        private static string[] Strings(Dictionary<string, object> json, string key)
        {
            object value;
            var list = new List<string>();
            if (json != null && json.TryGetValue(key, out value) && value is System.Collections.ArrayList)
            {
                foreach (var item in (System.Collections.ArrayList)value)
                {
                    if (item is string)
                    {
                        list.Add((string)item);
                    }
                }
            }

            return list.ToArray();
        }

        private void Flush()
        {
            List<string> lines;
            lock (_gate)
            {
                if (_lines.Count == 0)
                {
                    return;
                }

                lines = new List<string>(_lines);
                _lines.Clear();
            }

            if (string.IsNullOrEmpty(_reportPath))
            {
                return;
            }

            try
            {
                // Slice G: the report never grows without bound on a busy server.
                // Past MaxReportBytes it is set aside as <name>.1 (one older copy).
                var info = new FileInfo(_reportPath);
                if (info.Exists && info.Length > MaxReportBytes)
                {
                    var older = _reportPath + ".1";
                    if (File.Exists(older))
                    {
                        File.Delete(older);
                    }

                    File.Move(_reportPath, older);
                }

                using (var stream = new FileStream(_reportPath, FileMode.Append, FileAccess.Write, FileShare.Read))
                using (var writer = new StreamWriter(stream, new UTF8Encoding(false)))
                {
                    foreach (var line in lines)
                    {
                        writer.WriteLine(line);
                    }
                }
            }
            catch (IOException)
            {
                // The report is evidence, not state: a failed write never stops commands.
            }
            catch (UnauthorizedAccessException)
            {
            }
        }

        public static string Truncate(string text, int max)
        {
            if (string.IsNullOrEmpty(text))
            {
                return string.Empty;
            }

            return text.Length <= max ? text : text.Substring(0, max);
        }
    }
}
