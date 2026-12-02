using System;
using System.Collections.Generic;

namespace Heimdall.Native.Backup
{
    // Engine-free so verification can compile it with the .NET Framework csc
    // (C# 5): no $"", no ?., no expression bodies.

    public sealed class RetentionArchive
    {
        public string ArchiveId;
        public string SubjectId;
        public string ScheduleId;
        public long SlotUnixMs;
        public bool Verified;

        /// <summary>A restore journal for this archive is started or spawned.</summary>
        public bool InFlight;
    }

    public sealed class RetentionDecision
    {
        public string ArchiveId;
        public string SubjectId;
        public bool Delete;
        public string Reason;
    }

    /// <summary>
    /// Retention by count and age for one schedule. Rules, per subject:
    ///  - only this schedule's archives are considered (manual, cleanup and other
    ///    schedules' archives are never touched);
    ///  - only verified archives are ever deleted; unverified ones are left for review;
    ///  - an archive with an in-flight restore is never deleted;
    ///  - verified archives are ranked newest first; one is expired when its rank is
    ///    at or past keepCount, or when it is older than keepAgeMs;
    ///  - the newest verified archive of every subject is always kept. For a subject
    ///    whose grid is currently removed this is the guarantee that its last
    ///    verified archive survives; for a live subject it keeps one copy even if a
    ///    capture fails;
    ///  - because rank and age only grow with time, deletions are always the oldest.
    /// </summary>
    public static class RetentionPlanner
    {
        public static List<RetentionDecision> Plan(
            IEnumerable<RetentionArchive> archives, string scheduleId, int? keepCount, long? keepAgeMs,
            long nowUnixMs, ICollection<string> liveSubjects)
        {
            if (keepCount.HasValue && keepCount.Value < 1) throw new ArgumentException("keepCount must be at least 1");
            if (keepAgeMs.HasValue && keepAgeMs.Value <= 0) throw new ArgumentException("keepAgeMs must be positive");

            var bySubject = new SortedDictionary<string, List<RetentionArchive>>(StringComparer.Ordinal);
            foreach (RetentionArchive archive in archives)
            {
                if (archive == null || archive.ScheduleId != scheduleId) continue;
                string subject = archive.SubjectId ?? string.Empty;
                List<RetentionArchive> list;
                if (!bySubject.TryGetValue(subject, out list))
                {
                    list = new List<RetentionArchive>();
                    bySubject[subject] = list;
                }

                list.Add(archive);
            }

            var decisions = new List<RetentionDecision>();
            foreach (KeyValuePair<string, List<RetentionArchive>> pair in bySubject)
            {
                List<RetentionArchive> list = pair.Value;
                list.Sort(delegate (RetentionArchive a, RetentionArchive b)
                {
                    int c = b.SlotUnixMs.CompareTo(a.SlotUnixMs);
                    return c != 0 ? c : string.CompareOrdinal(b.ArchiveId, a.ArchiveId);
                });

                bool live = liveSubjects != null && liveSubjects.Contains(pair.Key);
                int rank = 0;
                foreach (RetentionArchive archive in list)
                {
                    var decision = new RetentionDecision { ArchiveId = archive.ArchiveId, SubjectId = pair.Key };
                    decisions.Add(decision);
                    if (!archive.Verified)
                    {
                        decision.Reason = "unverified-never-deleted";
                        continue;
                    }

                    int myRank = rank++;
                    if (myRank == 0)
                    {
                        decision.Reason = live ? "newest-verified" : "last-verified-of-removed-grid";
                        continue;
                    }

                    if (archive.InFlight)
                    {
                        decision.Reason = "restore-in-flight";
                        continue;
                    }

                    bool overCount = keepCount.HasValue && myRank >= keepCount.Value;
                    bool overAge = keepAgeMs.HasValue && nowUnixMs - archive.SlotUnixMs > keepAgeMs.Value;
                    if (overCount || overAge)
                    {
                        decision.Delete = true;
                        decision.Reason = overCount ? "beyond-keep-count" : "older-than-keep-age";
                    }
                    else
                    {
                        decision.Reason = "within-retention";
                    }
                }
            }

            return decisions;
        }

