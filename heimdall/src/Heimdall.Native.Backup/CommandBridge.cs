using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Text;
using System.Threading.Tasks;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L5's Commands extension contract (COMMANDS.md §10): BCL-typed delegates in
    /// AppDomain data slots, so neither plugin references the other.
    ///
    ///   heimdall.commands.handler.v1:backup.list     !backup list [player|steamId]
    ///   heimdall.commands.handler.v1:backup.restore  !backup restore &lt;archiveId&gt; [here]
    ///   heimdall.commands.archiver.v1                archive-first for !grids delete
    ///
    /// Commands has already rank-checked and audited the command before it calls
    /// a handler on the game thread. A handler must not block the tick and must
    /// call back exactly once, from any thread, within 300 s. Here every handler
    /// reads the vault on a pool thread or queues a job for the game-thread runner,
    /// then calls back with the outcome.
    ///
    /// Rules enforced here:
    ///   backup.list     your own archives; another player's needs moderator or higher.
    ///   backup.restore  below admin: your own archive (owner steam:&lt;you&gt;), near you.
    ///                   admin/owner: any archive, at its original position, or near
    ///                   you with "here".
    ///   archiver        verified only when the capture is verified AND its members
    ///                   are exactly the requested gridEntityIds.
    /// </summary>
    public sealed partial class BackupPlugin
    {
        public const string ListKey = "heimdall.commands.handler.v1:backup.list";
        public const string RestoreKey = "heimdall.commands.handler.v1:backup.restore";
        public const string ArchiverKey = "heimdall.commands.archiver.v1";

        private sealed class LocalJob
        {
            public ClaimedJob Job;
            public Action<IDictionary<string, object>> Callback;
            public string Mode;
            public HashSet<long> Expected;
            public string ArchiveId;
            public bool CallbackDone;
        }

        private readonly object _localGate = new object();
        private readonly Queue<LocalJob> _local = new Queue<LocalJob>();
        private LocalJob _localRunning;

        private void RegisterCommandHandlers()
        {
            AppDomain.CurrentDomain.SetData(ListKey, new Action<IDictionary<string, object>, Action<IDictionary<string, object>>>(HandleList));
            AppDomain.CurrentDomain.SetData(RestoreKey, new Action<IDictionary<string, object>, Action<IDictionary<string, object>>>(HandleRestore));
            AppDomain.CurrentDomain.SetData(ArchiverKey, new Action<IDictionary<string, object>, Action<IDictionary<string, object>>>(HandleArchive));
            Event("commands-handlers-registered", "keys", ListKey + "," + RestoreKey + "," + ArchiverKey);
        }

        private void UnregisterCommandHandlers()
        {
            foreach (string key in new[] { ListKey, RestoreKey, ArchiverKey }) AppDomain.CurrentDomain.SetData(key, null);
        }

        private static string S(IDictionary<string, object> data, string key)
        {
            object value;
            return data != null && data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : null;
        }

        private static string[] Args(IDictionary<string, object> request)
        {
            object value;
            if (!request.TryGetValue("arguments", out value) || value == null) return new string[0];
            var strings = value as string[];
            if (strings != null) return strings;
            var objects = value as object[];
            if (objects == null) return new string[0];
            var list = new List<string>();
            foreach (object item in objects) list.Add(Convert.ToString(item, CultureInfo.InvariantCulture));
            return list.ToArray();
        }

        /// <summary>Built-in level of a rank name; custom ranks count as player here.</summary>
        private static int Level(string rank)
        {
            switch (rank)
            {
                case "owner": return 3;
                case "admin": return 2;
                case "moderator": return 1;
                default: return 0;
            }
        }

        private static void Reply(Action<IDictionary<string, object>> callback, bool ok, string reply, string detail)
        {
            if (reply != null && reply.Length > 2000) reply = reply.Substring(0, 2000);
            if (detail != null && detail.Length > 500) detail = detail.Substring(0, 500);
            try
            {
                callback(new Dictionary<string, object> { { "ok", ok }, { "reply", reply ?? string.Empty }, { "detail", detail ?? string.Empty } });
            }
            catch (Exception)
            {
                // The caller's callback failing is the caller's problem; never the tick's.
            }
        }

        private IEnumerable<Dictionary<string, object>> Manifests()
        {
            string vault = Path.Combine(_dir, "vault");
            if (!Directory.Exists(vault)) yield break;
            foreach (string dir in Directory.GetDirectories(vault))
            {
                Dictionary<string, object> manifest = Vault.ReadJson(Path.Combine(dir, "manifest.json"));
                if (manifest == null) continue;
                manifest["__removed"] = File.Exists(Path.Combine(dir, "removal.json"));
                yield return manifest;
            }
        }

        private void HandleList(IDictionary<string, object> request, Action<IDictionary<string, object>> callback)
        {
            string actor = S(request, "actorSteamId") ?? S(request, "actor");
            string target = S(request, "targetSubject");
            string rank = S(request, "rank");
            Task.Run(delegate
            {
                try
                {
                    string subject = string.IsNullOrEmpty(target) ? actor : target;
                    if (subject == null || subject == "console") { Reply(callback, false, "Name a player: !backup list <player>.", "no-subject"); return; }
                    if (subject != actor && Level(rank) < 1) { Reply(callback, false, "You can only list your own backups.", "rank"); return; }
                    string owner = "steam:" + subject;
                    var rows = new List<Dictionary<string, object>>();
                    foreach (Dictionary<string, object> manifest in Manifests())
                    {
                        if (Vault.Str(manifest, "owner") == owner && Vault.Bool(manifest, "verified")) rows.Add(manifest);
                    }

                    rows.Sort(delegate (Dictionary<string, object> a, Dictionary<string, object> b)
                    {
                        return string.CompareOrdinal(Vault.Str(b, "createdUnixMs") ?? "", Vault.Str(a, "createdUnixMs") ?? "");
                    });
                    if (rows.Count == 0) { Reply(callback, true, subject == actor ? "You have no backups." : "That player has no backups.", "count=0"); return; }
                    var text = new StringBuilder(subject == actor ? "Your backups (newest first):" : "Backups of " + subject + " (newest first):");
                    int shown = 0;
                    foreach (Dictionary<string, object> manifest in rows)
                    {
                        if (shown++ >= 20) break;
                        List<Dictionary<string, object>> members = Vault.List(manifest, "members");
                        text.Append("\n  ").Append(Vault.Str(manifest, "archiveId"));
                        if (members.Count > 0) text.Append("  ").Append(Vault.Str(members[0], "name"));
                        text.Append("  ").Append(Vault.Str(manifest, "blockCount")).Append(" blocks");
                        if ((bool)manifest["__removed"]) text.Append("  (removed)");
                    }

                    text.Append("\nRestore one with !backup restore <id>.");
                    Reply(callback, true, text.ToString(), "count=" + rows.Count.ToString(CultureInfo.InvariantCulture));
                }
                catch (Exception error)
                {
                    Reply(callback, false, "Backups are unavailable right now.", Describe(error));
                }
            });
        }

        private void HandleRestore(IDictionary<string, object> request, Action<IDictionary<string, object>> callback)
        {
            string requestId = S(request, "requestId");
            string actor = S(request, "actorSteamId") ?? S(request, "actor");
            string rank = S(request, "rank");
            string[] args = Args(request);
            Task.Run(delegate
            {
                try
                {
                    if (args.Length < 1 || !Vault.IsSafeId(args[0])) { Reply(callback, false, "Usage: !backup restore <archiveId> [here]", "usage"); return; }
                    if (requestId == null || requestId.Length != 32) { Reply(callback, false, "The restore could not be queued.", "request-id"); return; }
                    bool here = args.Length > 1 && string.Equals(args[1], "here", StringComparison.OrdinalIgnoreCase);
                    bool admin = Level(rank) >= 2;
                    // L2-16: staff (moderator and up) may restore any player's backup, for
                    // example a Fix archive, which players can no longer restore themselves.
                    bool staff = Level(rank) >= 1;
                    Dictionary<string, object> manifest = Vault.ReadJson(Vault.ManifestPath(_dir, args[0]));
                    if (manifest == null || !Vault.Bool(manifest, "verified")) { Reply(callback, false, "There is no verified backup called " + args[0] + ".", "archive-missing"); return; }
                    bool console = actor == null || actor == "console";
                    // L2-18 (L9-07 #6): a moderator's OWN backup follows the player rules (a Fix archive
                    // of theirs is staff-only too); "moderator" only for another player's backup.
                    bool own = !console && Vault.Str(manifest, "owner") == "steam:" + actor;
                    if (!staff && (console || Vault.Str(manifest, "owner") != "steam:" + actor)) { Reply(callback, false, "That backup is not one of your grids.", "not-your-grid"); return; }
                    string placement = admin && !here ? "original" : "near-player";
                    if (placement == "near-player" && console) { Reply(callback, false, "The console has no position; restore without \"here\".", "no-position"); return; }
                    var job = new ClaimedJob
                    {
                        JobId = "job-" + requestId.ToLowerInvariant(),
                        Kind = "restore",
                        RequestedBy = console ? "console" : "player:" + actor,
                        // limit: the Runner applies the player rules (one restore per backup,
                        // lineage copies, cooldown) unless an admin asked (L2-10). A moderator
                        // ("moderator") keeps those rules but may restore a Fix archive (L2-16).
                        Request = new Dictionary<string, object> { { "archiveId", args[0] }, { "placement", placement }, { "limit", admin ? "admin" : staff && !own ? "moderator" : "player" } },
                    };
                    if (placement == "near-player") job.Request["player"] = "steam:" + actor;
                    lock (_localGate) _local.Enqueue(new LocalJob { Job = job, Callback = callback, Mode = "restore", ArchiveId = args[0] });
                }
                catch (Exception error)
                {
                    Reply(callback, false, "The restore could not be queued.", Describe(error));
                }
            });
        }

        private void HandleArchive(IDictionary<string, object> request, Action<IDictionary<string, object>> callback)
        {
            string requestId = S(request, "requestId");
            string root = S(request, "rootEntityId");
            var expected = new HashSet<long>();
            object ids;
            if (request.TryGetValue("gridEntityIds", out ids) && ids is System.Collections.IEnumerable)
            {
                foreach (object id in (System.Collections.IEnumerable)ids) expected.Add(Convert.ToInt64(id, CultureInfo.InvariantCulture));
            }

            Action<bool, string, List<long>, string> answer = delegate (bool verified, string archive, List<long> members, string detail)
            {
                try
                {
                    callback(new Dictionary<string, object>
                    {
                        { "verified", verified }, { "archiveId", archive ?? string.Empty },
                        { "archivedEntityIds", (members ?? new List<long>()).ToArray() }, { "detail", detail ?? string.Empty },
                    });
                }
                catch (Exception)
                {
                }
            };
            if (requestId == null || requestId.Length != 32 || root == null || expected.Count == 0) { answer(false, null, null, "invalid-request"); return; }
            string archiveId = "a-" + requestId.ToLowerInvariant();
            // L7-02: the player panel's Fix ship archives first too. Only these reasons.
            string reason = S(request, "reason") == "panel-fix" ? "panel-fix" : "grids-delete";
            var job = new ClaimedJob
            {
                JobId = "job-" + requestId.ToLowerInvariant(),
                Kind = "capture",
                RequestedBy = "commands:" + (S(request, "actor") ?? "unknown"),
                Request = new Dictionary<string, object> { { "entityId", root }, { "linkType", S(request, "linkType") ?? "Physical" }, { "archiveId", archiveId }, { "reason", reason } },
            };
            var local = new LocalJob
            {
                Job = job,
                Mode = "archive",
                Expected = expected,
                ArchiveId = archiveId,
                Callback = delegate (IDictionary<string, object> result)
                {
                    var members = new List<long>();
                    object list;
                    if (result.TryGetValue("members", out list) && list is List<long>) members = (List<long>)list;
                    answer(result.ContainsKey("verified") && (bool)result["verified"], archiveId, members, S(result, "detail"));
                },
            };
            lock (_localGate) _local.Enqueue(local);
        }

        /// <summary>Local jobs (from command handlers) first, then Controller jobs.</summary>
        private ClaimedJob TakeLocalJob()
        {
            lock (_localGate)
            {
                if (_local.Count == 0) return null;
                _localRunning = _local.Dequeue();
                return _localRunning.Job;
            }
        }

        private void FinishLocal(bool succeeded, string outcome, List<Dictionary<string, object>> results)
        {
            LocalJob local = _localRunning;
            _localRunning = null;
            if (local == null || local.CallbackDone) return;
            local.CallbackDone = true;
            if (local.Mode == "archive")
            {
                var members = new List<long>();
                bool verified = false;
                Dictionary<string, object> manifest = Vault.ReadJson(Vault.ManifestPath(_dir, local.ArchiveId));
                if (manifest != null && Vault.Bool(manifest, "verified"))
                {
                    foreach (Dictionary<string, object> member in Vault.List(manifest, "members")) members.Add(Convert.ToInt64(Vault.Str(member, "sourceEntityId"), CultureInfo.InvariantCulture));
                    verified = new HashSet<long>(members).SetEquals(local.Expected);
                }

                local.Callback(new Dictionary<string, object>
                {
                    { "verified", verified }, { "members", members },
                    { "detail", verified ? "archived " + local.ArchiveId : (manifest == null ? outcome : "group-differs-from-request") },
                });
                return;
            }

            Dictionary<string, object> restore = RestoreGuard.RestoreResult(results);
            string code = RestoreGuard.RestoreCode(restore, outcome);
            string text = succeeded && code == "restored" && Vault.Str(restore, "placementMode") != "near-player"
                ? "Backup " + local.ArchiveId + " restored at its original position."
                : RestoreGuard.PlayerText(local.ArchiveId, code, restore);
            Reply(local.Callback, succeeded, text, code);
        }
    }
}
