using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;

namespace Heimdall.Native.Destination
{
    /// <summary>What one <see cref="ArrivalHost"/> serves.</summary>
    public sealed class ArrivalSettings
    {
        /// <summary>The arrival key (logical grid and attempt); empty for the environment host.</summary>
        public string Key;

        /// <summary>The host's own channel folder (claim, receipt, acknowledge marker).</summary>
        public string Channel;

        /// <summary>The canonical attempt key, or <c>auto</c> (pin from the offer).</summary>
        public string Attempt;

        public string LogicalGrid;

        /// <summary>Ticks before the worker starts.</summary>
        public long After;

        /// <summary>The environment host: harness checks (expected/verify hash, legacy request) apply.</summary>
        public bool Harness;
    }

    /// <summary>One transfer the Controller lists as arriving at this node.</summary>
    public sealed class ArrivalEntry
    {
        public string LogicalGrid;
        public string Attempt;
        public string AttemptKey;
        public string Phase;
        public string Kind;

        /// <summary><c>&lt;logical grid&gt;-&lt;attempt&gt;</c>: the dedupe key and the folder name.</summary>
        public string Key
        {
            get { return LogicalGrid + "-" + Attempt; }
        }
    }

    /// <summary>One poll's outcome.</summary>
    public sealed class ArrivalPoll
    {
        /// <summary>The listing was read and parsed.</summary>
        public bool Ok;

        /// <summary>401/403: this credential may not list (wrong node or revoked); stop polling.</summary>
        public bool Stop;

        public int Status;
        public int Listed;
        public int Skipped;
        public string Detail = string.Empty;

        /// <summary>Arrivals whose folder was claimed: start a host for each.</summary>
        public readonly List<ArrivalEntry> Start = new List<ArrivalEntry>();

        /// <summary>Arrivals that could not be claimed (key and reason); their slot was given back.</summary>
        public readonly List<string> Refused = new List<string>();
    }

    /// <summary>
    /// L1-14a, engine-free: one poll of the arrivals list on the plugin's
    /// background thread. The book is shared with the game thread under
    /// <c>gate</c>.
    /// </summary>
    public sealed class ArrivalPoller
    {
        private readonly BridgeClient _client;
        private readonly ArrivalBook _book;
        private readonly object _gate;

        public ArrivalPoller(BridgeClient client, ArrivalBook book, object gate)
        {
            _client = client;
            _book = book;
            _gate = gate ?? new object();
        }

        public ArrivalPoll PollOnce()
        {
            var poll = new ArrivalPoll();
            var read = _client.Get("/v1/nodes/" + _client.Credential.Node + "/arrivals");
            poll.Status = read.Status;
            if (read.Status == 401 || read.Status == 403)
            {
                poll.Stop = true;
                poll.Detail = read.Field("error");
                return poll;
            }

            if (read.Outcome != BridgeOutcome.Accepted || read.Json == null)
            {
                poll.Detail = string.IsNullOrEmpty(read.Error) ? read.Field("error") : read.Error;
                return poll;
            }

            int skipped;
            var entries = _book.Parse(read.Json, out skipped);
            poll.Skipped = skipped;
            if (entries == null)
            {
                poll.Detail = "listing-not-for-this-node";
                return poll;
            }

            poll.Ok = true;
            poll.Listed = entries.Count;
            List<ArrivalEntry> plan;
            lock (_gate)
            {
                plan = _book.Plan(entries);
            }

            foreach (var entry in plan)
            {
                string reason;
                if (_book.Claim(entry, out reason))
                {
                    poll.Start.Add(entry);
                }
                else
                {
                    lock (_gate)
                    {
                        _book.Release(entry.Key);
                    }

                    poll.Refused.Add(entry.Key + ":" + reason);
                }
            }

            return poll;
        }
    }

    /// <summary>
    /// L1-14a, engine-free: the destination's arrivals book. It parses
    /// <c>GET /v1/nodes/{node}/arrivals</c>, decides which arrivals start (one
    /// host per key, never twice, at most <see cref="Cap"/> busy at once), keeps
    /// the durable marker that makes a key known across a restart, and paces
    /// the polls.
    ///
    /// Folder per key: <c>&lt;channel&gt;/arrivals/&lt;key&gt;/</c>, holding
    /// <c>arrival.json</c> (written exclusively before the host starts) and
    /// everything the host's worker writes (claim, receipt, acknowledge). A
    /// folder whose acknowledge marker exists is finished and never starts
    /// again; one without it resumes from its journal after a restart.
    /// </summary>
    public sealed class ArrivalBook
    {
        public const string Schema = "heimdall.arrivals.v1";
        public const string Folder = "arrivals";
        public const string MarkerFile = "arrival.json";
        public const int DefaultCap = 2;
        public const int MaxCap = 16;
        public const int BusyPollMs = 2000;
        public const int IdlePollMs = 10000;
        public const int MaxBackoffMs = 60000;

