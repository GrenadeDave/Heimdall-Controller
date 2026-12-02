using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using Sandbox.ModAPI;
using VRage.Game.ModAPI;
using VRage.ModAPI;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-13: the AppDomain slots that keep a re-added grid in its archive's lineage,
    /// so a restore of that archive cannot duplicate it (rules in RestoreGuard).
    ///
    ///   heimdall.backup.v1.lineage   Action&lt;string archiveId, long[] newEntityIds&gt;
    ///       L7's Fix ship, right after it re-adds a ship it archived (new entity ids).
    ///       Recorded at once as a "descendant" journal of that archive (durable), and
    ///       its splits are followed and persisted like a restore's.
    ///   heimdall.backup.v1.departed  Action&lt;long[] entityIds, string toNode&gt;
    ///       A Heimdall transfer's source, when grids leave this server whole. A
    ///       player's restore of an archive holding one of them is then refused
    ///       (original-departed). A cluster migration writes the same departed.json
    ///       offline (format in RestoreGuard / BACKUP-LINEAGE notes in the report).
    ///
    /// Both are best effort for the caller: a bad call is logged, never thrown.
    /// </summary>
    internal static class BackupLineage
    {
        internal const string LineageSlot = "heimdall.backup.v1.lineage";
        internal const string DepartedSlot = "heimdall.backup.v1.departed";

        private static string _root;
        private static Action<string, string[]> _log;
        private static int _recorded, _departed, _refused, _rearmed;
        private static string _lastRefusal;

        internal static void Start(string root, Action<string, string[]> log)
        {
            _root = root;
            _log = log;
            AppDomain.CurrentDomain.SetData(LineageSlot, new Action<string, long[]>(Lineage));
            AppDomain.CurrentDomain.SetData(DepartedSlot, new Action<long[], string>(Departed));
            Log("lineage-start", "slots", LineageSlot + "," + DepartedSlot);
        }

        internal static Dictionary<string, object> Status()
        {
            return new Dictionary<string, object>
            {
                { "recorded", _recorded }, { "departed", _departed }, { "refused", _refused }, { "rearmed", _rearmed }, { "lastRefusal", _lastRefusal },
            };
        }

        /// <summary>The lineage slot. Writes the journal now; split tracking runs on the game thread.</summary>
        internal static void Lineage(string archiveId, long[] entityIds)
        {
            Record(archiveId, entityIds, "fix-ship");
        }

        /// <summary>Record descendants (also the lab op). Returns the journal id or null.</summary>
        internal static string Record(string archiveId, long[] entityIds, string source)
        {
            try
            {
                if (_root == null) return null;
                string refused;
                string requestId = RestoreGuard.RecordDescendants(_root, archiveId, entityIds, source, NowMs(), out refused);
                if (requestId == null)
                {
                    _refused++;
                    _lastRefusal = refused;
                    Log("lineage-refused", "archive", archiveId ?? "?", "reason", refused);
                    return null;
                }

                _recorded++;
                Log("lineage-recorded", "archive", archiveId, "request", requestId, "grids", (entityIds == null ? 0 : entityIds.Length).ToString(CultureInfo.InvariantCulture), "source", source);
                string journalPath = Vault.JournalPath(_root, archiveId, requestId);
                var ids = new List<long>(entityIds);
                Action track = delegate
                {
                    List<IMyCubeGrid> live = Live(ids);
                    if (live.Count > 0) BackupRunner.TrackSplits(archiveId + "/" + requestId, live, journalPath);
                };
                if (MyAPIGateway.Utilities != null) MyAPIGateway.Utilities.InvokeOnGameThread(track);
                return requestId;
            }
            catch (Exception error)
            {
                _refused++;
                _lastRefusal = "error:" + error.Message;
                Log("lineage-error", "archive", archiveId ?? "?", "error", BackupPlugin.Describe(error));
                return null;
            }
        }

        /// <summary>The departed slot.</summary>
        internal static void Departed(long[] entityIds, string toNode)
        {
            try
            {
                if (_root == null || entityIds == null || entityIds.Length == 0) return;
                int added = RestoreGuard.RecordDeparted(_root, entityIds, toNode, "transfer", NowMs());
                _departed += added;
                Log("lineage-departed", "grids", added.ToString(CultureInfo.InvariantCulture), "to", toNode ?? string.Empty);
            }
            catch (Exception error)
            {
                _refused++;
                _lastRefusal = "departed-error:" + error.Message;
                Log("lineage-error", "departed", "true", "error", BackupPlugin.Describe(error));
            }
        }

        /// <summary>
        /// After a restart the in-memory split tracking is gone: subscribe again to every
        /// live grid of every journal (restores and descendants) that is not removed.
        /// Game thread, once when the session is ready.
        /// </summary>
        internal static void Rearm()
        {
            if (_root == null) return;
            string vault = Path.Combine(_root, "vault");
            if (!Directory.Exists(vault)) return;
            int journals = 0, grids = 0;
            try
            {
                foreach (string dir in Directory.GetDirectories(vault))
                {
                    string archiveId = Path.GetFileName(dir);
                    string restores = Path.Combine(dir, "restores");
                    if (!Vault.IsSafeId(archiveId) || !Directory.Exists(restores)) continue;
                    foreach (string path in Directory.GetFiles(restores, "*.json"))
                    {
                        Dictionary<string, object> journal = Vault.ReadJson(path);
                        if (journal == null || Vault.Str(journal, "state") == "removed") continue;
                        string requestId = Vault.Str(journal, "requestId") ?? Path.GetFileNameWithoutExtension(path);
                        var ids = Vault.Longs(journal, "spawnedEntityIds");
                        ids.AddRange(Vault.Longs(journal, "splitEntityIds"));
                        List<IMyCubeGrid> live = Live(ids);
                        if (live.Count == 0) continue;
                        BackupRunner.TrackSplits(archiveId + "/" + requestId, live, path);
                        journals++;
                        grids += live.Count;
                    }
                }
            }
            catch (Exception error)
            {
                Log("lineage-error", "rearm", "true", "error", BackupPlugin.Describe(error));
            }

            _rearmed = journals;
            Log("lineage-rearmed", "journals", journals.ToString(CultureInfo.InvariantCulture), "grids", grids.ToString(CultureInfo.InvariantCulture));
        }

        private static List<IMyCubeGrid> Live(IEnumerable<long> ids)
        {
            var live = new List<IMyCubeGrid>();
            var seen = new HashSet<long>();
            foreach (long id in ids)
            {
                if (!seen.Add(id)) continue;
                IMyEntity entity;
                if (MyAPIGateway.Entities.TryGetEntityById(id, out entity) && entity is IMyCubeGrid && !entity.MarkedForClose) live.Add((IMyCubeGrid)entity);
            }

            return live;
        }

        private static long NowMs()
        {
            return (long)(DateTime.UtcNow - new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalMilliseconds;
        }

        private static void Log(string name, params string[] fields)
        {
            Action<string, string[]> log = _log;
            if (log != null) log(name, fields);
        }
    }
}
