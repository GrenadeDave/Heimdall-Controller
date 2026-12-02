using System;
using System.Collections.Generic;
using System.Threading;
using Heimdall.Native.Destination;

namespace Heimdall.Native.Backup
{
    /// <summary>A Controller job this node claimed (heimdall.backup job view).</summary>
    internal sealed class ClaimedJob
    {
        public string JobId;
        public string Kind;
        public string RequestedBy;
        public Dictionary<string, object> Request;
    }

    /// <summary>A plan request from the game thread; the worker fills it in.</summary>
    internal sealed class PlanTicket
    {
        public string JobId;
        public int Pass;
        public string ObservationJson;
        public volatile bool Done;
        public Dictionary<string, object> Plan;
        public string Error;
    }

    /// <summary>
    /// The Backup plugin's only I/O thread ("heimdall-backup-io"). It claims jobs
    /// for this node over the authenticated bridge (L1's BridgeClient and node
    /// credential), fetches cleanup plans and reports results. The game thread
    /// talks to it only through these locked queues and never waits on HTTP.
    /// Results are kept until the Controller accepts them, so a lost reply is
    /// re-sent with the same bytes (the Controller accepts an identical replay).
    /// </summary>
    internal sealed class JobAgent : IDisposable
    {
        public const int PollMilliseconds = 3000;

        private readonly BridgeClient _client;
        private readonly ManualResetEvent _stop = new ManualResetEvent(false);
        private readonly AutoResetEvent _wake = new AutoResetEvent(false);
        private readonly object _gate = new object();
        private readonly Queue<ClaimedJob> _claimed = new Queue<ClaimedJob>();
        private readonly Queue<PlanTicket> _plans = new Queue<PlanTicket>();
        private readonly List<KeyValuePair<string, Dictionary<string, object>>> _results = new List<KeyValuePair<string, Dictionary<string, object>>>();
        private readonly Action<string, string[]> _log;
        private Thread _thread;
        private volatile bool _busy;

        // L2-15: one key per claim, kept across every retry of that claim
        // (BridgeClient's own retries and the next poll after an uncertain
        // outcome). The Controller answers a repeated key with the job it
        // already leased, so a claim whose reply was lost never leases a
        // second job. A new key only after a definite answer.
        private string _claimKey;

        public JobAgent(BridgeCredential credential, Action<string, string[]> log)
        {
            _client = new BridgeClient(credential, new HttpBridgeTransport(), _stop, 3, 250, 15000);
            _log = log;
        }

        public string Cluster
        {
            get { return _client.Credential.Cluster; }
        }

        public string Node
        {
            get { return _client.Credential.Node; }
        }

        /// <summary>Set by the game thread while it runs a job: no new claim meanwhile.</summary>
        public bool Busy
        {
            get { return _busy; }
            set { _busy = value; }
        }

        public void Start()
        {
            _thread = new Thread(Run) { IsBackground = true, Name = "heimdall-backup-io" };
            _thread.Start();
        }

        public ClaimedJob TakeJob()
        {
            lock (_gate)
            {
                return _claimed.Count > 0 ? _claimed.Dequeue() : null;
            }
        }

        public PlanTicket RequestPlan(string jobId, int pass, string observationJson)
        {
            var ticket = new PlanTicket { JobId = jobId, Pass = pass, ObservationJson = observationJson };
            lock (_gate) _plans.Enqueue(ticket);
            _wake.Set();
            return ticket;
        }

        public void Report(string jobId, bool succeeded, string outcome, Dictionary<string, object> result)
        {
            var body = new Dictionary<string, object> { { "succeeded", succeeded }, { "outcome", outcome }, { "result", result } };
            lock (_gate) _results.Add(new KeyValuePair<string, Dictionary<string, object>>(jobId, body));
            _wake.Set();
        }

        private void Run()
        {
            while (!_stop.WaitOne(0))
            {
                try
                {
                    SendResults();
                    ServePlans();
                    if (!_busy)
                    {
                        bool queued;
                        lock (_gate) queued = _claimed.Count > 0;
                        if (!queued) Claim();
                    }
                }
                catch (Exception error)
                {
                    Log("agent-error", "error", error.GetType().Name + ": " + error.Message);
                }

                WaitHandle.WaitAny(new WaitHandle[] { _stop, _wake }, PollMilliseconds);
            }
        }

