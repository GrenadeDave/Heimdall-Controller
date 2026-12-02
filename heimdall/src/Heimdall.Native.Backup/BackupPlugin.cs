using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Text;
using System.Web.Script.Serialization;
using Sandbox.ModAPI;
using VRage.Plugins;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2 Slice B: grid backup and restore inside a  Keen dedicated server.
    ///
    /// The plugin runs one command file per boot, on the game thread, after the
    /// session has been ready for a fixed number of frames. Every command writes
    /// its result into one receipt. The harness decides pass or fail from the
    /// receipts; the plugin only reports what the engine did.
    ///
    /// Environment:
    ///   HEIMDALL_BACKUP_DIR       instance-local working folder (vault/, receipts/)
    ///   HEIMDALL_BACKUP_COMMANDS  path of the command file for this boot
    ///   HEIMDALL_BACKUP_LABEL     receipt name for this boot
    ///   HEIMDALL_BACKUP_DELAY     frames to wait after the session is ready (default 300)
    ///   HEIMDALL_BACKUP_OBSERVATION[_SECONDS]  keep a cleanup observation current (ObservationProducer.cs)
    ///   HEIMDALL_BACKUP_SUN[_WORLD]  keep the Atlas sun direction current (SunReport.cs)
    /// Without HEIMDALL_BACKUP_DIR the plugin stays inert.
    /// </summary>
    public sealed partial class BackupPlugin : IPlugin
    {
        private string _dir;
        private string _label;
        private string _commandsPath;
        private long _delay = 300;
        private long _updates;
        private long _readyAt = -1;
        private IEnumerator _run;
        private bool _finished;
        private readonly List<Dictionary<string, object>> _results = new List<Dictionary<string, object>>();
        private Dictionary<string, object> _shared;
        private readonly Stopwatch _clock = Stopwatch.StartNew();
        private readonly FrameMeter _meter = new FrameMeter();

        // Unattended schedules: off unless HEIMDALL_BACKUP_SCHEDULES names a file with
        // both "enabled": true and "unattended": true. Re-read before every tick, so
        // turning either off in the file stops the next tick.
        private string _schedulesPath;
        private bool _unattended;
        private long _nextTick = -1;
        private int _tickCount;
        private IEnumerator _tickRun;
        private List<Dictionary<string, object>> _tickResults;

        // Controller jobs over the bridge (HEIMDALL_BRIDGE_FILE). Without a bridge
        // file the plugin only runs lab command files.
        private JobAgent _agent;
        private string _bridgeState = "unset";
        private ClaimedJob _job;
        private IEnumerator _jobRun;
        private List<Dictionary<string, object>> _jobResults;
        private int _jobsRun;

        public void Init(object gameInstance)
        {
            _dir = Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_DIR");
            if (string.IsNullOrEmpty(_dir))
            {
                _finished = true;
                return;
            }

            _label = Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_LABEL") ?? "boot";
            _commandsPath = Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_COMMANDS");
            long delay;
            if (long.TryParse(Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_DELAY"), out delay) && delay > 0) _delay = delay;

            Directory.CreateDirectory(Path.Combine(_dir, "receipts"));
            _schedulesPath = Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_SCHEDULES") ?? Path.Combine(_dir, "schedules.json");
            string bridgeFile = Environment.GetEnvironmentVariable("HEIMDALL_BRIDGE_FILE");
            if (!string.IsNullOrEmpty(bridgeFile))
            {
                string reason;
                Heimdall.Native.Destination.BridgeCredential credential = Heimdall.Native.Destination.BridgeCredential.Load(bridgeFile, out reason);
                if (credential != null)
                {
                    _agent = new JobAgent(credential, Event);
                    _agent.Start();
                    _bridgeState = "channel:" + credential.Node;
                }
                else
                {
                    _bridgeState = "bridge-unavailable:" + reason;
                }
            }
            _unattended = UnattendedEnabled();
            InitObservation();
            InitFrames();
            InitSun();
            // L2-12: block refresh on spawn. Off until a configure job (or refresh/settings.json) turns it on.
            BlockRefresh.Start(_dir, Event);
            // L2-13: Fix ship and transfers keep re-added grids in their archive's lineage.
            BackupLineage.Start(_dir, Event);
            // L2-20 (N3): how much of an archived ship its owner may grind off (since the archive
            // was taken) and still restore it as a player: ownerRemovalPercent in
            // backup-settings.json, else HEIMDALL_BACKUP_OWNER_REMOVAL_PERCENT, else 10. Read at start.
            string ownerSource;
            int ownerPercent = RestoreGuard.OwnerSharePercent(_dir, Environment.GetEnvironmentVariable("HEIMDALL_BACKUP_OWNER_REMOVAL_PERCENT"), out ownerSource);
            RestoreGuard.OwnerShare = ownerPercent / 100.0;
            Event("owner-removal-share", "percent", ownerPercent.ToString(System.Globalization.CultureInfo.InvariantCulture), "source", ownerSource);
            _shared = ProbeShared();
            Event("init", "label", _label, "commands", _commandsPath ?? string.Empty, "bridge", _bridgeState, "shared", Json(_shared));
            RegisterCommandHandlers();
        }

        /// <summary>
        /// Answers "does a sibling Heimdall.Native.Shared.dll resolve inside Keen?".
        /// The reference is in a separate non-inlined method so a resolution
        /// failure surfaces here as a catchable exception, not as a JIT failure of Init.
        /// </summary>
        private static Dictionary<string, object> ProbeShared()
        {
            var result = new Dictionary<string, object>();
            Assembly self = typeof(BackupPlugin).Assembly;
            result["pluginLocation"] = SafeLocation(self);
#if SHARED_SOURCE
            result["mode"] = "source";
#else
            result["mode"] = "dll";
#endif
            try
            {
                result["fingerprintVersion"] = SharedVersion();
                Assembly shared = SharedAssembly();
                result["sharedAssembly"] = shared.FullName;
                result["sharedLocation"] = SafeLocation(shared);
                result["sameAssemblyAsPlugin"] = ReferenceEquals(shared, self);
                result["resolved"] = true;
            }
            catch (Exception error)
            {
                result["resolved"] = false;
                result["error"] = Describe(error);
            }

            var loaded = new List<string>();
            foreach (Assembly assembly in AppDomain.CurrentDomain.GetAssemblies())
            {
                string name = assembly.GetName().Name;
                if (name.StartsWith("Heimdall.Native.", StringComparison.Ordinal)) loaded.Add(name + "@" + SafeLocation(assembly));
            }

            result["loadedHeimdallAssemblies"] = loaded;
            return result;
        }

        [MethodImpl(MethodImplOptions.NoInlining)]
        private static int SharedVersion()
        {
            return Heimdall.Native.Shared.GridFingerprint.Version;
        }

        [MethodImpl(MethodImplOptions.NoInlining)]
        private static Assembly SharedAssembly()
        {
            return typeof(Heimdall.Native.Shared.GridFingerprint).Assembly;
        }

        private static string SafeLocation(Assembly assembly)
        {
            try
            {
                return string.IsNullOrEmpty(assembly.Location) ? "(no location)" : assembly.Location;
            }
            catch (Exception)
            {
                return "(dynamic)";
            }
        }

        public void Update()
        {
            if (_dir == null) return;
            _updates++;
            _meter.Tick();
            FrameStep();
            if (MyAPIGateway.Session == null || MyAPIGateway.Entities == null) return;
            SunStep();
            if (_readyAt < 0)
            {
                _readyAt = _updates;
                Event("session-ready", "frame", Num(_updates), "unattended", _unattended ? "true" : "false");
                BackupLineage.Rearm();
                // L2-16: an archived original ground or merged away by its owner's side is a departure.
                OwnerRemoval.Start(_dir, Event);
            }

            if (_updates - _readyAt < _delay) return;
            UnattendedStep();
            JobStep();
            ObservationStep();
            if (_finished) return;

            try
            {
                if (_run == null)
                {
                    if (!(_shared != null && _shared.ContainsKey("resolved") && (bool)_shared["resolved"]))
                    {
                        Finish("shared-library-unresolved");
                        return;
                    }

                    _run = new BackupRunner(_dir, ReadCommands(), _results, Event, _meter).Run();
                }

                if (!_run.MoveNext()) Finish(null);
            }
            catch (Exception error)
            {
                var failure = new Dictionary<string, object>();
                failure["op"] = "runner";
                failure["outcome"] = "error";
                failure["error"] = Describe(error);
                failure["stack"] = error.ToString();
                _results.Add(failure);
                Finish("runner-error");
            }
        }

        /// <summary>One Controller job at a time, after the lab command file (if any) is done.</summary>
        private void JobStep()
        {
            try
            {
                if (_jobRun == null)
                {
                    // A cleanup observation finishes its pass first (it is read-only and short).
                    if (_observationRun != null) return;
                    // Command-handler jobs run any time; Controller jobs wait for the lab run.
                    _job = TakeLocalJob();
                    if (_job == null && _agent != null && _finished) _job = _agent.TakeJob();
                    if (_job == null) return;
                    if (_agent != null) _agent.Busy = true;
                    _jobResults = new List<Dictionary<string, object>>();
                    var runner = new BackupRunner(_dir, BackupRunner.CommandsFor(_job, _dir, _agent == null ? "cluster-local" : _agent.Cluster), _jobResults, Event, new FrameMeter())
                    {
                        Agent = _agent,
                        SchedulesPath = _schedulesPath,
                    };
                    _jobRun = runner.Run();
                    Event("job-start", "job", _job.JobId, "kind", _job.Kind);
                }

                if (_jobRun.MoveNext()) return;
                FinishJob(null);
            }
            catch (Exception error)
            {
                FinishJob(Describe(error));
            }
        }

        private void FinishJob(string error)
        {
            bool succeeded;
            string outcome;
            Dictionary<string, object> summary;
            BackupRunner.Summarize(_job, _jobResults ?? new List<Dictionary<string, object>>(), out succeeded, out outcome, out summary);
            if (error != null)
            {
                succeeded = false;
                outcome = "plugin-error";
                summary["error"] = error;
            }

            if (_localRunning != null)
            {
                FinishLocal(succeeded, outcome, _jobResults ?? new List<Dictionary<string, object>>());
            }
            else
            {
                _agent.Report(_job.JobId, succeeded, outcome, summary);
                BackupRunner.NotifyPlayer(_job, _jobResults, outcome);
            }
            _jobsRun++;
            Vault.WriteAtomic(Path.Combine(_dir, "receipts", "job-" + BackupRunner.JobHex(_job.JobId) + ".json"), Json(new Dictionary<string, object>
            {
                { "schema", "heimdall.backup.receipt/1" }, { "label", _job.JobId }, { "kind", _job.Kind },
                { "succeeded", succeeded }, { "outcome", outcome }, { "results", _jobResults },
            }));
            Event("job-done", "job", _job.JobId, "outcome", outcome);
            if (_job.Kind == "schedules") _unattended = UnattendedEnabled();
            _job = null;
            _jobRun = null;
            _jobResults = null;
            if (_agent != null) _agent.Busy = false;
        }

        private bool UnattendedEnabled()
        {
            try
            {
                if (string.IsNullOrEmpty(_schedulesPath) || !File.Exists(_schedulesPath)) return false;
                var data = new JavaScriptSerializer().DeserializeObject(File.ReadAllText(_schedulesPath)) as Dictionary<string, object>;
                return data != null && Vault.Str(data, "schema") == "heimdall.backup.schedules/1" && Vault.Bool(data, "enabled") && Vault.Bool(data, "unattended");
            }
            catch (Exception)
            {
                return false;
            }
        }

        private void UnattendedStep()
        {
            if (!_unattended) return;
            try
            {
                if (_tickRun == null)
                {
                    if (_nextTick < 0) _nextTick = _updates;
                    if (_updates < _nextTick || _observationRun != null) return;
                    if (!UnattendedEnabled())
                    {
                        _unattended = false;
                        Event("unattended-stopped", "reason", "disabled in schedules file");
                        return;
                    }

                    _tickResults = new List<Dictionary<string, object>>();
                    var command = new Dictionary<string, object> { { "op", "schedule-tick" }, { "schedules", _schedulesPath } };
                    _tickRun = new BackupRunner(_dir, new List<Dictionary<string, object>> { command }, _tickResults, Event, new FrameMeter()).Run();
                }

                if (_tickRun.MoveNext()) return;
                _tickRun = null;
                _tickCount++;
                var receipt = new Dictionary<string, object>
                {
                    { "schema", "heimdall.backup.receipt/1" }, { "label", "unattended-" + _tickCount.ToString(CultureInfo.InvariantCulture) },
                    { "frames", _updates }, { "results", _tickResults },
                };
                Vault.WriteAtomic(Path.Combine(_dir, "receipts", _label + "-unattended-" + _tickCount.ToString(CultureInfo.InvariantCulture) + ".json"), Json(receipt));
                long seconds = 60;
                try
                {
                    var data = new JavaScriptSerializer().DeserializeObject(File.ReadAllText(_schedulesPath)) as Dictionary<string, object>;
                    long parsed;
                    if (data != null && long.TryParse(Vault.Str(data, "tickSeconds"), out parsed)) seconds = Math.Max(5, parsed);
                }
                catch (Exception)
                {
                }

                _nextTick = _updates + seconds * 60;
            }
            catch (Exception error)
            {
                _tickRun = null;
                _unattended = false;
                Event("unattended-error", "error", Describe(error));
            }
        }

        private List<Dictionary<string, object>> ReadCommands()
        {
            var list = new List<Dictionary<string, object>>();
            if (string.IsNullOrEmpty(_commandsPath) || !File.Exists(_commandsPath)) return list;
            var data = (Dictionary<string, object>)new JavaScriptSerializer().DeserializeObject(File.ReadAllText(_commandsPath));
            object commands;
            if (data.TryGetValue("commands", out commands) && commands is object[])
            {
                foreach (object command in (object[])commands) list.Add((Dictionary<string, object>)command);
            }

            return list;
        }

        private void Finish(string failure)
        {
            _finished = true;
            var receipt = new Dictionary<string, object>();
            receipt["schema"] = "heimdall.backup.receipt/1";
            receipt["label"] = _label;
            receipt["shared"] = _shared;
            receipt["failure"] = failure;
            receipt["frames"] = _updates;
            receipt["readyFrame"] = _readyAt;
            receipt["pluginElapsedMs"] = _clock.Elapsed.TotalMilliseconds;
            receipt["results"] = _results;
            string path = Path.Combine(_dir, "receipts", _label + ".json");
            Vault.WriteAtomic(path, Json(receipt));
            Event("finished", "failure", failure ?? string.Empty, "receipt", path);
        }

        public void Dispose()
        {
            UnregisterCommandHandlers();
            if (_agent != null) _agent.Dispose();
            // L2-18: the owner-side grind tally survives a stop.
            OwnerRemoval.Flush();
        }

        internal void Event(string name, params string[] pairs)
        {
            try
            {
                var line = new StringBuilder();
                line.Append(DateTime.UtcNow.ToString("o", CultureInfo.InvariantCulture)).Append(' ').Append(name);
                for (int i = 0; i + 1 < pairs.Length; i += 2) line.Append(' ').Append(pairs[i]).Append('=').Append(pairs[i + 1]);
                File.AppendAllText(Path.Combine(_dir, "receipts", _label + ".log"), line.Append('\n').ToString(), new UTF8Encoding(false));
            }
            catch (Exception)
            {
                // Logging must never take the server down.
            }
        }

        internal static string Json(object value)
        {
            return new JavaScriptSerializer { MaxJsonLength = int.MaxValue, RecursionLimit = 64 }.Serialize(value);
        }

        internal static string Num(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
        }

        internal static string Describe(Exception error)
        {
            Exception real = error is TargetInvocationException && error.InnerException != null ? error.InnerException : error;
            return real.GetType().Name + ": " + real.Message;
        }
    }
}
