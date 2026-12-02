using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using Heimdall.Native.Shared;
using Heimdall.Native.Shared.Engine;
using Sandbox.ModAPI;
using VRage.Game.ModAPI;
using VRage.ModAPI;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-25 (BACKUP-SCHEDULES.md sections 3 and 5): the capture-all op, a whole-server
    /// backup of every player grid group, then retention for whole-server archives.
    ///
    ///   { "op": "capture-all", "jobId", "runId" (32 hex), "trigger", "scope": "players" | "retention-only",
    ///     "retention": { "keepCount", "keepDays", "vaultCapGiB" } }
    ///
    /// Groups: every Physical group (Groups() never includes a projector's hologram), split at
    /// economy trade stations like cleanup subjects (L2-24b, CleanupGroups): a player's ship
    /// docked by connector to a station is its own subject, captured on its Mechanical link,
    /// and the station's part is never captured (notPlayer). When the station list can't be
    /// read, a group with any NPC-owned member is skipped as notPlayer (fail closed) and the
    /// result says stationsUnknown.
    /// A group that is not a player grid (CleanupOps.IsPlayerGroup: NPC, economy station,
    /// unowned or unknown owner) is counted notPlayer; a seated pilot is occupied; a group
    /// whose structure digest equals its newest verified whole-server archive is
    /// unchanged. Every other group is captured as "a-&lt;runId&gt;-&lt;n&gt;" (captureReason
    /// "capture-all", with trigger and runId in the manifest), one group per slice, through
    /// the same Capture op as every other archive. A capture that fails is counted and the
    /// run goes on.
    ///
    /// A retried job (its lease ran out) finds its own run's archives by runId: a subject
    /// already captured in this run is not captured again, and new archive numbers start
    /// after every folder the run left, so an interrupted capture is never reused.
    /// </summary>
    internal sealed partial class BackupRunner
    {
        internal const string CaptureAllReason = "capture-all";
        private const int MaxListedFailures = 50;
        private const int MaxListedArchives = 500;
        private const double SliceBudgetMs = 4.0;

        private IEnumerator CaptureAllOp(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            var watch = Stopwatch.StartNew();
            string runId = Vault.Str(command, "runId");
            string scope = Vault.Str(command, "scope") ?? "players";
            string trigger = Vault.Str(command, "trigger") ?? "manual";
            if (!IsRunId(runId)) { Refuse(result, "run-id-invalid", "runId must be 32 lowercase hex characters"); yield break; }
            if (scope != "players" && scope != "retention-only") { Refuse(result, "scope-invalid", scope); yield break; }
            var retention = command.ContainsKey("retention") ? command["retention"] as Dictionary<string, object> : null;
            int keepCount = IntOr(retention, "keepCount", 5);
            int keepDays = IntOr(retention, "keepDays", 14);
            int capGiB = IntOr(retention, "vaultCapGiB", 0);
            // L2-28 (L9-13 #13): archives a queued or claimed restore waits for.
            var pinned = new HashSet<string>(Strings(command, "pinnedArchives"), StringComparer.Ordinal);
            if (keepCount < 1 || keepCount > 100 || keepDays < 0 || keepDays > 365 || capGiB < 0 || capGiB > 10000)
            {
                Refuse(result, "retention-invalid", "keepCount 1-100, keepDays 0-365, vaultCapGiB 0-10000");
                yield break;
            }

            string vault = Path.Combine(_root, "vault");
            try
            {
                Directory.CreateDirectory(vault);
            }
            catch (Exception error)
            {
                // Nothing can run without the vault: the one way the job fails.
                Refuse(result, "vault-unavailable", error.GetType().Name + ": " + error.Message);
                yield break;
            }

            var summary = new Dictionary<string, object>
            {
                { "runId", runId }, { "trigger", trigger }, { "scope", scope },
            };
            int groups = 0, captured = 0, occupied = 0, unchanged = 0, holograms = 0, notPlayer = 0, failed = 0, already = 0;
            var failures = new List<object>();
            var archives = new List<object>();
            double captureGameThreadMs = 0;

            if (scope == "players")
            {
                holograms = HologramCount();
                // The vault scan is file I/O: a worker does it while frames go on.
                System.Threading.Tasks.Task<VaultScan> scanning = System.Threading.Tasks.Task.Run(delegate { return ScanWholeServer(runId, NowMs()); });
                while (!scanning.IsCompleted) yield return null;
                if (scanning.IsFaulted)
                {
                    Exception error = scanning.Exception.GetBaseException();
                    Refuse(result, "vault-unavailable", error.GetType().Name + ": " + error.Message);
                    yield break;
                }

                Dictionary<string, string> runSubjects = scanning.Result.RunSubjects;
                int next = scanning.Result.Next;
                Dictionary<string, string> newest = scanning.Result.Newest;
                // L2-27 fix: split at economy stations, so a station is never captured with a
                // player ship docked to it (BACKUP-SCHEDULES.md section 3).
                bool stationsKnown;
                HashSet<long> stations = EconomyStations(out stationsKnown);
                List<List<IMyCubeGrid>> physical = Groups(VRage.Game.ModAPI.GridLinkTypeEnum.Physical);
                var all = new List<List<IMyCubeGrid>>();
                var splitParts = new HashSet<List<IMyCubeGrid>>();
                foreach (List<IMyCubeGrid> whole in physical)
                {
                    List<List<IMyCubeGrid>> parts = SplitAtStation(whole, VRage.Game.ModAPI.GridLinkTypeEnum.Physical, stations);
                    all.AddRange(parts);
                    if (parts.Count > 1) foreach (List<IMyCubeGrid> part in parts) splitParts.Add(part);
                }

                if (!stationsKnown) summary["stationsUnknown"] = true;
                all.Sort(delegate (List<IMyCubeGrid> a, List<IMyCubeGrid> b) { return string.CompareOrdinal(SubjectId(a), SubjectId(b)); });
                yield return null;
                var slice = Stopwatch.StartNew();
                foreach (List<IMyCubeGrid> group in all)
                {
                    // The checks (and the digest for "unchanged") cost game-thread time too:
                    // never more than SliceBudgetMs of them in one frame.
                    if (slice.Elapsed.TotalMilliseconds >= SliceBudgetMs)
                    {
                        yield return null;
                        slice.Restart();
                    }

                    // A grid can close between two frames; it is no longer on the server.
                    if (group.Exists(delegate (IMyCubeGrid g) { return g.Closed || g.MarkedForClose; })) continue;
                    groups++;
                    // L2-24: only player grids are backed up; economy stations, NPC and
                    // unowned grids never are.
                    if (!IsPlayerGroup(group)) { notPlayer++; continue; }
                    if (group.Exists(delegate (IMyCubeGrid g) { return stations.Contains(g.EntityId) || (!stationsKnown && Owner(g).Kind == "npc"); })) { notPlayer++; continue; }
                    if (Occupied(group)) { occupied++; continue; }
                    string subject = SubjectId(group);
                    string earlier;
                    if (runSubjects.TryGetValue(subject, out earlier))
                    {
                        // A retry of this job: this subject is already in this run.
                        already++;
                        captured++;
                        if (archives.Count < MaxListedArchives) archives.Add(earlier);
                        continue;
                    }

                    string newestDigest;
                    if (newest.TryGetValue(subject, out newestDigest))
                    {
                        string digest = GridFingerprint.Structure(EngineGridReader.FromLive(group, EngineGridReader.SteamOwner)).Digest;
                        if (digest == newestDigest) { unchanged++; continue; }
                    }

                    string archiveId = "a-" + runId + "-" + (next++).ToString(CultureInfo.InvariantCulture);
                    var sub = new Dictionary<string, object>();
                    IEnumerator capture = Capture(new Dictionary<string, object>
                    {
                        { "entityId", Id(group[0].EntityId) },
                        { "archiveId", archiveId },
                        { "linkType", splitParts.Contains(group) ? "Mechanical" : "Physical" },
                        { "reason", CaptureAllReason },
                        { "trigger", trigger },
                        { "runId", runId },
                    }, sub);
                    bool threw = false;
                    while (true)
                    {
                        bool more;
                        try
                        {
                            more = capture.MoveNext();
                        }
                        catch (Exception error)
                        {
                            // One group's failure never stops the run.
                            threw = true;
                            sub["outcome"] = "error";
                            sub["reason"] = "capture-threw";
                            sub["detail"] = error.GetType().Name + ": " + error.Message;
                            more = false;
                        }

                        if (!more) break;
                        yield return null;
                    }

                    string outcome = Vault.Str(sub, "outcome");
                    var timings = sub.ContainsKey("timings") ? sub["timings"] as Dictionary<string, object> : null;
                    if (timings != null && timings.ContainsKey("captureTotalGameThreadMs"))
                    {
                        captureGameThreadMs += Convert.ToDouble(timings["captureTotalGameThreadMs"], CultureInfo.InvariantCulture);
                    }

                    if (!threw && outcome == "captured")
                    {
                        captured++;
                        if (archives.Count < MaxListedArchives) archives.Add(archiveId);
                    }
                    else if (!threw && Vault.Str(sub, "reason") == "occupied")
                    {
                        // A pilot sat down between the check and the capture.
                        occupied++;
                    }
                    else
                    {
                        failed++;
                        if (failures.Count < MaxListedFailures)
                        {
                            failures.Add(new Dictionary<string, object>
                            {
                                { "subjectId", subject }, { "entityId", Id(group[0].EntityId) }, { "archiveId", archiveId },
                                { "outcome", outcome }, { "reason", Vault.Str(sub, "reason") },
                            });
                        }
                    }

                    yield return null;
                    slice.Restart();
                }
            }

            summary["groups"] = groups;
            summary["captured"] = captured;
            summary["alreadyInRun"] = already;
            summary["skipped"] = new Dictionary<string, object>
            {
                { "occupied", occupied }, { "unchanged", unchanged }, { "hologram", holograms }, { "notPlayer", notPlayer },
            };
            summary["failed"] = failed;
            summary["failures"] = failures;
            summary["archives"] = archives;
            summary["captureGameThreadMs"] = Math.Round(captureGameThreadMs, 3);

            // Retention, every run (section 5): whole-server archives only.
            // Files only, so on a worker; the frames go on meanwhile.
            long now = NowMs();
            System.Threading.Tasks.Task<Dictionary<string, object>> pruning = System.Threading.Tasks.Task.Run(delegate { return ApplyWholeServerRetention(runId, keepCount, keepDays, capGiB, now, pinned); });
            while (!pruning.IsCompleted) yield return null;
            if (pruning.IsFaulted)
            {
                // The captures stand; the next run (or the daily pass) prunes again.
                Exception error = pruning.Exception.GetBaseException();
                summary["retentionError"] = error.GetType().Name + ": " + error.Message;
                summary["pruned"] = 0;
                summary["vaultBytes"] = null;
                summary["capBlocked"] = false;
            }
            else
            {
                Dictionary<string, object> pruned = pruning.Result;
                summary["retention"] = pruned;
                summary["pruned"] = pruned["pruned"];
                summary["vaultBytes"] = pruned["vaultBytes"];
                summary["capBlocked"] = pruned["capBlocked"];
            }

            summary["wallMs"] = Math.Round(watch.Elapsed.TotalMilliseconds, 3);
            result["captureAll"] = summary;
            result["outcome"] = "ok";
        }

        internal static bool IsRunId(string value)
        {
            if (value == null || value.Length != 32) return false;
            foreach (char c in value) if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'))) return false;
            return true;
        }

        private static int IntOr(Dictionary<string, object> data, string key, int fallback)
        {
            if (data == null || !data.ContainsKey(key) || data[key] == null) return fallback;
            int value;
            return int.TryParse(Convert.ToString(data[key], CultureInfo.InvariantCulture), NumberStyles.Integer, CultureInfo.InvariantCulture, out value) ? value : -1;
        }

        /// <summary>Projector holograms in the world (never captured; counted for the status).</summary>
        private static int HologramCount()
        {
            var entities = new HashSet<IMyEntity>();
            MyAPIGateway.Entities.GetEntities(entities, e => e is IMyCubeGrid && !e.Closed && !e.MarkedForClose && IsProjection(e));
            return entities.Count;
        }

        /// <summary>
        /// The structure digest of each subject's newest verified whole-server archive; the
        /// subjects this run already captured (a retried job); and the next free archive
        /// number for this run (after every "a-&lt;runId&gt;-&lt;n&gt;" folder, with or without a manifest).
        /// </summary>
        private sealed class VaultScan
        {
            public Dictionary<string, string> Newest;
            public Dictionary<string, string> RunSubjects;
            public int Next;
        }

        private VaultScan ScanWholeServer(string runId, long now)
        {
            var newest = new Dictionary<string, string>(StringComparer.Ordinal);
            var newestAt = new Dictionary<string, long>(StringComparer.Ordinal);
            var runSubjects = new Dictionary<string, string>(StringComparer.Ordinal);
            int next = 1;
            string prefix = "a-" + runId + "-";
            foreach (string dir in Directory.GetDirectories(Path.Combine(_root, "vault")))
            {
                string name = Path.GetFileName(dir);
                int n;
                if (name.StartsWith(prefix, StringComparison.Ordinal)
                    && int.TryParse(name.Substring(prefix.Length), NumberStyles.None, CultureInfo.InvariantCulture, out n) && n >= next)
                {
                    next = n + 1;
                }

                Dictionary<string, object> manifest = ReadManifestQuietly(dir);
                if (manifest == null || Vault.Str(manifest, "captureReason") != CaptureAllReason) continue;
                string subject = Vault.Str(manifest, "subjectId");
                if (subject == null || !Vault.Bool(manifest, "verified")) continue;
                if (Vault.Str(manifest, "runId") == runId) runSubjects[subject] = Vault.Str(manifest, "archiveId");
                // L2-28 (L9-13 #9): a future-dated manifest counts as made now.
                long at = Math.Min(LongOr(manifest, "createdUnixMs"), now);
                long seen;
                if (!newestAt.TryGetValue(subject, out seen) || at > seen)
                {
                    newestAt[subject] = at;
                    newest[subject] = Vault.Str(manifest, "structureDigest");
                }
            }

            return new VaultScan { Newest = newest, RunSubjects = runSubjects, Next = next };
        }

        private static Dictionary<string, object> ReadManifestQuietly(string dir)
        {
            try
            {
                string path = Path.Combine(dir, "manifest.json");
                return File.Exists(path) ? Vault.ReadJson(path) : null;
            }
            catch (Exception)
            {
                return null;
            }
        }

        private static long LongOr(Dictionary<string, object> data, string key)
        {
            long value;
            return long.TryParse(Vault.Str(data, key) ?? "0", NumberStyles.Integer, CultureInfo.InvariantCulture, out value) ? value : 0;
        }

        private static long DirectoryBytes(string dir)
        {
            long total = 0;
            try
            {
                foreach (string file in Directory.GetFiles(dir, "*", SearchOption.AllDirectories))
                {
                    try
                    {
                        total += new FileInfo(file).Length;
                    }
                    catch (Exception)
                    {
                    }
                }
            }
            catch (Exception)
            {
            }

            return total;
        }

        /// <summary>
        /// Section 5: plan with RetentionPlanner.PlanWholeServer over this server's
        /// whole-server archives, then delete what it marks. Every deletion is logged
        /// to capture-all/retired.jsonl first. The Controller's index marks a deleted
        /// archive retired on its next sync.
        /// </summary>
        private Dictionary<string, object> ApplyWholeServerRetention(string runId, int keepCount, int keepDays, int capGiB, long now, HashSet<string> pinned)
        {
            string vault = Path.Combine(_root, "vault");
            HashSet<long> departed = RestoreGuard.ReadDeparted(_root);
            var archives = new List<WholeServerArchive>();
            long vaultBytes = 0;
            foreach (string dir in Directory.GetDirectories(vault))
            {
                long bytes = DirectoryBytes(dir);
                vaultBytes += bytes;
                Dictionary<string, object> manifest = ReadManifestQuietly(dir);
                if (manifest == null || Vault.Str(manifest, "captureReason") != CaptureAllReason) continue;
                // L2-28 (L9-13 #12): the folder scanned is the one retention may delete. A manifest
                // naming another archive, or a folder name that isn't a safe id, is left alone.
                string folder = Path.GetFileName(dir);
                if (!Vault.IsSafeId(folder) || Vault.Str(manifest, "archiveId") != folder) continue;
                string restores = Path.Combine(dir, "restores");
                bool journal = Directory.Exists(restores) && Directory.GetFiles(restores, "*.json").Length > 0;
                bool gone = false;
                foreach (long id in SourceIds(manifest)) gone |= departed.Contains(id);
                archives.Add(new WholeServerArchive
                {
                    ArchiveId = folder,
                    SubjectId = Vault.Str(manifest, "subjectId"),
                    CreatedUnixMs = LongOr(manifest, "createdUnixMs"),
                    Verified = Vault.Bool(manifest, "verified"),
                    HasRestoreJournal = journal,
                    Departed = gone,
                    Bytes = bytes,
                    GridIds = new List<long>(SourceIds(manifest)),
                    CurrentRun = Vault.Str(manifest, "runId") == runId,
                    Pinned = pinned.Contains(folder),
                });
            }

            // Files beside the archive folders count toward the vault too.
            foreach (string file in Directory.GetFiles(vault))
            {
                try
                {
                    vaultBytes += new FileInfo(file).Length;
                }
                catch (Exception)
                {
                }
            }

            WholeServerPlan plan = RetentionPlanner.PlanWholeServer(archives, keepCount, keepDays, capGiB * RetentionPlanner.GiB, vaultBytes, now);
            string log = Path.Combine(_root, "capture-all", "retired.jsonl");
            Directory.CreateDirectory(Path.GetDirectoryName(log));
            var deleted = new List<object>();
            var reasons = new Dictionary<string, object>();
            int removed = 0, notRemoved = 0;
            foreach (RetentionDecision decision in plan.Decisions)
            {
                object count;
                reasons[decision.Reason] = (reasons.TryGetValue(decision.Reason, out count) ? Convert.ToInt32(count, CultureInfo.InvariantCulture) : 0) + 1;
                if (!decision.Delete) continue;
                string dir = Path.Combine(vault, decision.ArchiveId);
                try
                {
                    File.AppendAllText(log, BackupPlugin.Json(new Dictionary<string, object>
                    {
                        { "archiveId", decision.ArchiveId }, { "subjectId", decision.SubjectId }, { "reason", decision.Reason },
                        { "runId", runId }, { "retiredUnixMs", now },
                    }) + "\n");
                    Directory.Delete(dir, true);
                }
                catch (Exception)
                {
                }

                if (Directory.Exists(dir))
                {
                    notRemoved++;
                    continue;
                }

                removed++;
                if (deleted.Count < 200) deleted.Add(new Dictionary<string, object> { { "archiveId", decision.ArchiveId }, { "reason", decision.Reason } });
            }

            // The vault as it is now, not as planned (a delete can fail).
            long after = 0;
            foreach (string dir in Directory.GetDirectories(vault)) after += DirectoryBytes(dir);
            foreach (string file in Directory.GetFiles(vault))
            {
                try
                {
                    after += new FileInfo(file).Length;
                }
                catch (Exception)
                {
                }
            }

            long cap = capGiB * RetentionPlanner.GiB;
            return new Dictionary<string, object>
            {
                { "keepCount", keepCount }, { "keepDays", keepDays }, { "vaultCapGiB", capGiB },
                { "wholeServerArchives", archives.Count }, { "pruned", removed }, { "notRemoved", notRemoved },
                { "reasons", reasons }, { "deleted", deleted },
                { "vaultBytesBefore", vaultBytes }, { "vaultBytes", after },
                { "capBlocked", cap > 0 && after > cap },
            };
        }
    }
}
