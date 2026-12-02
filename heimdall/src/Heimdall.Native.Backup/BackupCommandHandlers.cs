using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using Heimdall.Native.Destination;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// The backup chat commands' handlers, owned by L2 and meant to be compiled
    /// into L5's Commands plugin from source (as the lanes share BridgeClient).
    /// L5's framework parses the chat line, asks the Controller to authorize the
    /// command (rank check and audit row) and, when allowed, calls one of these
    /// on its I/O thread with the same node credential. They return the private
    /// reply text and never touch the engine.
    ///
    ///   !backup list                  backup.list         (player)  your verified archives
    ///   !backup restore &lt;id&gt;          backup.restore      (player)  your own grid, near you
    ///   !backup restore &lt;id&gt; &lt;who&gt;    backup.restore.any  (admin)   any archive, near that player
    ///
    /// The Controller re-checks the audit row (allowed, same node, same command)
    /// and, for backup.restore, that the archive's owner is the actor, before it
    /// queues a near-player restore job. The Backup plugin then runs it and tells
    /// the player in chat how it went.
    /// </summary>
    public static class BackupCommandHandlers
    {
        public const string List = "backup.list";
        public const string Restore = "backup.restore";
        public const string RestoreAny = "backup.restore.any";

        public static readonly string[] Names = { List, Restore, RestoreAny };

        /// <summary>backup.list: the actor's newest verified archives (at most 20).</summary>
        public static string HandleList(BridgeClient client, string actorSteamId)
        {
            if (!IsSteamId(actorSteamId)) return "Backups are listed by Steam ID; this command came from the console.";
            BridgeResult result = client.Get("/v1/backup/node/players/" + actorSteamId + "/archives");
            if (result.Outcome != BridgeOutcome.Accepted || result.Json == null) return "Backups are unavailable right now (" + Code(result) + ").";
            object value;
            var archives = result.Json.TryGetValue("archives", out value) ? value as object[] : null;
            if (archives == null || archives.Length == 0) return "You have no backups.";
            var text = new StringBuilder("Your backups (newest first):");
            foreach (object item in archives)
            {
                var archive = item as Dictionary<string, object>;
                if (archive == null) continue;
                text.Append("\n  ").Append(Str(archive, "archiveId"));
                var names = archive.ContainsKey("names") ? archive["names"] as object[] : null;
                if (names != null && names.Length > 0) text.Append("  ").Append(Convert.ToString(names[0], CultureInfo.InvariantCulture));
                if (archive.ContainsKey("removed") && archive["removed"] is bool && (bool)archive["removed"]) text.Append("  (removed)");
            }

            text.Append("\nRestore one with !backup restore <id>.");
            return text.ToString();
        }

        /// <summary>
        /// backup.restore and backup.restore.any. commandRequestId is the
        /// authorize request id the Commands framework used (32 hex).
        /// </summary>
        public static string HandleRestore(BridgeClient client, string commandRequestId, string archiveId, string forSteamId)
        {
            var body = new Dictionary<string, object> { { "commandRequestId", commandRequestId }, { "archiveId", archiveId } };
            if (!string.IsNullOrEmpty(forSteamId)) body["forSteamId"] = forSteamId;
            BridgeResult result = client.Post("/v1/backup/node/player-restore", body);
            if (result.Outcome == BridgeOutcome.Accepted)
            {
                return "Restore of " + archiveId + " is queued; it will appear near " + (string.IsNullOrEmpty(forSteamId) ? "you" : "that player") + " shortly.";
            }

            switch (result.Field("error"))
            {
                case "not-your-grid": return "That backup is not one of your grids.";
                case "job-invalid": return "There is no verified backup called " + archiveId + ".";
                case "command-not-authorized": return "You may not restore that backup.";
                default: return "The restore could not be queued (" + Code(result) + ").";
            }
        }

        private static bool IsSteamId(string value)
        {
            ulong parsed;
            return !string.IsNullOrEmpty(value) && value.Length <= 20 && ulong.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out parsed) && parsed != 0;
        }

        private static string Code(BridgeResult result)
        {
            string code = result.Field("error");
            if (!string.IsNullOrEmpty(code)) return code;
            return result.Status == 0 ? "no-answer" : result.Status.ToString(CultureInfo.InvariantCulture);
        }

        private static string Str(Dictionary<string, object> data, string key)
        {
            object value;
            return data.TryGetValue(key, out value) && value != null ? Convert.ToString(value, CultureInfo.InvariantCulture) : string.Empty;
        }
    }
}