        private void Claim()
        {
            if (_claimKey == null) _claimKey = Guid.NewGuid().ToString("N");
            BridgeResult result = _client.Post("/v1/backup/node/claim", new Dictionary<string, object> { { "claimKey", _claimKey } });
            if (result.Outcome == BridgeOutcome.Uncertain)
            {
                Log("claim-uncertain", "status", result.Status.ToString(), "key", _claimKey);
                return;
            }

            _claimKey = null;
            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null) return;
            object jobValue;
            var job = result.Json.TryGetValue("job", out jobValue) ? jobValue as Dictionary<string, object> : null;
            if (job == null) return;
            var claimed = new ClaimedJob
            {
                JobId = Convert.ToString(job["jobId"]),
                Kind = Convert.ToString(job["kind"]),
                RequestedBy = Convert.ToString(job["requestedBy"]),
                Request = job["request"] as Dictionary<string, object>,
            };
            if (claimed.Request == null) return;
            lock (_gate) _claimed.Enqueue(claimed);
            Log("job-claimed", "job", claimed.JobId, "kind", claimed.Kind, "by", claimed.RequestedBy);
        }

        private void ServePlans()
        {
            while (true)
            {
                PlanTicket ticket;
                lock (_gate)
                {
                    if (_plans.Count == 0) return;
                    ticket = _plans.Dequeue();
                }

                // The observation is already JSON; embed it without a re-parse.
                string body = "{\"pass\":" + ticket.Pass + ",\"observation\":" + ticket.ObservationJson + "}";
                BridgeResult result = PostRaw("/v1/backup/node/jobs/" + ticket.JobId + "/plan", body);
                if (result.Outcome == BridgeOutcome.Accepted && result.Json != null && result.Json.ContainsKey("plan"))
                {
                    ticket.Plan = result.Json["plan"] as Dictionary<string, object>;
                }
                else
                {
                    string code = result.Json != null && result.Json.ContainsKey("error") ? Convert.ToString(result.Json["error"]) : result.Error;
                    ticket.Error = "plan-" + result.Status + ":" + (string.IsNullOrEmpty(code) ? "unknown" : code);
                }

                ticket.Done = true;
            }
        }

        private BridgeResult PostRaw(string path, string body)
        {
            // BridgeClient.Post serializes a dictionary; a raw observation is sent as-is.
            var transport = new HttpBridgeTransport();
            var outcome = new BridgeResult { Outcome = BridgeOutcome.Uncertain };
            for (int attempt = 1; attempt <= 3; attempt++)
            {
                BridgeResponse response = transport.Send("POST", _client.Credential.Controller + path, _client.Credential.AuthorizationHeader, body, 30000);
                outcome.Status = response.Status;
                outcome.Body = response.Body;
                outcome.Error = response.Error;
                outcome.Attempts = attempt;
                if (!BridgeClient.Retryable(response.Status))
                {
                    outcome.Outcome = response.Status >= 200 && response.Status < 300 ? BridgeOutcome.Accepted : BridgeOutcome.Refused;
                    break;
                }

                if (_stop.WaitOne(250 << (attempt - 1))) break;
            }

            try
            {
                outcome.Json = string.IsNullOrEmpty(outcome.Body) ? null : BridgeClient.Serializer().DeserializeObject(outcome.Body) as Dictionary<string, object>;
            }
            catch (Exception)
            {
                outcome.Json = null;
            }

            return outcome;
        }

        private void SendResults()
        {
            List<KeyValuePair<string, Dictionary<string, object>>> pending;
            lock (_gate) pending = new List<KeyValuePair<string, Dictionary<string, object>>>(_results);
            foreach (KeyValuePair<string, Dictionary<string, object>> item in pending)
            {
                BridgeResult result = _client.Post("/v1/backup/node/jobs/" + item.Key + "/result", item.Value);
                if (result.Outcome == BridgeOutcome.Uncertain) continue;
                lock (_gate) _results.Remove(item);
                Log("job-reported", "job", item.Key, "status", result.Status.ToString(), "accepted", result.Outcome == BridgeOutcome.Accepted ? "true" : "false");
            }
        }

        public int PendingResults
        {
            get
            {
                lock (_gate) return _results.Count;
            }
        }

        private void Log(string name, params string[] pairs)
        {
            try
            {
                if (_log != null) _log(name, pairs);
            }
            catch (Exception)
            {
            }
        }

        public void Dispose()
        {
            _stop.Set();
            if (_thread != null) _thread.Join(5000);
        }
    }
}
