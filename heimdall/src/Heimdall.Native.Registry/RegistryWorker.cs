using System;
using System.Collections.Generic;
using System.Globalization;
using System.Threading;
using Heimdall.Native.Destination;

namespace Heimdall.Native.Registry
{
    /// <summary>A batch of local changes, sent in order; any refusal stops the batch.</summary>
    public sealed class OpBatch
    {
        public long Id;
        public List<RegistryOp> Ops;

        /// <summary>
        /// The registry snapshot the local change was made against. Its
        /// revisions are sent, never newer ones, so a change made against a
        /// state another node has since changed loses (409) and is put back.
        /// </summary>
        public ClusterState Basis;
    }

    /// <summary>
    /// All Controller traffic for the registry, on one background thread (never
    /// the game tick). It long-polls the faction snapshot, runs local-change
    /// batches with the revision it last saw, pushes identity records, and
    /// re-reads the snapshot after every batch so the game thread converges on
    /// the Controller's state whatever happened (accepted, refused, uncertain).
    /// </summary>
    public sealed class RegistryWorker
    {
        private readonly BridgeClient _client;
        private readonly BridgeClient _poll;
        private readonly Action<string, object[]> _write;
        private readonly int _waitSeconds;
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private readonly AutoResetEvent _wake = new AutoResetEvent(false);
        private readonly object _gate = new object();
        private readonly Queue<OpBatch> _batches = new Queue<OpBatch>();
        private readonly Dictionary<string, string> _identities = new Dictionary<string, string>(StringComparer.Ordinal);
        private readonly Dictionary<string, string> _pushed = new Dictionary<string, string>(StringComparer.Ordinal);
        private readonly Dictionary<string, string> _names = new Dictionary<string, string>(StringComparer.Ordinal);
        private ClusterState _latest;
        private long _latestVersion;
        private long _finishedBatch;
        private Thread _thread;

        public RegistryWorker(BridgeCredential credential, int waitSeconds, Action<string, object[]> write)
        {
            _write = write;
            _waitSeconds = Math.Max(0, Math.Min(25, waitSeconds));
            _client = new BridgeClient(credential, null, _stop, 4, 250, 10000);
            _poll = new BridgeClient(credential, null, _stop, 1, 0, (_waitSeconds + 10) * 1000);
        }

        public void Start()
        {
            _thread = new Thread(Run) { IsBackground = true, Name = "heimdall-registry" };
            _thread.Start();
        }

        public void Stop()
        {
            _stop.Set();
            if (_thread != null && !_thread.Join(5000))
            {
                _write("worker-stop-timeout", new object[0]);
            }
        }

        /// <summary>The newest snapshot and its local version (bumped on every read that changed it).</summary>
        public ClusterState Latest(out long version)
        {
            lock (_gate)
            {
                version = _latestVersion;
                return _latest;
            }
        }

        /// <summary>The highest batch ID the worker has finished (and re-read the snapshot after).</summary>
        public long FinishedBatch
        {
            get { lock (_gate) { return _finishedBatch; } }
        }

        public void Submit(OpBatch batch)
        {
            lock (_gate)
            {
                _batches.Enqueue(batch);
            }

            _wake.Set();
        }

        /// <summary>Queue an identity record (JSON object text) for a Steam ID; identical records are sent once.</summary>
        public void OfferIdentity(string steam, string recordJson)
        {
            lock (_gate)
            {
                string sent;
                if (_pushed.TryGetValue(steam, out sent) && sent == recordJson)
                {
                    return;
                }

                _identities[steam] = recordJson;
            }

            _wake.Set();
        }

        private void Run()
        {
            long sequence = -1;
            while (!_stop.WaitOne(0))
            {
                try
                {
                    OpBatch batch = null;
                    KeyValuePair<string, string>? identity = null;
                    lock (_gate)
                    {
                        if (_batches.Count > 0)
                        {
                            batch = _batches.Dequeue();
                        }
                        else
                        {
                            foreach (var pending in _identities)
                            {
                                identity = pending;
                                break;
                            }

                            if (identity.HasValue)
                            {
                                _identities.Remove(identity.Value.Key);
                            }
                        }
                    }

                    if (batch != null)
                    {
                        RunBatch(batch);
                        sequence = Read(-1, 0);
                        lock (_gate)
                        {
                            _finishedBatch = Math.Max(_finishedBatch, batch.Id);
                        }

                        continue;
                    }

                    if (identity.HasValue)
                    {
                        PushIdentity(identity.Value.Key, identity.Value.Value);
                        continue;
                    }

                    var next = Read(sequence, sequence < 0 ? 0 : _waitSeconds);
                    if (next == long.MinValue)
                    {
                        // No answer: back off, but wake at once for local work.
                        _wake.WaitOne(2000);
                    }
                    else
                    {
                        sequence = next;
                    }
                }
                catch (Exception error)
                {
                    _write("worker-error", new object[] { "error", error.GetType().Name + ": " + error.Message });
                    _wake.WaitOne(2000);
                }
            }
        }

