using System;
using System.Collections.Generic;
using System.Globalization;
using Heimdall.Native.Destination;

namespace Heimdall.Native.Commands
{
    /// <summary>A reserve request for one authorized <c>kits.claim</c>.</summary>
    public sealed class KitReserveJob
    {
        public CommandVerdict Verdict;
        public string KitId;
        public long KitRevision;
    }

    /// <summary>The Controller's answer to a reserve, for the tick.</summary>
    public sealed class KitReserveReply
    {
        public KitReserveJob Request;
        /// <summary>reserved, refused or error.</summary>
        public string State;
        public string Reason;
        public long NextClaimAtUnixMs;
        public IDictionary<string, object> Claim;
    }

    /// <summary>L5-09: the worker's kit calls (COMMANDS.md section 17).</summary>
    public sealed partial class CommandWorker
    {
        public const int KitSyncMilliseconds = 15000;
        public const int MaxKitReserves = 64;
        /// <summary>L5-14: how often the node asks for its claims to reconcile.</summary>
        public const int KitReconcileMilliseconds = 5 * 60 * 1000;
        private long _lastKitReconcile = long.MinValue;

        private readonly Queue<KitReserveJob> _kitReserves = new Queue<KitReserveJob>();
        private readonly Queue<KitReserveReply> _kitReplies = new Queue<KitReserveReply>();
        private readonly Queue<IDictionary<string, object>> _kitReconciled = new Queue<IDictionary<string, object>>();
        private string[] _kitPlayers = new string[0];
        private bool _kitSyncNow;
        private bool _kitReconcileWanted;
        private long _lastKitSync = long.MinValue;

        public readonly KitCatalog Kits = new KitCatalog();
        public KitOutcomeBook KitOutcomes;

        /// <summary>Tick: the online players' Steam IDs (synced every 15 s).</summary>
        public void SetKitPlayers(string[] players, bool now)
        {
            lock (_gate)
            {
                _kitPlayers = players ?? new string[0];
                _kitSyncNow |= now;
            }

            if (now)
            {
                _wake.Set();
            }
        }

        /// <summary>The plugin, once the world is loaded: list this node's claims from earlier sessions.</summary>
        public void RequestKitReconcile()
        {
            lock (_gate)
            {
                _kitReconcileWanted = true;
            }

            _wake.Set();
        }

        public bool TrySubmitKitReserve(KitReserveJob job)
        {
            lock (_gate)
            {
                if (_kitReserves.Count >= MaxKitReserves)
                {
                    return false;
                }

                _kitReserves.Enqueue(job);
            }

            _wake.Set();
            return true;
        }

        public bool TryTakeKitReply(out KitReserveReply reply)
        {
            lock (_gate)
            {
                reply = _kitReplies.Count > 0 ? _kitReplies.Dequeue() : null;
                return reply != null;
            }
        }

        /// <summary>Tick: one claim from an earlier session to answer from the world markers.</summary>
        public bool TryTakeReconciled(out IDictionary<string, object> claim)
        {
            lock (_gate)
            {
                claim = _kitReconciled.Count > 0 ? _kitReconciled.Dequeue() : null;
                return claim != null;
            }
        }

        /// <summary>Tick: a claim's result, saved before it is posted.</summary>
        public void QueueKitOutcome(string claimId, string state, string reason)
        {
            if (KitOutcomes != null)
            {
                KitOutcomes.Add(claimId, state, reason);
            }

            lock (_gate)
            {
                _kitSyncNow = true;
            }

            _wake.Set();
        }

        public static Dictionary<string, object> KitReserveBody(KitReserveJob job)
        {
            var body = new Dictionary<string, object>();
            body["requestId"] = job.Verdict.Job.RequestId;
            body["subject"] = job.Verdict.Job.Actor;
            body["kitId"] = job.KitId;
            if (job.KitRevision > 0)
            {
                body["kitRevision"] = job.KitRevision;
            }

            return body;
        }