        public const long DayMs = 86400000L;
        public const long GiB = 1024L * 1024L * 1024L;

        /// <summary>
        /// L2-25 (BACKUP-SCHEDULES.md section 5): retention for whole-server archives
        /// (captureReason "capture-all") only. The caller passes only those; manual,
        /// cleanup, Fix ship and schedule archives never reach this planner.
        ///
        /// L2-28 (L9-13 #9, #10): archives are ranked **per grid** (each entity id in
        /// GridIds), not per grid group, so docking and undocking can't pin an archive of
        /// every combination for good: an archive is kept as "newest" only while it is the
        /// newest of at least one of its grids. An archive without GridIds is ranked by its
        /// subject, as before. Times are clamped to now, so a manifest dated in the future
        /// (a node clock that was once ahead) can't stay newest forever, and this run's own
        /// archives (CurrentRun) rank first and are never deleted by the same pass.
        ///
        /// Per grid, newest first (current run, then clamped CreatedUnixMs, then archive id):
        ///  - an unverified archive is never deleted and does not take a rank;
        ///  - an archive that is the newest verified one of any of its grids is kept;
        ///  - an archive of the current run, one with a restore journal, one a queued
        ///    restore waits for (Pinned), or one whose grid departed this server or was
        ///    removed by its owner (departed.json) is never deleted;
        ///  - otherwise an archive is deleted when its best rank is keepCount or later, or
        ///    when older than keepDays (0 = no age limit).
        /// Then the vault cap (0 = none): while the vault (every file in it, whatever
        /// made it) is larger than the cap, the oldest archives still kept for
        /// "within-retention" are deleted. Protected ones are never deleted for the
        /// cap; if the cap still cannot be met, CapBlocked is set.
        /// </summary>
        public static WholeServerPlan PlanWholeServer(
            IEnumerable<WholeServerArchive> archives, int keepCount, int keepDays, long capBytes, long vaultBytes, long nowUnixMs)
        {
            if (keepCount < 1) throw new ArgumentException("keepCount must be at least 1");
            if (keepDays < 0) throw new ArgumentException("keepDays must not be negative");
            var all = new List<WholeServerArchive>();
            foreach (WholeServerArchive archive in archives) if (archive != null) all.Add(archive);

            // Newest first: this run, then the clamped time, then the archive id.
            Comparison<WholeServerArchive> newestFirst = delegate (WholeServerArchive a, WholeServerArchive b)
            {
                if (a.CurrentRun != b.CurrentRun) return a.CurrentRun ? -1 : 1;
                int c = Clamp(b, nowUnixMs).CompareTo(Clamp(a, nowUnixMs));
                return c != 0 ? c : string.CompareOrdinal(b.ArchiveId, a.ArchiveId);
            };

            // Best (lowest) rank of each verified archive over its keys.
            var byKey = new SortedDictionary<string, List<WholeServerArchive>>(StringComparer.Ordinal);
            foreach (WholeServerArchive archive in all)
            {
                if (!archive.Verified) continue;
                foreach (string key in Keys(archive))
                {
                    List<WholeServerArchive> list;
                    if (!byKey.TryGetValue(key, out list))
                    {
                        list = new List<WholeServerArchive>();
                        byKey[key] = list;
                    }

                    list.Add(archive);
                }
            }

            var best = new Dictionary<WholeServerArchive, int>();
            foreach (List<WholeServerArchive> list in byKey.Values)
            {
                list.Sort(newestFirst);
                for (int rank = 0; rank < list.Count; rank++)
                {
                    int seen;
                    if (!best.TryGetValue(list[rank], out seen) || rank < seen) best[list[rank]] = rank;
                }
            }

            // Decisions in a stable order: subject, then newest first.
            all.Sort(delegate (WholeServerArchive a, WholeServerArchive b)
            {
                int c = string.CompareOrdinal(a.SubjectId ?? string.Empty, b.SubjectId ?? string.Empty);
                return c != 0 ? c : newestFirst(a, b);
            });

            var plan = new WholeServerPlan();
            var kept = new List<KeyValuePair<WholeServerArchive, RetentionDecision>>();
            long freed = 0;
            foreach (WholeServerArchive archive in all)
            {
                var decision = new RetentionDecision { ArchiveId = archive.ArchiveId, SubjectId = archive.SubjectId ?? string.Empty };
                plan.Decisions.Add(decision);
                if (!archive.Verified) { decision.Reason = "unverified-never-deleted"; continue; }
                int myRank = best[archive];
                if (myRank == 0) { decision.Reason = "newest-verified"; continue; }
                if (archive.CurrentRun) { decision.Reason = "current-run"; continue; }
                if (archive.HasRestoreJournal) { decision.Reason = "restore-journal"; continue; }
                if (archive.Pinned) { decision.Reason = "restore-queued"; continue; }
                if (archive.Departed) { decision.Reason = "departed-grid"; continue; }
                bool overCount = myRank >= keepCount;
                bool overAge = keepDays > 0 && nowUnixMs - Clamp(archive, nowUnixMs) > keepDays * DayMs;
                if (overCount || overAge)
                {
                    decision.Delete = true;
                    decision.Reason = overCount ? "beyond-keep-count" : "older-than-keep-days";
                    freed += Math.Max(0, archive.Bytes);
                    continue;
                }

                decision.Reason = "within-retention";
                kept.Add(new KeyValuePair<WholeServerArchive, RetentionDecision>(archive, decision));
            }

            long left = vaultBytes - freed;
            if (capBytes > 0 && left > capBytes)
            {
                kept.Sort(delegate (KeyValuePair<WholeServerArchive, RetentionDecision> a, KeyValuePair<WholeServerArchive, RetentionDecision> b)
                {
                    int c = Clamp(a.Key, nowUnixMs).CompareTo(Clamp(b.Key, nowUnixMs));
                    return c != 0 ? c : string.CompareOrdinal(a.Key.ArchiveId, b.Key.ArchiveId);
                });
                foreach (KeyValuePair<WholeServerArchive, RetentionDecision> item in kept)
                {
                    if (left <= capBytes) break;
                    item.Value.Delete = true;
                    item.Value.Reason = "over-vault-cap";
                    left -= Math.Max(0, item.Key.Bytes);
                }

                plan.CapBlocked = left > capBytes;
            }

            foreach (RetentionDecision decision in plan.Decisions) if (decision.Delete) plan.Pruned++;
            plan.VaultBytesAfter = Math.Max(0, left);
            return plan;
        }