        /// <summary>Read the snapshot (after = -1: the whole snapshot). Returns its sequence, or long.MinValue.</summary>
        private long Read(long after, int wait)
        {
            var path = after < 0
                ? "/v1/factions"
                : "/v1/factions?after=" + after.ToString(CultureInfo.InvariantCulture) + "&wait=" + wait.ToString(CultureInfo.InvariantCulture);
            var result = (after < 0 ? _client : _poll).Get(path);
            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null)
            {
                _write("snapshot-failed", new object[] { "status", result.Status, "error", result.Error ?? string.Empty });
                return long.MinValue;
            }

            if (result.Field("changed") != "True")
            {
                return long.Parse(result.Field("sequence"), CultureInfo.InvariantCulture);
            }

            var state = ClusterState.FromSnapshot(result.Json);
            if (state == null)
            {
                _write("snapshot-malformed", new object[0]);
                return long.MinValue;
            }

            // Names first: the game thread creates missing identities with them.
            FetchNames(state);
            lock (_gate)
            {
                _latest = state;
                _latestVersion++;
            }

            _write("snapshot", new object[] { "sequence", state.Sequence, "factions", state.ByTag.Count, "state", state.Describe() });
            return state.Sequence;
        }

        private void RunBatch(OpBatch batch)
        {
            long ignored;
            var known = batch.Basis ?? Latest(out ignored);
            var revisions = new Dictionary<string, long>(StringComparer.Ordinal);
            var ids = new Dictionary<string, long>(StringComparer.Ordinal);
            if (known != null)
            {
                foreach (var faction in known.ByTag.Values)
                {
                    revisions[faction.Tag] = faction.Revision;
                    ids[faction.Tag] = faction.Id;
                }
            }

            foreach (var op in batch.Ops)
            {
                var outcome = RunOp(op, ids, revisions);
                _write("op", new object[] { "batch", batch.Id, "op", op.ToString(), "result", outcome });
                if (outcome != "ok")
                {
                    // The Controller refused (a concurrent change won) or the answer
                    // is unknown: stop, re-read, and let the game thread converge.
                    _write("batch-stopped", new object[] { "batch", batch.Id, "at", op.ToString(), "result", outcome });
                    return;
                }
            }
        }

