using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// The production producer of the Controller's cleanup preview
    /// (<c>GET /v1/cleanup/preview</c> reads <c>--cleanup-observation</c>).
    ///
    ///   HEIMDALL_BACKUP_OBSERVATION          file to keep current (off when unset)
    ///   HEIMDALL_BACKUP_OBSERVATION_SECONDS  seconds between observations (default 300, min 60)
    ///
    /// Each pass runs the same read-only <c>observe</c> step a cleanup job runs
    /// (budgeted; a large world is covered round-robin across passes) and
    /// replaces the file atomically. It needs the bridge: the observation
    /// carries this node's ID and cluster ID, which the Controller checks.
    /// It never runs alongside a job or an unattended tick, and it never
    /// changes the world.
    /// </summary>
    public sealed partial class BackupPlugin
    {
        private string _observationPath;
        private long _observationEvery = 300;
        private long _nextObservation = -1;
        private int _observationOffset;
        private int _observations;
        private bool _observationSkipNoted;
        private IEnumerator _observationRun;
        private List<Dictionary<string, object>> _observationResults;

        private void InitObservation()
        {
            _observationPath = Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_OBSERVATION");
            long seconds;
            if (long.TryParse(Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_OBSERVATION_SECONDS"), NumberStyles.Integer, CultureInfo.InvariantCulture, out seconds))
            {
                _observationEvery = Math.Max(60, seconds);
            }
        }

        private void ObservationStep()
        {
            if (string.IsNullOrEmpty(_observationPath)) return;
            if (_agent == null)
            {
                if (!_observationSkipNoted) Event("observation-off", "reason", "no bridge: the observation needs this node's cluster ID");
                _observationSkipNoted = true;
                return;
            }

            try
            {
                if (_observationRun == null)
                {
                    if (_jobRun != null || _tickRun != null) return;
                    if (_nextObservation < 0) _nextObservation = _updates;
                    if (_updates < _nextObservation) return;
                    _observationResults = new List<Dictionary<string, object>>();
                    var command = new Dictionary<string, object>
                    {
                        { "op", "observe" }, { "path", _observationPath }, { "clusterId", _agent.Cluster },
                        { "nodeId", _agent.Node }, { "linkType", "Physical" },
                        { "offset", _observationOffset.ToString(CultureInfo.InvariantCulture) },
                    };
                    _observationRun = new BackupRunner(_dir, new List<Dictionary<string, object>> { command }, _observationResults, Event, new FrameMeter()).Run();
                }

                if (_observationRun.MoveNext()) return;
                _observationRun = null;
                _observations++;
                _nextObservation = _updates + _observationEvery * 60;
                Dictionary<string, object> result = _observationResults.Count > 0 ? _observationResults[0] : new Dictionary<string, object>();
                object budget;
                if (result.TryGetValue("budget", out budget) && budget is Dictionary<string, object>)
                {
                    int next;
                    if (int.TryParse(Vault.Str((Dictionary<string, object>)budget, "nextOffset"), NumberStyles.Integer, CultureInfo.InvariantCulture, out next)) _observationOffset = next;
                }

                // One line per pass is plenty: the file itself is the record.
                Event("observation", "count", _observations.ToString(CultureInfo.InvariantCulture),
                    "outcome", Vault.Str(result, "outcome") ?? "none", "groups", Vault.Str(result, "groups") ?? "0");
            }
            catch (Exception error)
            {
                _observationRun = null;
                _nextObservation = _updates + _observationEvery * 60;
                Event("observation-error", "error", Describe(error));
            }
        }
    }
}