        private void PostKits(long nowTicks)
        {
            if (_client == null)
            {
                return;
            }

            // Outcomes first, then the reconcile, so a re-posted "delivered"
            // is checked against the world markers like any other.
            PostKitOutcomes();
            bool reconcile;
            lock (_gate)
            {
                // L5-14: after the first one (on load), every 5 minutes, so this
                // session's stale reserves are settled too.
                if (_lastKitReconcile != long.MinValue && unchecked(nowTicks - _lastKitReconcile) >= KitReconcileMilliseconds)
                {
                    _kitReconcileWanted = true;
                }

                reconcile = _kitReconcileWanted;
            }

            if (reconcile)
            {
                _lastKitReconcile = nowTicks;
            }

            if (reconcile)
            {
                var result = _client.Get("/v1/kits/reconcile");
                if (result.Outcome == BridgeOutcome.Accepted)
                {
                    _kitReconcileWanted = false;
                    object claims;
                    var count = 0;
                    if (result.Json != null && result.Json.TryGetValue("claims", out claims) && claims is System.Collections.IEnumerable)
                    {
                        lock (_gate)
                        {
                            foreach (var entry in (System.Collections.IEnumerable)claims)
                            {
                                var claim = entry as IDictionary<string, object>;
                                if (claim != null && _kitReconciled.Count < 256)
                                {
                                    _kitReconciled.Enqueue(claim);
                                    count++;
                                }
                            }
                        }
                    }

                    Report("kits-reconcile", "claims", count.ToString(CultureInfo.InvariantCulture));
                }
                else if (result.Outcome == BridgeOutcome.Refused)
                {
                    _kitReconcileWanted = false;
                    Report("kits-reconcile", "status", result.Status.ToString(CultureInfo.InvariantCulture), "error", result.Field("error"));
                }
            }

            while (true)
            {
                KitReserveJob job;
                lock (_gate)
                {
                    job = _kitReserves.Count > 0 ? _kitReserves.Dequeue() : null;
                }

                if (job == null)
                {
                    break;
                }

                var result = _client.Post("/v1/kits/claims", KitReserveBody(job));
                var reply = new KitReserveReply { Request = job, State = "error", Reason = result.Field("error") };
                if (result.Outcome == BridgeOutcome.Accepted && result.Json != null)
                {
                    reply.State = KitJson.Text(result.Json, "state") ?? "error";
                    reply.Reason = KitJson.Text(result.Json, "reason");
                    object next;
                    result.Json.TryGetValue("nextClaimAtUnixMs", out next);
                    reply.NextClaimAtUnixMs = KitJson.Long(next, 0);
                    reply.Claim = KitJson.Child(result.Json, "claim");
                }
                else if (result.Outcome == BridgeOutcome.Uncertain)
                {
                    reply.Reason = "controller-unreachable";
                }

                Report("kits-reserve", "requestId", job.Verdict.Job.RequestId, "kit", job.KitId, "state", reply.State,
                    "reason", reply.Reason ?? string.Empty, "status", result.Status.ToString(CultureInfo.InvariantCulture));
                lock (_gate)
                {
                    _kitReplies.Enqueue(reply);
                }
            }

            string[] players;
            bool due;
            lock (_gate)
            {
                players = _kitPlayers;
                // Nobody online and nothing asked for: no traffic.
                due = (players.Length > 0 || _kitSyncNow) &&
                      (_kitSyncNow || _lastKitSync == long.MinValue || unchecked(nowTicks - _lastKitSync) >= KitSyncMilliseconds);
                if (due)
                {
                    _kitSyncNow = false;
                }
            }

            if (due)
            {
                _lastKitSync = nowTicks;
                var body = new Dictionary<string, object>();
                body["catalogRevision"] = Kits.Revision;
                body["players"] = players;
                var result = _client.Post("/v1/kits/sync", body);
                if (result.Outcome == BridgeOutcome.Accepted)
                {
                    Kits.Apply(result.Json, DateTimeOffset.UtcNow.ToUnixTimeMilliseconds());
                }
                else
                {
                    Report("kits-sync", "status", result.Status.ToString(CultureInfo.InvariantCulture), "error", result.Field("error"));
                }
            }
        }

        private void PostKitOutcomes()
        {
            if (KitOutcomes == null)
            {
                return;
            }

            foreach (var entry in KitOutcomes.Snapshot())
            {
                var claim = KitJson.Text(entry, "claimId");
                var body = new Dictionary<string, object>();
                body["state"] = KitJson.Text(entry, "state");
                var reason = KitJson.Text(entry, "reason");
                if (!string.IsNullOrEmpty(reason))
                {
                    body["reason"] = reason;
                }

                var result = _client.Post("/v1/kits/claims/" + claim + "/outcome", body);
                Report("kits-outcome", "claim", claim, "state", (string)body["state"], "reason", reason ?? string.Empty,
                    "status", result.Status.ToString(CultureInfo.InvariantCulture), "error", result.Field("error"));
                if (result.Outcome == BridgeOutcome.Uncertain)
                {
                    // Kept: the next pass tries again.
                    return;
                }

                KitOutcomes.Remove(entry);
            }
        }
    }
}
