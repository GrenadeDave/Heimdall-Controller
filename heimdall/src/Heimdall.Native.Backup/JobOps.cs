using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using Sandbox.ModAPI;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// Controller jobs on the game thread. A claimed job is translated into the
    /// same ops the lab command files use, so a job and a lab run take one path:
    ///
    ///   capture    capture {entityId, archiveId "j-&lt;job hex&gt;"}
    ///   restore    restore {archiveId, requestId "r-&lt;job hex&gt;", placement, player|position,
    ///              strategy parallel, prewarm}, save
    ///   cleanup    observe, plan 1, cleanup (dry-run | archive)
    ///              [apply: observe, plan 2, cleanup (remove), save]
    ///   schedules  install-schedules {file}
    ///   terrain    preview: terrain-preview {settings}
    ///              apply:   terrain-apply {settings, cells}, save
    ///   refresh    configure: refresh-configure {settings}
    ///              status / catalog / log: refresh-status | refresh-catalog | refresh-log
    ///              sweep-preview: refresh-sweep {mode preview}
    ///              sweep-apply:   refresh-sweep {mode apply, grids?}, save
    ///   capture-all  capture-all {runId, trigger, scope, retention} (L2-25: every player
    ///              grid group, then whole-server retention; no world change, no save)
    ///
    /// Ids derive from the job id, so a retried job (lease expired) finds its own
    /// archive or restore journal and does not repeat the work.
    /// </summary>
    internal sealed partial class BackupRunner
    {
        internal JobAgent Agent { get; set; }

        internal static string JobHex(string jobId)
        {
            return jobId != null && jobId.StartsWith("job-", StringComparison.Ordinal) ? jobId.Substring(4) : jobId;
        }

        /// <summary>L2-28: a cleanup job's policy.filters list (exemptFactions, exemptGridNames).</summary>
        private static List<string> PolicyList(Dictionary<string, object> request, string key)
        {
            var policy = request.ContainsKey("policy") ? request["policy"] as Dictionary<string, object> : null;
            var filters = policy != null && policy.ContainsKey("filters") ? policy["filters"] as Dictionary<string, object> : null;
            return filters == null ? new List<string>() : Strings(filters, key);
        }

        internal static List<Dictionary<string, object>> CommandsFor(ClaimedJob job, string root, string cluster)
        {
            var list = new List<Dictionary<string, object>>();
            Dictionary<string, object> r = job.Request;
            string hex = JobHex(job.JobId);
            string exchange = Path.Combine(root, "exchange");
            switch (job.Kind)
            {
                case "capture":
                    list.Add(new Dictionary<string, object>
                    {
                        { "op", "capture" }, { "entityId", Vault.Str(r, "entityId") }, { "archiveId", Vault.Str(r, "archiveId") ?? "j-" + hex },
                        { "linkType", Vault.Str(r, "linkType") ?? "Physical" }, { "jobId", job.JobId },
                        { "reason", Vault.Str(r, "reason") ?? "operator-job" },
                    });
                    break;
                case "restore":
                    var restore = new Dictionary<string, object>
                    {
                        { "op", "restore" }, { "archiveId", Vault.Str(r, "archiveId") }, { "requestId", "r-" + hex },
                        { "placement", Vault.Str(r, "placement") ?? "original" }, { "strategy", "parallel" }, { "prewarm", true },
                        // Who asked, and whether an admin did: player rules apply to "player:..." unless limit is "admin".
                        { "requestedBy", job.RequestedBy }, { "limit", Vault.Str(r, "limit") },
                    };
                    if (r.ContainsKey("player") && r["player"] != null) restore["player"] = Vault.Str(r, "player");
                    if (r.ContainsKey("position") && r["position"] != null) restore["position"] = r["position"];
                    list.Add(restore);
                    list.Add(new Dictionary<string, object> { { "op", "save" } });
                    break;
                case "cleanup":
                    bool apply = Vault.Str(r, "mode") == "apply";
                    for (int pass = 1; pass <= (apply ? 2 : 1); pass++)
                    {
                        string observation = Path.Combine(exchange, hex + "-obs-" + pass + ".json");
                        string plan = Path.Combine(exchange, hex + "-plan-" + pass + ".json");
                        list.Add(new Dictionary<string, object>
                        {
                            { "op", "observe" }, { "path", observation }, { "clusterId", cluster }, { "linkType", "Physical" },
                            // L2-28: the node splits subjects at exempt NPC grids, so it needs the lists.
                            { "exemptFactions", PolicyList(r, "exemptFactions") }, { "exemptGridNames", PolicyList(r, "exemptGridNames") },
                        });
                        list.Add(new Dictionary<string, object> { { "op", "plan" }, { "jobId", job.JobId }, { "pass", pass }, { "observation", observation }, { "planPath", plan } });
                        list.Add(new Dictionary<string, object> { { "op", "cleanup" }, { "plan", plan } });
                    }

                    if (apply) list.Add(new Dictionary<string, object> { { "op", "save" } });
                    break;
                case "capture-all":
                    list.Add(new Dictionary<string, object>
                    {
                        { "op", "capture-all" }, { "jobId", job.JobId }, { "runId", Vault.Str(r, "runId") },
                        { "trigger", Vault.Str(r, "trigger") }, { "scope", Vault.Str(r, "scope") },
                        { "retention", r.ContainsKey("retention") ? r["retention"] : null },
                        // L2-28 (L9-13 #13): archives a queued restore waits for (added at claim).
                        { "pinnedArchives", r.ContainsKey("pinnedArchives") ? r["pinnedArchives"] : null },
                    });
                    break;
                case "schedules":
                    list.Add(new Dictionary<string, object> { { "op", "install-schedules" }, { "file", r.ContainsKey("file") ? r["file"] : null } });
                    break;
                case "terrain":
                    // Slice J: preview changes nothing; apply resets only the cells the operator
                    // approved from a preview, each rechecked live, then saves.
                    bool terrainApply = Vault.Str(r, "mode") == "apply";
                    var terrain = new Dictionary<string, object>
                    {
                        { "op", terrainApply ? "terrain-apply" : "terrain-preview" }, { "jobId", job.JobId },
                        { "settings", r.ContainsKey("settings") ? r["settings"] : null },
                    };
                    if (terrainApply) terrain["cells"] = r.ContainsKey("cells") ? r["cells"] : null;
                    list.Add(terrain);
                    if (terrainApply) list.Add(new Dictionary<string, object> { { "op", "save" } });
                    break;
                case "refresh":
                    // L2-12: block refresh on spawn. Only sweep-apply changes the world, then saves.
                    string refreshMode = Vault.Str(r, "mode");
                    switch (refreshMode)
                    {
                        case "configure":
                            list.Add(new Dictionary<string, object> { { "op", "refresh-configure" }, { "settings", r.ContainsKey("settings") ? r["settings"] : null } });
                            break;
                        case "status":
                            list.Add(new Dictionary<string, object> { { "op", "refresh-status" }, { "limit", 50 } });
                            break;
                        case "catalog":
                            list.Add(new Dictionary<string, object> { { "op", "refresh-catalog" } });
                            break;
                        case "log":
                            list.Add(new Dictionary<string, object> { { "op", "refresh-log" }, { "limit", 200 } });
                            break;
                        case "sweep-preview":
                            list.Add(new Dictionary<string, object> { { "op", "refresh-sweep" }, { "mode", "preview" } });
                            break;
                        case "sweep-apply":
                            var sweep = new Dictionary<string, object> { { "op", "refresh-sweep" }, { "mode", "apply" } };
                            if (r.ContainsKey("grids") && r["grids"] != null) sweep["grids"] = r["grids"];
                            list.Add(sweep);
                            list.Add(new Dictionary<string, object> { { "op", "save" } });
                            break;
                    }

                    break;
            }

            return list;
        }

        /// <summary>One small result for the Controller: success, an outcome code, and per-op essentials.</summary>
        internal static void Summarize(ClaimedJob job, List<Dictionary<string, object>> results, out bool succeeded, out string outcome, out Dictionary<string, object> summary)
        {
            var ops = new List<object>();
            var archives = new List<object>();
            var removed = new List<object>();
            Dictionary<string, object> captureAll = null;
            succeeded = results.Count > 0;
            outcome = job.Kind + "-done";
            foreach (Dictionary<string, object> result in results)
            {
                string op = Vault.Str(result, "op");
                string o = Vault.Str(result, "outcome") ?? "none";
                var row = new Dictionary<string, object> { { "op", op }, { "outcome", o } };
                foreach (string key in new[] { "reason", "archiveId", "requestId", "mode", "placementMode", "placementDistanceFromOriginalM", "report", "event" })
                {
                    if (result.ContainsKey(key) && result[key] != null) row[key] = result[key];
                }

                foreach (string key in new[] { "spawnedEntityIds", "removedEntityIds", "counts", "budget", "terrain", "sweep", "status", "swaps", "refused", "catalog", "fixes", "recent" })
                {
                    if (result.ContainsKey(key) && result[key] != null) row[key] = result[key];
                }

                if (result.ContainsKey("durability")) row["durability"] = Vault.Str((Dictionary<string, object>)result["durability"], "verdict");
                if (result.ContainsKey("frameStats")) row["maxFrameMs"] = ((Dictionary<string, object>)result["frameStats"])["maxFrameMs"];
                if (op == "capture" && Vault.Str(result, "archiveId") != null) archives.Add(Vault.Str(result, "archiveId"));
                if (op == "capture-all" && result.ContainsKey("captureAll")) captureAll = result["captureAll"] as Dictionary<string, object>;
                if (op == "cleanup" && result.ContainsKey("entries"))
                {
                    foreach (Dictionary<string, object> entry in Vault.List(result, "entries"))
                    {
                        if (Vault.Str(entry, "decision") == "removed") removed.Add(new Dictionary<string, object> { { "subjectId", Vault.Str(entry, "subjectId") }, { "archiveId", Vault.Str(entry, "archiveId") } });
                        if (Vault.Str(entry, "decision") == "archived") archives.Add(Vault.Str(entry, "archiveId"));
                    }
                }

                ops.Add(row);
                bool ok = o == "ok" || o == "captured" || o == "restored" || o == "already-restored" || o == "saved" || o == "verified" || o == "installed" || o == "previewed" || o == "applied" || o == "partial";
                if (op == "capture" && o == "refused" && Vault.Str(result, "reason") == "archive-exists" && Vault.Bool(result, "existingVerified"))
                {
                    ok = true;
                    row["outcome"] = "already-captured";
                }

                if (!ok)
                {
                    succeeded = false;
                    outcome = op + "-" + (Vault.Str(result, "reason") ?? o);
                }
            }

            if (succeeded)
            {
                switch (job.Kind)
                {
                    case "capture": outcome = "captured"; break;
                    case "restore": outcome = RestoreGuard.RestoreCode(RestoreGuard.RestoreResult(results), "restored") == "already-restored" ? "already-restored" : "restored"; break;
                    case "cleanup": outcome = Vault.Str(job.Request, "mode") == "apply" ? "cleaned" : "previewed"; break;
                    case "schedules": outcome = "installed"; break;
                    case "terrain": outcome = TerrainOutcome(results); break;
                    case "refresh": outcome = "refresh-" + (Vault.Str(job.Request, "mode") ?? "done"); break;
                    case "capture-all": outcome = Vault.Str(job.Request, "scope") == "retention-only" ? "retention-done" : "captured-all"; break;
                }
            }

            if (outcome.Length > 64) outcome = outcome.Substring(0, 64);
            string eventState = null;
            if (job.Kind == "cleanup")
            {
                // SDK event: one per finished cleanup job (operator dry run or apply, and
                // every unattended F20 slot, which runs as an apply job).
                eventState = SdkEvents.Publish("cleanup.run",
                    "jobId", job.JobId,
                    "removed", removed.Count,
                    "archived", archives.Count,
                    "mode", Vault.Str(job.Request, "mode") ?? "dry-run",
                    "outcome", outcome);
            }
            summary = new Dictionary<string, object>
            {
                { "schema", "heimdall.backup.job-result/1" }, { "jobId", job.JobId }, { "kind", job.Kind },
                { "archives", archives }, { "removed", removed }, { "ops", ops }, { "sdkEvent", eventState },
            };
            // L2-25: the run's counters at the top level, for GET /v1/backup/capture-all.
            if (captureAll != null) summary["captureAll"] = captureAll;
        }

        // ------------------------------------------------------------------
        // plan: ask the Controller for this pass's cleanup plan
        // ------------------------------------------------------------------

        private IEnumerator PlanOp(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            if (Agent == null) { Refuse(result, "no-bridge", "plan needs the Controller channel"); yield break; }
            string observation = Vault.Str(command, "observation");
            if (observation == null || !File.Exists(observation)) { Refuse(result, "observation-missing", "observe first"); yield break; }
            int pass = Convert.ToInt32(command["pass"], CultureInfo.InvariantCulture);
            PlanTicket ticket = Agent.RequestPlan(Vault.Str(command, "jobId"), pass, File.ReadAllText(observation));
            int frames = 0;
            while (!ticket.Done && frames < 3600)
            {
                frames++;
                yield return null;
            }

            result["frames"] = frames;
            if (!ticket.Done || ticket.Plan == null)
            {
                Refuse(result, "plan-unavailable", ticket.Error ?? "timeout");
                yield break;
            }

            Vault.WriteAtomic(Vault.Str(command, "planPath"), BackupPlugin.Json(ticket.Plan));
            result["mode"] = Vault.Str(ticket.Plan, "mode");
            result["candidates"] = Vault.List(ticket.Plan, "candidates").Count;
            result["outcome"] = "ok";
        }

        // ------------------------------------------------------------------
        // invoke-handler (lab only): call a Commands extension delegate exactly as
        // L5's plugin does (AppDomain data slot, BCL types), and record the callback.
        // ------------------------------------------------------------------

        private IEnumerator InvokeHandler(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string key = Vault.Str(command, "key");
            var handler = AppDomain.CurrentDomain.GetData(key) as Action<IDictionary<string, object>, Action<IDictionary<string, object>>>;
            if (handler == null) { Refuse(result, "no-handler", key); yield break; }
            var request = new Dictionary<string, object>();
            var given = command.ContainsKey("request") ? command["request"] as Dictionary<string, object> : null;
            if (given != null) foreach (KeyValuePair<string, object> pair in given) request[pair.Key] = pair.Value;
            if (request.ContainsKey("arguments") && request["arguments"] is object[])
            {
                var args = new List<string>();
                foreach (object a in (object[])request["arguments"]) args.Add(Convert.ToString(a, CultureInfo.InvariantCulture));
                request["arguments"] = args.ToArray();
            }

            if (request.ContainsKey("gridEntityIds") && request["gridEntityIds"] is object[])
            {
                var ids = new List<long>();
                foreach (object a in (object[])request["gridEntityIds"]) ids.Add(Convert.ToInt64(a, CultureInfo.InvariantCulture));
                request["gridEntityIds"] = ids.ToArray();
            }

            IDictionary<string, object> answer = null;
            int calls = 0;
            var started = System.Diagnostics.Stopwatch.StartNew();
            handler(request, delegate (IDictionary<string, object> payload) { System.Threading.Interlocked.Increment(ref calls); answer = payload; });
            result["handlerReturnedMs"] = started.Elapsed.TotalMilliseconds;
            int frames = 0;
            while (answer == null && frames < 18000)
            {
                frames++;
                yield return null;
            }

            // Wait a little longer: a second callback would be a contract break.
            for (int i = 0; i < 60; i++) yield return null;
            result["callbackCount"] = calls;
            result["callbackMs"] = started.Elapsed.TotalMilliseconds;
            result["frames"] = frames;
            if (answer == null) { Refuse(result, "handler-timeout", key); yield break; }
            var copy = new Dictionary<string, object>();
            foreach (KeyValuePair<string, object> pair in answer) copy[pair.Key] = pair.Value is long[] ? (object)new List<long>((long[])pair.Value) : pair.Value;
            result["callback"] = copy;
            result["outcome"] = "ok";
        }

        // ------------------------------------------------------------------
        // install-schedules: the operator enables or disables schedules
        // ------------------------------------------------------------------

        internal string SchedulesPath { get; set; }

        private IEnumerator InstallSchedules(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            var file = command.ContainsKey("file") ? command["file"] as Dictionary<string, object> : null;
            if (file == null || Vault.Str(file, "schema") != "heimdall.backup.schedules/1") { Refuse(result, "schedules-invalid", "needs heimdall.backup.schedules/1"); yield break; }
            string path = SchedulesPath ?? Path.Combine(_root, "schedules.json");
            Vault.WriteAtomic(path, BackupPlugin.Json(file));
            result["path"] = path;
            result["enabled"] = Vault.Bool(file, "enabled");
            result["unattended"] = Vault.Bool(file, "unattended");
            result["schedules"] = Vault.List(file, "schedules").Count;
            result["outcome"] = "installed";
        }

        private static string TerrainOutcome(List<Dictionary<string, object>> results)
        {
            foreach (Dictionary<string, object> result in results)
            {
                string o = Vault.Str(result, "outcome");
                if (o == "previewed") return "terrain-previewed";
                if (o == "applied") return "terrain-applied";
                if (o == "partial") return "terrain-partial";
            }

            return "terrain-done";
        }

        /// <summary>Tell a player how their restore went (player-requested jobs only).</summary>
        internal static void NotifyPlayer(ClaimedJob job, List<Dictionary<string, object>> results, string outcome)
        {
            if (job.RequestedBy == null || !job.RequestedBy.StartsWith("player:", StringComparison.Ordinal)) return;
            ulong steam;
            if (!ulong.TryParse(job.RequestedBy.Substring(7), out steam)) return;
            long identity = MyAPIGateway.Players.TryGetIdentityId(steam);
            if (identity == 0) return;
            Dictionary<string, object> restore = RestoreGuard.RestoreResult(results);
            string text = RestoreGuard.PlayerText(Vault.Str(job.Request, "archiveId") ?? job.JobId, RestoreGuard.RestoreCode(restore, outcome), restore);
            try
            {
                Sandbox.Game.MyVisualScriptLogicProvider.SendChatMessage(text, "Heimdall", identity, "Blue");
            }
            catch (Exception)
            {
            }
        }
    }
}