        /// <summary>L2-28: a time from a node clock, never later than now.</summary>
        public static long Clamp(WholeServerArchive archive, long nowUnixMs)
        {
            return Math.Min(archive.CreatedUnixMs, nowUnixMs);
        }

        private static IEnumerable<string> Keys(WholeServerArchive archive)
        {
            if (archive.GridIds == null || archive.GridIds.Count == 0)
            {
                yield return "s:" + (archive.SubjectId ?? string.Empty);
                yield break;
            }

            foreach (long id in archive.GridIds) yield return "g:" + id.ToString(System.Globalization.CultureInfo.InvariantCulture);
        }
    }

    /// <summary>One whole-server archive (captureReason "capture-all") for PlanWholeServer.</summary>
    public sealed class WholeServerArchive
    {
        public string ArchiveId;
        public string SubjectId;
        public long CreatedUnixMs;
        public bool Verified;

        /// <summary>Any restore journal in the archive's restores folder (started, spawned, done or a lineage record).</summary>
        public bool HasRestoreJournal;

        /// <summary>A source grid of the archive is in departed.json (moved away, or removed by its owner).</summary>
        public bool Departed;

        /// <summary>The archive folder's size on disk.</summary>
        public long Bytes;

        /// <summary>L2-28: the entity ids of the archive's grids (its manifest's source ids); retention ranks by these.</summary>
        public List<long> GridIds;

        /// <summary>L2-28: made by the run doing this retention pass; never deleted by it.</summary>
        public bool CurrentRun;

        /// <summary>L2-28: a queued or claimed restore waits for this archive (the job's pinnedArchives).</summary>
        public bool Pinned;
    }

    public sealed class WholeServerPlan
    {
        public readonly List<RetentionDecision> Decisions = new List<RetentionDecision>();
        public int Pruned;
        public bool CapBlocked;
        public long VaultBytesAfter;
    }
}