        private string RunOp(RegistryOp op, Dictionary<string, long> ids, Dictionary<string, long> revisions)
        {
            long id;
            long revision;
            var serializer = BridgeClient.Serializer();
            BridgeResult result;
            if (op.Kind == "create")
            {
                var body = new Dictionary<string, object>
                {
                    { "requestId", Guid.NewGuid().ToString("N") },
                    { "founder", op.Steam },
                    { "tag", op.Fields.Tag },
                    { "name", op.Fields.Name },
                    { "description", op.Fields.Description },
                    { "privateInfo", op.Fields.PrivateInfo },
                    { "openJoin", op.Fields.OpenJoin },
                };
                result = _client.Request("POST", "/v1/factions", serializer.Serialize(body));
            }
            else if (op.Kind == "relation")
            {
                if (!ids.TryGetValue(op.Tag, out id) || !ids.TryGetValue(op.Other, out revision))
                {
                    return "unknown-faction";
                }

                result = _client.Request(
                    "PUT",
                    "/v1/faction-relations/" + id.ToString(CultureInfo.InvariantCulture) + "/" + revision.ToString(CultureInfo.InvariantCulture),
                    serializer.Serialize(new Dictionary<string, object> { { "state", op.State } }));
            }
            else
            {
                if (!ids.TryGetValue(op.Tag, out id) || !revisions.TryGetValue(op.Tag, out revision))
                {
                    return "unknown-faction";
                }

                var path = "/v1/factions/" + id.ToString(CultureInfo.InvariantCulture);
                var expected = revision.ToString(CultureInfo.InvariantCulture);
                switch (op.Kind)
                {
                    case "update":
                        result = _client.Request("PUT", path, serializer.Serialize(new Dictionary<string, object>
                        {
                            { "expectedRevision", expected },
                            { "tag", op.Fields.Tag },
                            { "name", op.Fields.Name },
                            { "description", op.Fields.Description },
                            { "privateInfo", op.Fields.PrivateInfo },
                            { "openJoin", op.Fields.OpenJoin },
                        }));
                        break;
                    case "delete":
                        result = _client.Request("DELETE", path + "?expectedRevision=" + expected, null);
                        break;
                    case "put-member":
                        result = _client.Request("PUT", path + "/members/" + op.Steam, serializer.Serialize(new Dictionary<string, object>
                        {
                            { "rank", op.Rank },
                            { "expectedRevision", expected },
                        }));
                        break;
                    case "remove-member":
                        result = _client.Request("DELETE", path + "/members/" + op.Steam + "?expectedRevision=" + expected, null);
                        break;
                    default:
                        return "unknown-op";
                }
            }

            if (result.Outcome == BridgeOutcome.Uncertain)
            {
                return "uncertain:" + result.Status;
            }

            if (result.Outcome == BridgeOutcome.Refused)
            {
                var code = result.Field("error");
                return "refused:" + result.Status + ":" + (code.Length == 0 ? "?" : code);
            }

            // Track the faction the reply describes, so the next op in the batch
            // carries the revision this one produced.
            object faction;
            var row = result.Json != null && result.Json.TryGetValue("faction", out faction) ? faction as Dictionary<string, object> : null;
            if (row != null)
            {
                var tag = Convert.ToString(row["tag"], CultureInfo.InvariantCulture);
                ids[tag] = Convert.ToInt64(row["id"], CultureInfo.InvariantCulture);
                revisions[tag] = long.Parse(Convert.ToString(row["revision"], CultureInfo.InvariantCulture), CultureInfo.InvariantCulture);
            }
            else if (op.Kind == "delete" || op.Kind == "remove-member")
            {
                // The last member leaving removes the faction (faction: null).
                ids.Remove(op.Tag);
                revisions.Remove(op.Tag);
            }

            return "ok";
        }

        private void PushIdentity(string steam, string recordJson)
        {
            var body = "{\"schema\":\"heimdall.identity.v1\",\"record\":" + recordJson + "}";
            var result = _client.Request("PUT", "/v1/identities/" + steam, body);
            _write("identity-put", new object[] { "steam", steam, "status", result.Status, "changed", result.Field("changed"), "revision", result.Field("revision") });
            if (result.Outcome == BridgeOutcome.Accepted)
            {
                lock (_gate)
                {
                    _pushed[steam] = recordJson;
                }
            }
            else if (result.Outcome == BridgeOutcome.Uncertain)
            {
                lock (_gate)
                {
                    if (!_identities.ContainsKey(steam))
                    {
                        _identities[steam] = recordJson;
                    }
                }
            }
        }

        /// <summary>The cluster display name of a Steam ID, if the worker has fetched it (game thread safe).</summary>
        public string DisplayName(string steam)
        {
            lock (_gate)
            {
                string name;
                return _names.TryGetValue(steam, out name) ? name : null;
            }
        }

        /// <summary>Fetch the display names of members the cache does not know yet (worker thread).</summary>
        private void FetchNames(ClusterState state)
        {
            foreach (var faction in state.ByTag.Values)
            {
                foreach (var steam in faction.Members.Keys)
                {
                    lock (_gate)
                    {
                        if (_names.ContainsKey(steam))
                        {
                            continue;
                        }
                    }

                    var result = _client.Get("/v1/identities/" + steam);
                    string name = null;
                    if (result.Outcome == BridgeOutcome.Accepted && result.Json != null)
                    {
                        object record;
                        var row = result.Json.TryGetValue("record", out record) ? record as Dictionary<string, object> : null;
                        object value;
                        if (row != null && row.TryGetValue("displayName", out value))
                        {
                            name = Convert.ToString(value, CultureInfo.InvariantCulture);
                        }
                    }
                    else if (result.Status != 404)
                    {
                        continue;
                    }

                    lock (_gate)
                    {
                        // A Steam ID with no registry identity still gets a stable name.
                        _names[steam] = string.IsNullOrEmpty(name) ? "Player " + steam : name;
                    }
                }
            }
        }
    }
}
