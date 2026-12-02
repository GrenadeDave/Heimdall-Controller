using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using Sandbox.ModAPI;
using VRage.Game.ModAPI;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Scheduled backups per player and per faction (heimdall.backup.schedules/1).
    ///
    ///   { "schema": "heimdall.backup.schedules/1", "enabled": false, "unattended": false,
    ///     "tickSeconds": 60,
    ///     "schedules": [ { "id", "scope": "player"|"faction",
    ///                      "subject": "id:&lt;identity&gt;" | "steam:&lt;id&gt;" | "faction:&lt;TAG&gt;",
    ///                      "intervalMs", "keepCount", "keepAgeMs", "linkType", "enabled" } ] }
    ///
    /// Both global switches default to false. "enabled" lets a schedule-tick
    /// command capture at all; "unattended" additionally lets the plugin tick on
    /// its own after its command file. A subject group is one Physical (default)
    /// group whose majority block owner is the player, or a member of the faction.
    /// Each due schedule captures every subject group, then applies retention to
    /// that schedule's own archives (RetentionPlanner).
    /// </summary>
    internal sealed partial class BackupRunner
    {
        private IEnumerator ScheduleTick(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            var watch = Stopwatch.StartNew();
            string path = Vault.Str(command, "schedules");
            Dictionary<string, object> file = path == null ? null : Vault.ReadJson(path);
            if (file == null || Vault.Str(file, "schema") != "heimdall.backup.schedules/1")
            {
                Refuse(result, "schedules-missing", "no heimdall.backup.schedules/1 file");
                yield break;
            }

            result["schedulesEnabled"] = Vault.Bool(file, "enabled");
            if (!Vault.Bool(file, "enabled"))
            {
                result["outcome"] = "disabled";
                yield break;
            }

            long now = command.ContainsKey("nowUnixMs") ? Convert.ToInt64(command["nowUnixMs"], CultureInfo.InvariantCulture) : NowMs();
            result["nowUnixMs"] = now;
            string statePath = Path.Combine(_root, "schedules", "state.json");
            Dictionary<string, object> state = Vault.ReadJson(statePath) ?? new Dictionary<string, object>();
            var ran = new List<object>();

            foreach (Dictionary<string, object> schedule in Vault.List(file, "schedules"))
            {
                string id = Vault.Str(schedule, "id");
                var entry = new Dictionary<string, object> { { "scheduleId", id } };
                ran.Add(entry);
                if (!Vault.IsSafeId(id) || id.Length > 40) { entry["outcome"] = "invalid-id"; continue; }
                if (!Vault.Bool(schedule, "enabled")) { entry["outcome"] = "schedule-disabled"; continue; }
                long interval = Convert.ToInt64(Vault.Str(schedule, "intervalMs") ?? "0", CultureInfo.InvariantCulture);
                if (interval <= 0) { entry["outcome"] = "invalid-interval"; continue; }
                long slot = now / interval * interval;
                long last;
                if (state.ContainsKey(id) && long.TryParse(Convert.ToString(state[id], CultureInfo.InvariantCulture), out last) && last >= slot)
                {
                    entry["outcome"] = "not-due";
                    entry["lastSlotUnixMs"] = last;
                    continue;
                }

                List<List<IMyCubeGrid>> subjects = SubjectGroups(schedule, entry);
                if (subjects == null) continue;
                var captured = new List<object>();
                int n = 0;
                foreach (List<IMyCubeGrid> group in subjects)
                {
                    n++;
                    string archiveId = "s-" + id + "-" + (slot / 1000).ToString(CultureInfo.InvariantCulture) + "-" + n.ToString(CultureInfo.InvariantCulture);
                    string existing = Vault.ArchiveDir(_root, archiveId);
                    string quarantined = null;
                    if (Directory.Exists(existing))
                    {
                        if (File.Exists(Path.Combine(existing, "manifest.json")))
                        {
                            captured.Add(new Dictionary<string, object> { { "archiveId", archiveId }, { "outcome", "already-captured" } });
                            continue;
                        }

                        // An interrupted capture (payload without manifest) never became an
                        // archive. Move it aside for review and capture this slot again.
                        quarantined = Path.Combine(_root, "incomplete", archiveId + "-" + NowMs().ToString(CultureInfo.InvariantCulture));
                        Directory.CreateDirectory(Path.Combine(_root, "incomplete"));
                        Directory.Move(existing, quarantined);
                    }


                    var sub = new Dictionary<string, object>();
                    IEnumerator capture = Capture(new Dictionary<string, object>
                    {
                        { "entityId", Id(group[0].EntityId) },
                        { "archiveId", archiveId },
                        { "linkType", Vault.Str(schedule, "linkType") ?? "Physical" },
                        { "scheduleId", id },
                        { "reason", "schedule" },
                        { "slotUnixMs", slot },
                    }, sub);
                    while (capture.MoveNext()) yield return null;
                    captured.Add(new Dictionary<string, object>
                    {
                        { "archiveId", archiveId },
                        { "subjectId", SubjectId(group) },
                        { "outcome", Vault.Str(sub, "outcome") },
                        { "reason", Vault.Str(sub, "reason") },
                        { "quarantinedIncomplete", quarantined },
                    });
                    yield return null;
                }

                entry["captured"] = captured;
                entry["slotUnixMs"] = slot;
                state[id] = slot;
                Vault.WriteAtomic(statePath, BackupPlugin.Json(state));

                int? keepCount = schedule.ContainsKey("keepCount") && schedule["keepCount"] != null ? (int?)Convert.ToInt32(schedule["keepCount"], CultureInfo.InvariantCulture) : null;
                long? keepAge = schedule.ContainsKey("keepAgeMs") && schedule["keepAgeMs"] != null ? (long?)Convert.ToInt64(schedule["keepAgeMs"], CultureInfo.InvariantCulture) : null;
                entry["retention"] = ApplyRetention(id, keepCount, keepAge, now);
                entry["outcome"] = "ran";
                yield return null;
            }

            result["schedules"] = ran;
            result["gameThreadWallMs"] = watch.Elapsed.TotalMilliseconds;
            result["outcome"] = "ok";
        }

        /// <summary>Live groups whose majority block owner is the schedule's player or a member of its faction.</summary>
        private List<List<IMyCubeGrid>> SubjectGroups(Dictionary<string, object> schedule, Dictionary<string, object> entry)
        {
            string scope = Vault.Str(schedule, "scope");
            string subject = Vault.Str(schedule, "subject") ?? string.Empty;
            var identities = new HashSet<long>();
            if (scope == "player" && subject.StartsWith("id:", StringComparison.Ordinal))
            {
                long id;
                if (long.TryParse(subject.Substring(3), out id)) identities.Add(id);
            }
            else if (scope == "player" && subject.StartsWith("steam:", StringComparison.Ordinal))
            {
                ulong steam;
                if (ulong.TryParse(subject.Substring(6), out steam))
                {
                    long id = MyAPIGateway.Players.TryGetIdentityId(steam);
                    if (id != 0) identities.Add(id);
                }
            }
            else if (scope == "faction" && subject.StartsWith("faction:", StringComparison.Ordinal))
            {
                IMyFaction faction = MyAPIGateway.Session.Factions.TryGetFactionByTag(subject.Substring(8));
                if (faction != null) foreach (long member in faction.Members.Keys) identities.Add(member);
                entry["factionMembers"] = identities.Count;
            }
            else
            {
                entry["outcome"] = "invalid-subject";
                return null;
            }

            if (identities.Count == 0)
            {
                entry["outcome"] = "subject-unknown";
                return null;
            }

            var groups = new List<List<IMyCubeGrid>>();
            int notPlayer = 0;
            foreach (List<IMyCubeGrid> group in Groups(Link(Vault.Str(schedule, "linkType"))))
            {
                if (Occupied(group)) continue;
                // L9-10 #2/#4: the subject owns most blocks, or is any big owner, or built most
                // blocks. A ship merged into (or docked to) an NPC grid stays its player's.
                bool matches = identities.Contains(MajorityOwnerIdentity(group)) || identities.Contains(MajorityBuilderIdentity(group));
                if (!matches) foreach (IMyCubeGrid grid in group) if (grid.BigOwners != null) foreach (long owner in grid.BigOwners) if (identities.Contains(owner)) matches = true;
                if (!matches) continue;
                // L2-24 (owner's rule): only player grids are backed up. A faction schedule can
                // name an NPC faction; its grids (and economy stations) are never captured.
                if (!IsPlayerGroup(group)) { notPlayer++; continue; }
                groups.Add(group);
            }

            entry["subjects"] = groups.Count;
            if (notPlayer > 0) entry["skippedNotPlayer"] = notPlayer;
            return groups;
        }

        /// <summary>L9-10 #2: the identity that built the most blocks (lowest id on a tie), or 0.</summary>
        private static long MajorityBuilderIdentity(List<IMyCubeGrid> group)
        {
            var counts = new Dictionary<long, int>();
            var blocks = new List<IMySlimBlock>();
            foreach (IMyCubeGrid grid in group)
            {
                blocks.Clear();
                grid.GetBlocks(blocks, null);
                foreach (IMySlimBlock block in blocks)
                {
                    if (block.BuiltBy == 0) continue;
                    int n;
                    counts.TryGetValue(block.BuiltBy, out n);
                    counts[block.BuiltBy] = n + 1;
                }
            }

            long best = 0;
            int bestCount = 0;
            foreach (KeyValuePair<long, int> pair in counts)
                if (pair.Value > bestCount || (pair.Value == bestCount && pair.Key < best)) { best = pair.Key; bestCount = pair.Value; }
            return best;
        }

        private static long MajorityOwnerIdentity(List<IMyCubeGrid> group)
        {
            var counts = new Dictionary<long, int>();
            var blocks = new List<IMySlimBlock>();
            foreach (IMyCubeGrid grid in group)
            {
                blocks.Clear();
                grid.GetBlocks(blocks, null);
                foreach (IMySlimBlock block in blocks)
                {
                    if (block.OwnerId == 0) continue;
                    int n;
                    counts.TryGetValue(block.OwnerId, out n);
                    counts[block.OwnerId] = n + 1;
                }
            }

            long best = 0;
            int bestCount = 0;
            foreach (KeyValuePair<long, int> pair in counts)
            {
                if (pair.Value > bestCount || (pair.Value == bestCount && pair.Key < best)) { best = pair.Key; bestCount = pair.Value; }
            }

            return best;
        }

        /// <summary>Plan with RetentionPlanner over this schedule's archives, then delete what it marks.</summary>
        private Dictionary<string, object> ApplyRetention(string scheduleId, int? keepCount, long? keepAge, long now)
        {
            var archives = new List<RetentionArchive>();
            var live = new HashSet<string>();
            string vault = Path.Combine(_root, "vault");
            if (Directory.Exists(vault))
            {
                foreach (string dir in Directory.GetDirectories(vault))
                {
                    Dictionary<string, object> manifest = Vault.ReadJson(Path.Combine(dir, "manifest.json"));
                    if (manifest == null || Vault.Str(manifest, "scheduleId") != scheduleId) continue;
                    string subject = Vault.Str(manifest, "subjectId");
                    bool present = false;
                    foreach (long id in SourceIds(manifest)) present |= Exists(id);
                    if (present && subject != null) live.Add(subject);
                    bool inFlight = false;
                    string restores = Path.Combine(dir, "restores");
                    if (Directory.Exists(restores))
                    {
                        foreach (string journalPath in Directory.GetFiles(restores, "*.json"))
                        {
                            string journalState = Vault.Str(Vault.ReadJson(journalPath), "state");
                            inFlight |= journalState == "started" || journalState == "spawned";
                        }
                    }

                    archives.Add(new RetentionArchive
                    {
                        ArchiveId = Vault.Str(manifest, "archiveId"),
                        SubjectId = subject,
                        ScheduleId = scheduleId,
                        SlotUnixMs = Convert.ToInt64(Vault.Str(manifest, "slotUnixMs") ?? Vault.Str(manifest, "createdUnixMs") ?? "0", CultureInfo.InvariantCulture),
                        Verified = Vault.Bool(manifest, "verified"),
                        InFlight = inFlight,
                    });
                }
            }

            List<RetentionDecision> plan = RetentionPlanner.Plan(archives, scheduleId, keepCount, keepAge, now, live);
            var decisions = new List<object>();
            int deleted = 0;
            foreach (RetentionDecision decision in plan)
            {
                var row = new Dictionary<string, object> { { "archiveId", decision.ArchiveId }, { "subjectId", decision.SubjectId }, { "delete", decision.Delete }, { "reason", decision.Reason } };
                decisions.Add(row);
                if (!decision.Delete) continue;
                string dir = Vault.ArchiveDir(_root, decision.ArchiveId);
                File.AppendAllText(Path.Combine(_root, "schedules", "retired.jsonl"), BackupPlugin.Json(new Dictionary<string, object>
                {
                    { "archiveId", decision.ArchiveId }, { "scheduleId", scheduleId }, { "subjectId", decision.SubjectId },
                    { "reason", decision.Reason }, { "retiredUnixMs", NowMs() }, { "clockUnixMs", now },
                }) + "\n");
                Directory.Delete(dir, true);
                row["deleted"] = !Directory.Exists(dir);
                deleted++;
            }

            return new Dictionary<string, object>
            {
                { "keepCount", keepCount }, { "keepAgeMs", keepAge }, { "archives", archives.Count },
                { "liveSubjects", live.Count }, { "deleted", deleted }, { "decisions", decisions },
            };
        }
    }
}