        private readonly string _root;
        private readonly string _node;
        private readonly int _cap;
        private readonly HashSet<string> _started = new HashSet<string>(StringComparer.Ordinal);
        private readonly HashSet<string> _busy = new HashSet<string>(StringComparer.Ordinal);
        private int _failures;

        public ArrivalBook(string channel, string node, int cap)
        {
            _root = string.IsNullOrEmpty(channel) ? null : Path.Combine(channel, Folder);
            _node = node ?? string.Empty;
            _cap = cap < 1 ? DefaultCap : (cap > MaxCap ? MaxCap : cap);
        }

        public int Cap
        {
            get { return _cap; }
        }

        public int Busy
        {
            get { return _busy.Count; }
        }

        /// <summary>The cap from <c>HEIMDALL_DEST_MAX_ARRIVALS</c> (default 2, 1..16).</summary>
        public static int ParseCap(string value)
        {
            int cap;
            return int.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out cap) && cap >= 1
                ? Math.Min(cap, MaxCap)
                : DefaultCap;
        }

        /// <summary>The host folder for <paramref name="key"/> (null without a channel).</summary>
        public string Directory(string key)
        {
            return _root == null ? null : Path.Combine(_root, key);
        }

        /// <summary>
        /// Parses a listing. Every row must name this node as the destination
        /// and carry a valid proposal for its logical grid; a bad row is
        /// skipped and counted in <paramref name="skipped"/>. Returns null when
        /// the body itself is not a listing for this node.
        /// </summary>
        public List<ArrivalEntry> Parse(Dictionary<string, object> body, out int skipped)
        {
            skipped = 0;
            if (body == null || Text(body, "schema") != Schema || Text(body, "node") != _node)
            {
                return null;
            }

            var rows = body.ContainsKey("arrivals") ? body["arrivals"] as System.Collections.ArrayList : null;
            var entries = new List<ArrivalEntry>();
            var seen = new HashSet<string>(StringComparer.Ordinal);
            if (rows == null)
            {
                return entries;
            }

            foreach (var item in rows)
            {
                var row = item as Dictionary<string, object>;
                var proposal = row == null || !row.ContainsKey("proposal")
                    ? null
                    : TransferWire.ProposalFromWire(row["proposal"] as Dictionary<string, object>);
                var logical = row == null ? null : Text(row, "logicalGrid");
                if (proposal == null || !TransferWire.IsHex(logical, 32) || proposal.LogicalGrid != logical ||
                    proposal.DestinationNode != _node || !TransferWire.IsHex(proposal.Attempt, 32))
                {
                    skipped++;
                    continue;
                }

                var entry = new ArrivalEntry
                {
                    LogicalGrid = logical.ToLowerInvariant(),
                    Attempt = proposal.Attempt.ToLowerInvariant(),
                    AttemptKey = proposal.AttemptKey,
                    Phase = Text(row, "phase"),
                    Kind = Text(row, "kind")
                };
                if (seen.Add(entry.Key))
                {
                    entries.Add(entry);
                }
                else
                {
                    skipped++;
                }
            }

            return entries;
        }

        /// <summary>Keys already on disk: (key, finished). Read once at boot.</summary>
        public List<KeyValuePair<string, bool>> Known()
        {
            var known = new List<KeyValuePair<string, bool>>();
            if (_root == null || !System.IO.Directory.Exists(_root))
            {
                return known;
            }

            var folders = System.IO.Directory.GetDirectories(_root);
            Array.Sort(folders, StringComparer.Ordinal);
            foreach (var folder in folders)
            {
                var key = Path.GetFileName(folder);
                if (!ValidKey(key) || !File.Exists(Path.Combine(folder, MarkerFile)))
                {
                    continue;
                }

                known.Add(new KeyValuePair<string, bool>(key, Finished(key)));
            }

            return known;
        }

        /// <summary>The host's acknowledge marker exists: this arrival is done for good.</summary>
        public bool Finished(string key)
        {
            var folder = Directory(key);
            return folder != null && File.Exists(Path.Combine(folder, DestinationWorker.AcknowledgedFile));
        }

