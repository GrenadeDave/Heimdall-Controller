using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Destination
{
    /// <summary>A hold the operator resolved, handed back to the plugin that raised it.</summary>
    public sealed class ResolvedHold
    {
        public long Id;
        public string Reason;
        public string Action;
        public string Note;
        public object Context;
    }

    /// <summary>
    /// The plugin half of operator hold review (slice E). A worker raises a
    /// hold when it stops an attempt for review; the tracker reports it to the
    /// Controller (POST /v1/authority/{grid}/holds) and polls the grid's holds
    /// until the operator resolves it, then returns the action (release, retry
    /// or abandon) to the worker. Worker thread only.
    /// </summary>
    public sealed class HoldTracker
    {
        public const string Schema = "heimdall.transfer-hold.v1";

        private sealed class Pending
        {
            public WireProposal Proposal;
            public string Reason;
            public string Detail;
            public object Context;
            public long Id;
            public bool Reported;
        }

        private readonly BridgeClient _client;
        private readonly string _side;
        private readonly Action<string, string[]> _report;
        private readonly List<Pending> _pending = new List<Pending>();

        public HoldTracker(BridgeClient client, string side, Action<string, string[]> report)
        {
            _client = client;
            _side = side;
            _report = report;
        }

        public bool HasOpen
        {
            get { return _pending.Count > 0; }
        }

        public bool IsOpen(string reason)
        {
            return _pending.Exists(p => p.Reason == reason);
        }

        /// <summary>Raise a hold once per reason; <paramref name="context"/> comes back on resolution.</summary>
        public void Raise(WireProposal proposal, string reason, string detail, object context)
        {
            if (_client == null || proposal == null || _pending.Exists(p => p.Reason == reason))
            {
                return;
            }

            _pending.Add(new Pending
            {
                Proposal = proposal,
                Reason = reason,
                Detail = detail == null ? string.Empty : (detail.Length > 500 ? detail.Substring(0, 500) : detail),
                Context = context
            });
        }

        /// <summary>Report what is unreported, then return every hold the operator resolved since the last poll.</summary>
        public List<ResolvedHold> Poll()
        {
            var resolved = new List<ResolvedHold>();
            if (_client == null || _pending.Count == 0)
            {
                return resolved;
            }

            foreach (var pending in _pending)
            {
                if (pending.Reported)
                {
                    continue;
                }

                var result = _client.Post(
                    "/v1/authority/" + pending.Proposal.LogicalGrid + "/holds",
                    new Dictionary<string, object>
                    {
                        { "schema", Schema },
                        { "proposal", pending.Proposal.ToWire() },
                        { "side", _side },
                        { "reason", pending.Reason },
                        { "detail", pending.Detail }
                    });
                if (result.Outcome == BridgeOutcome.Accepted && result.Json != null)
                {
                    var hold = result.Json.ContainsKey("hold") ? result.Json["hold"] as Dictionary<string, object> : null;
                    long id;
                    if (hold != null && long.TryParse(Convert.ToString(hold["id"], CultureInfo.InvariantCulture), out id))
                    {
                        pending.Id = id;
                        pending.Reported = true;
                        Report("hold-reported", "id", id.ToString(CultureInfo.InvariantCulture), "reason", pending.Reason, "existing", result.Field("existing"));
                    }
                }
                else if (result.Outcome == BridgeOutcome.Refused)
                {
                    // The attempt moved on (proposal-mismatch) or the reason is
                    // not reviewable: nothing to wait for.
                    pending.Reported = true;
                    pending.Id = -1;
                    Report("hold-report-refused", "reason", pending.Reason, "status", result.Status.ToString(CultureInfo.InvariantCulture), "error", result.Field("error"));
                }
            }

            var grids = new HashSet<string>();
            foreach (var pending in _pending)
            {
                if (pending.Reported && pending.Id > 0)
                {
                    grids.Add(pending.Proposal.LogicalGrid);
                }
            }

            foreach (var grid in grids)
            {
                var read = _client.Get("/v1/authority/" + grid + "/holds");
                if (read.Outcome != BridgeOutcome.Accepted || read.Json == null || !read.Json.ContainsKey("holds"))
                {
                    continue;
                }

                var list = read.Json["holds"] as IEnumerable;
                if (list == null)
                {
                    continue;
                }

                foreach (var item in list)
                {
                    var hold = item as Dictionary<string, object>;
                    if (hold == null || Text(hold, "status") != "resolved")
                    {
                        continue;
                    }

                    long id;
                    long.TryParse(Text(hold, "id"), NumberStyles.Integer, CultureInfo.InvariantCulture, out id);
                    var match = _pending.Find(p => p.Id == id);
                    if (match == null)
                    {
                        continue;
                    }

                    _pending.Remove(match);
                    resolved.Add(new ResolvedHold
                    {
                        Id = id,
                        Reason = match.Reason,
                        Action = Text(hold, "action"),
                        Note = Text(hold, "note"),
                        Context = match.Context
                    });
                    Report("hold-resolved", "id", id.ToString(CultureInfo.InvariantCulture), "reason", match.Reason, "action", Text(hold, "action"));
                }
            }

            // A refused report has nothing to wait for.
            _pending.RemoveAll(p => p.Reported && p.Id < 0);
            return resolved;
        }

        private void Report(string name, params string[] pairs)
        {
            if (_report != null)
            {
                _report(name, pairs);
            }
        }

        private static string Text(Dictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }
    }
}