        /// <summary>
        /// The arrivals to start now, in listing order: not started in this boot,
        /// not finished, and within the cap. Each returned key is marked started
        /// and busy; the caller must <see cref="Claim"/> its folder before
        /// starting the host.
        /// </summary>
        public List<ArrivalEntry> Plan(List<ArrivalEntry> listed)
        {
            var start = new List<ArrivalEntry>();
            if (listed == null)
            {
                return start;
            }

            foreach (var entry in listed)
            {
                if (_busy.Count >= _cap)
                {
                    break;
                }

                if (_started.Contains(entry.Key) || Finished(entry.Key))
                {
                    continue;
                }

                _started.Add(entry.Key);
                _busy.Add(entry.Key);
                start.Add(entry);
            }

            return start;
        }

        /// <summary>A key resumed from disk at boot (it counts toward the cap).</summary>
        public bool Resume(string key)
        {
            if (_started.Contains(key) || Finished(key))
            {
                return false;
            }

            _started.Add(key);
            _busy.Add(key);
            return true;
        }

        /// <summary>The host settled or finished: its slot is free. It never starts again in this boot.</summary>
        public void Release(string key)
        {
            _busy.Remove(key);
        }

        /// <summary>
        /// Writes <c>arrival.json</c> exclusively. True when this call created it
        /// or it already names the same arrival (a resume); false on a conflict
        /// or an I/O failure.
        /// </summary>
        public bool Claim(ArrivalEntry entry, out string reason)
        {
            reason = string.Empty;
            var folder = Directory(entry.Key);
            if (folder == null)
            {
                reason = "no-channel";
                return false;
            }

            try
            {
                System.IO.Directory.CreateDirectory(folder);
                var marker = Path.Combine(folder, MarkerFile);
                var body = "{\"schema\":\"heimdall.arrival.v1\",\"logicalGrid\":\"" + entry.LogicalGrid +
                           "\",\"attempt\":\"" + entry.Attempt + "\",\"attemptKey\":\"" + Escape(entry.AttemptKey) + "\"}";
                if (File.Exists(marker))
                {
                    var existing = File.ReadAllText(marker, Encoding.UTF8);
                    if (existing == body)
                    {
                        return true;
                    }

                    reason = "marker-conflict";
                    return false;
                }

                StagingFiles.PublishExclusive(marker, body);
                return true;
            }
            catch (IOException error)
            {
                reason = "marker-io: " + error.Message;
                return false;
            }
            catch (UnauthorizedAccessException error)
            {
                reason = "marker-denied: " + error.Message;
                return false;
            }
        }

        /// <summary>Reads a resumed key's marker: the attempt key its host serves.</summary>
        public string AttemptKeyOf(string key)
        {
            var folder = Directory(key);
            try
            {
                var marker = new System.Web.Script.Serialization.JavaScriptSerializer()
                    .Deserialize<Dictionary<string, object>>(File.ReadAllText(Path.Combine(folder, MarkerFile), Encoding.UTF8));
                return marker == null ? null : Text(marker, "attemptKey");
            }
            catch (Exception)
            {
                return null;
            }
        }

        /// <summary>
        /// The next poll delay: about 2 s while anything is busy or listed,
        /// about 10 s when idle, ±20% jitter, and a doubling backoff (to 60 s)
        /// after failed polls. <paramref name="ok"/> false counts a failure.
        /// </summary>
        public int NextDelay(bool ok, bool active, Random random)
        {
            _failures = ok ? 0 : Math.Min(_failures + 1, 10);
            double basis = active ? BusyPollMs : IdlePollMs;
            if (_failures > 0)
            {
                basis = Math.Min(MaxBackoffMs, BusyPollMs * Math.Pow(2, _failures));
            }

            var jitter = 0.8 + 0.4 * (random == null ? 0.5 : random.NextDouble());
            return (int)(basis * jitter);
        }

        public int Failures
        {
            get { return _failures; }
        }

        public static bool ValidKey(string key)
        {
            if (key == null || key.Length != 65 || key[32] != '-')
            {
                return false;
            }

            return TransferWire.IsHex(key.Substring(0, 32), 32) && TransferWire.IsHex(key.Substring(33), 32);
        }

        private static string Text(Dictionary<string, object> map, string key)
        {
            object value;
            return map != null && map.TryGetValue(key, out value) && value != null
                ? Convert.ToString(value, CultureInfo.InvariantCulture)
                : string.Empty;
        }

        private static string Escape(string value)
        {
            return (value ?? string.Empty).Replace("\\", "\\\\").Replace("\"", "\\\"");
        }
    }
}
