using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Web.Script.Serialization;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// The rules that stop a player duplicating a grid with repeated restores
    /// (L5-07 HIGH, fixed in L2-10). No engine types here, so the rules are tested
    /// offline (verification/BackupRestoreGuardTests.cs); BackupRunner.Restore asks
    /// the engine only "does this entity exist?".
    ///
    /// 1. Lineage copies (every caller): every grid an earlier restore of this
    ///    archive spawned, and every piece one split into, is a copy, however it has
    ///    changed since. While one exists, the restore is refused with copy-exists.
    ///    (Before, a copy counted only with the exact archived structure, so
    ///    grinding one block off it let a second restore through.)
    /// 2. Player-limited restores (requestedBy "player:..." unless the request says
    ///    limit "admin"; fail closed):
    ///    - one journal per (player, archive): the request id derives from both, so
    ///      a repeat finds its own journal and answers already-restored, never spawns;
    ///    - one restore per archive: another request's journal that started or
    ///      spawned refuses it with player-restore-used (an admin can still restore);
    ///    - a cooldown per player across archives, kept in player-restores.json.
    /// </summary>
    internal static class RestoreGuard
    {
        public const string CooldownFile = "player-restores.json";
        public const string CooldownSchema = "heimdall.backup.player-restores/1";
        public const int DefaultCooldownSeconds = 600;
        public const int MaxCooldownSeconds = 86400;

        /// <summary>True when the restore must follow the player rules.</summary>
        public static bool IsPlayerLimited(string requestedBy, string limit)
        {
            return requestedBy != null && requestedBy.StartsWith("player:", StringComparison.Ordinal) && limit != "admin";
        }

        /// <summary>
        /// L2-16: a moderator's restore (CommandBridge sends limit "moderator"). It is
        /// still player-limited (one restore per archive, cooldown, departures), but it
        /// is staff, so the Fix-archive rule does not apply to it.
        /// </summary>
        public static bool IsStaff(string limit)
        {
            return limit == "moderator";
        }

        /// <summary>The steam id after "player:", or null when it is not one.</summary>
        public static string PlayerSteam(string requestedBy)
        {
            if (requestedBy == null || !requestedBy.StartsWith("player:", StringComparison.Ordinal)) return null;
            string steam = requestedBy.Substring(7);
            ulong parsed;
            return steam.Length > 0 && steam.Length <= 20 && ulong.TryParse(steam, NumberStyles.None, CultureInfo.InvariantCulture, out parsed) ? steam : null;
        }

        /// <summary>The one request id a player has for one archive: "p-" and 32 hex.</summary>
        public static string PlayerRequestId(string steam, string archiveId)
        {
            using (SHA256 sha = SHA256.Create())
            {
                byte[] hash = sha.ComputeHash(Encoding.UTF8.GetBytes("heimdall.backup.player-restore/1\n" + steam + "\n" + archiveId));
                var hex = new StringBuilder("p-", 34);
                for (int i = 0; i < 16; i++) hex.Append(hash[i].ToString("x2", CultureInfo.InvariantCulture));
                return hex.ToString();
            }
        }

        public sealed class Journal
        {
            public string RequestId;
            public string State;
            public List<long> Spawned = new List<long>();
            /// <summary>Pieces the spawned grids split into, persisted (survive a restart).</summary>
            public List<long> Split = new List<long>();
        }

        // ------------------------------------------------------------------
        // L2-13: descendants and departures
        //
        // A descendant is a live grid that came from an archive without a restore:
        // L7's Fix ship archives a ship, closes it and re-adds it under NEW entity ids.
        // The panel reports those ids (slot heimdall.backup.v1.lineage) and they are
        // kept as a journal in the archive's restores folder, state "descendant". The
        // lineage check then counts them like a restore's copy: while one (or a piece
        // it split into) exists, every restore of that archive is refused with
        // copy-exists, however the ship has changed. A descendant journal is not a use
        // of the archive (player-restore-used ignores it), so once the fixed ship is
        // really gone the owner can still recover it once.
        //
        // A departure is an archived original that left this server whole: a Heimdall
        // transfer (slot heimdall.backup.v1.departed, called by the source) or a
        // cluster migration that moved it to another server (written offline to
        // departed.json). Its new home is out of this server's sight, so a
        // player-limited restore of an archive with a departed member is refused
        // (original-departed); an admin may still restore it.
        // ------------------------------------------------------------------

        // L2-16 (L9-01 #6, #7, owner decision):
        // - A Fix archive (one with a descendant journal) is restored by staff only:
        //   a player's restore is refused with player-restore-fix-archive, so "fix,
        //   grind the fixed ship, restore, fix again" no longer pays out. Moderators
        //   and admins still restore it; copy-exists still applies to them.
        // - The owner's own removal is a departure with source removed-by-owner
        //   (hardened in L2-18, L9-07): an archived original that closes, by any cause
        //   and at any time, after the archive owner's side (that identity or their
        //   faction) ground at least a quarter of it off; or one absorbed by any merge.
        //   A player restore is then refused original-departed.
        //   Removal by enemies, NPCs, cleanup, a disconnect or a bug is not recorded,
        //   so those ships stay restorable: that is what player backups are for.
        public const string RemovedByOwner = "removed-by-owner";
        /// <summary>
        /// L2-22 (L9-07 #5, owner decision: staff-only): a grid ground away past the share by ANY
        /// player (the owner, a friend, an alt or an enemy). Players are refused player-removal;
        /// staff (moderator and up) and operators may restore. NPCs, the environment and unknown
        /// causes are never recorded, so those ships stay restorable by their owner.
        /// </summary>
        public const string PlayerRemoval = "player-removal";
        public const string FixReason = "panel-fix";

        /// <summary>
        /// A Fix ship archive: a descendant journal (L2-13), or (L2-18, L9-07 #7) a manifest
        /// whose captureReason is panel-fix, so a failed lineage write still fails closed.
        /// </summary>
        public static bool IsFixArchive(string root, string archiveId, List<Journal> journals)
        {
            if (journals != null && journals.Exists(delegate (Journal j) { return j.State == DescendantState; })) return true;
            Dictionary<string, object> manifest = Vault.IsSafeId(archiveId) ? Vault.ReadJson(Vault.ManifestPath(root, archiveId)) : null;
            return manifest != null && Vault.Str(manifest, "captureReason") == FixReason;
        }

        // ------------------------------------------------------------------
        // L2-18 (L9-07), refined in L2-19 (L9-07 re-check R1-R3): what OwnerRemoval keeps
        // on disk, so a restart forgets nothing.
        //
        // owner-grind.json  per archived original: how much of it (and of its split pieces)
        //                   the archive owner's side has ground away, in blocks; a block
        //                   ground part way counts its share (integrity lost / max), at most
        //                   1 per block (R2: grinding every block to just above zero).
        // Each manifest stores the tally at capture (ownerGroundAtCapture). When an
        // archived original closes after any owner grinding, departed.json records the
        // tally at close (kind grind, ownerGround). An archive is refused only when the
        // grinding SINCE IT WAS TAKEN reaches a quarter of its blocks (R1: a refit before
        // a newer archive does not count against it).
        // archived-pieces.json  split piece -> the archived original (L9-07 #8). Live pieces
        //                   block a restore only while they add up to a quarter of the
        //                   archive's blocks (R3: a scrap of debris does not).
        // ------------------------------------------------------------------
        public const string GrindFile = "owner-grind.json";
        public const string GrindSchema = "heimdall.backup.owner-grind/1";
        public const string PiecesFile = "archived-pieces.json";
        public const string PiecesSchema = "heimdall.backup.archived-pieces/1";
        public const string BaselineField = "ownerGroundAtCapture";
        // L2-20 (L9-07 N1): the same, in integrity (hit points), and each member's total.
        public const string BaselineHpField = "ownerGroundHpAtCapture";
        public const string MemberIntegrityField = "integrity";
        /// <summary>
        /// The share of an archive (its blocks, or its integrity) the owner's side must grind
        /// off after the archive was taken before a player restore is refused. Owner decision
        /// (L9-07 N3): 10% by default, a backup setting
        /// (HEIMDALL_BACKUP_OWNER_REMOVAL_PERCENT, 1 to 100), set once at plugin start.
        /// </summary>
        public const int DefaultOwnerSharePercent = 10;
        public static double OwnerShare = DefaultOwnerSharePercent / 100.0;
        /// <summary>Live split pieces block a restore (original-exists) from this share of the archive's blocks (L9's R3 suggestion).</summary>
        public const double PieceShare = 0.25;

        public const string SettingsFile = "backup-settings.json";

        /// <summary>
        /// The owner's setting: ownerRemovalPercent in backup-settings.json (the server's backup
        /// folder), else HEIMDALL_BACKUP_OWNER_REMOVAL_PERCENT, else 10. Returns the percent and where it came from.
        /// </summary>
        public static int OwnerSharePercent(string root, string environment, out string source)
        {
            Dictionary<string, object> file = null;
            try { file = Vault.ReadJson(Path.Combine(root, SettingsFile)); } catch (Exception) { }
            string fromFile = file == null ? null : Vault.Str(file, "ownerRemovalPercent");
            if (fromFile != null)
            {
                source = OwnerSharePercent(fromFile) == DefaultOwnerSharePercent && fromFile.Trim() != DefaultOwnerSharePercent.ToString(CultureInfo.InvariantCulture) ? "file-invalid" : "file";
                return OwnerSharePercent(fromFile);
            }

            source = string.IsNullOrEmpty(environment) ? "default" : "environment";
            return OwnerSharePercent(environment);
        }

        /// <summary>A whole number from 1 to 100; anything else is the default (10).</summary>
        public static int OwnerSharePercent(string value)
        {
            int percent;
            if (!int.TryParse((value ?? string.Empty).Trim(), NumberStyles.None, CultureInfo.InvariantCulture, out percent) || percent < 1 || percent > 100) return DefaultOwnerSharePercent;
            return percent;
        }

        /// <summary>Live pieces holding PieceShare of the archive's blocks still count as the original.</summary>
        public static bool PiecesHoldEnough(int livePieceBlocks, int archivedBlocks)
        {
            if (livePieceBlocks <= 0) return false;
            return livePieceBlocks >= Math.Max(1.0, Math.Ceiling(archivedBlocks * PieceShare - 1e-9));
        }
        public const int MaxPiecesPerOriginal = 2000;
        public const int MaxPieces = 20000;

        /// <summary>OwnerShare of the archived blocks (at least one) ground off.</summary>
        public static bool OwnerRemovedEnough(double groundBlocks, int archivedBlocks)
        {
            if (groundBlocks <= 0) return false;
            double need = Math.Max(1.0, Math.Ceiling(archivedBlocks * OwnerShare - 1e-9));
            return groundBlocks + 1e-6 >= need;
        }

        /// <summary>L2-20 (N1): OwnerShare of the archived integrity ground off (valuable blocks weigh more).</summary>
        public static bool OwnerRemovedEnoughHp(double groundHp, double archivedHp)
        {
            if (groundHp <= 0 || archivedHp <= 0) return false;
            return groundHp + 1e-6 >= archivedHp * OwnerShare;
        }

        public static Dictionary<long, double> ReadTally(string root)
        {
            return ReadMap(root, GrindFile, "grids");
        }

        private static Dictionary<long, double> ReadMap(string root, string fileName, string key)
        {
            var tally = new Dictionary<long, double>();
            Dictionary<string, object> file = null;
            try { file = Vault.ReadJson(Path.Combine(root, fileName)); } catch (Exception) { }
            var grids = file != null && file.ContainsKey(key) ? file[key] as Dictionary<string, object> : null;
            if (grids == null) return tally;
            foreach (KeyValuePair<string, object> pair in grids)
            {
                long id;
                double n;
                if (long.TryParse(pair.Key, NumberStyles.Integer, CultureInfo.InvariantCulture, out id)
                    && double.TryParse(Convert.ToString(pair.Value, CultureInfo.InvariantCulture), NumberStyles.Float, CultureInfo.InvariantCulture, out n) && n > 0)
                {
                    tally[id] = n;
                }
            }

            return tally;
        }

        public static void WriteTally(string root, Dictionary<long, double> tally)
        {
            WriteTally(root, tally, null);
        }

        /// <summary>Blocks per original ("grids") and, from L2-20, integrity per original ("integrity").</summary>
        public static void WriteTally(string root, Dictionary<long, double> tally, Dictionary<long, double> tallyHp)
        {
            var grids = new Dictionary<string, object>(StringComparer.Ordinal);
            foreach (KeyValuePair<long, double> pair in tally) if (pair.Value > 0) grids[pair.Key.ToString(CultureInfo.InvariantCulture)] = Math.Round(pair.Value, 4);
            var hp = new Dictionary<string, object>(StringComparer.Ordinal);
            if (tallyHp != null) foreach (KeyValuePair<long, double> pair in tallyHp) if (pair.Value > 0) hp[pair.Key.ToString(CultureInfo.InvariantCulture)] = Math.Round(pair.Value, 2);
            Vault.WriteAtomic(Path.Combine(root, GrindFile), new JavaScriptSerializer().Serialize(new Dictionary<string, object> { { "schema", GrindSchema }, { "grids", grids }, { "integrity", hp } }));
        }

        /// <summary>L2-20: integrity ground per original (the tally file's "integrity" map).</summary>
        public static Dictionary<long, double> ReadTallyHp(string root)
        {
            return ReadMap(root, GrindFile, "integrity");
        }

        /// <summary>Split piece id -> the archived original id it came from (unreadable = none).</summary>
        public static Dictionary<long, long> ReadPieces(string root)
        {
            var pieces = new Dictionary<long, long>();
            Dictionary<string, object> file = null;
            try { file = Vault.ReadJson(Path.Combine(root, PiecesFile)); } catch (Exception) { }
            var map = file != null && file.ContainsKey("pieces") ? file["pieces"] as Dictionary<string, object> : null;
            if (map == null) return pieces;
            foreach (KeyValuePair<string, object> pair in map)
            {
                long piece, original;
                if (long.TryParse(pair.Key, NumberStyles.Integer, CultureInfo.InvariantCulture, out piece)
                    && long.TryParse(Convert.ToString(pair.Value, CultureInfo.InvariantCulture), NumberStyles.Integer, CultureInfo.InvariantCulture, out original))
                {
                    pieces[piece] = original;
                }
            }

            return pieces;
        }

        public static void WritePieces(string root, Dictionary<long, long> pieces)
        {
            var map = new Dictionary<string, object>(StringComparer.Ordinal);
            foreach (KeyValuePair<long, long> pair in pieces) map[pair.Key.ToString(CultureInfo.InvariantCulture)] = pair.Value.ToString(CultureInfo.InvariantCulture);
            Vault.WriteAtomic(Path.Combine(root, PiecesFile), new JavaScriptSerializer { MaxJsonLength = int.MaxValue }.Serialize(new Dictionary<string, object> { { "schema", PiecesSchema }, { "pieces", map } }));
        }

        /// <summary>
        /// Add a split piece to the map (a piece of a piece maps to the same original).
        /// Returns the original, or 0 when the map is full (MaxPieces; the piece is not followed).
        /// </summary>
        public static long AddPiece(Dictionary<long, long> pieces, long piece, long from)
        {
            long original;
            if (!pieces.TryGetValue(from, out original)) original = from;
            if (piece == 0 || piece == original) return original;
            if (!pieces.ContainsKey(piece))
            {
                if (pieces.Count >= MaxPieces) return 0;
                // L2-20 (N2): one shredded ship cannot fill the whole server's map.
                int ofThis = 0;
                foreach (long value in pieces.Values) if (value == original && ++ofThis >= MaxPiecesPerOriginal) return 0;
            }

            pieces[piece] = original;
            return original;
        }

        /// <summary>The recorded pieces of these archived originals.</summary>
        public static List<long> PiecesOf(Dictionary<long, long> pieces, IEnumerable<long> sourceIds)
        {
            var originals = new HashSet<long>(sourceIds);
            var list = new List<long>();
            foreach (KeyValuePair<long, long> pair in pieces) if (originals.Contains(pair.Value)) list.Add(pair.Key);
            return list;
        }

        /// <summary>The tally at capture for one member (ownerGroundAtCapture; 0 when absent, as in older manifests).</summary>
        public static double Baseline(Dictionary<string, object> manifest, long entityId)
        {
            var map = manifest != null && manifest.ContainsKey(BaselineField) ? manifest[BaselineField] as Dictionary<string, object> : null;
            double value;
            if (map == null || !double.TryParse(Vault.Str(map, entityId.ToString(CultureInfo.InvariantCulture)) ?? "0", NumberStyles.Float, CultureInfo.InvariantCulture, out value)) return 0;
            return value;
        }

        /// <summary>L2-20: the integrity ground at capture for one member (0 when absent).</summary>
        public static double BaselineHp(Dictionary<string, object> manifest, long entityId)
        {
            var map = manifest != null && manifest.ContainsKey(BaselineHpField) ? manifest[BaselineHpField] as Dictionary<string, object> : null;
            double value;
            if (map == null || !double.TryParse(Vault.Str(map, entityId.ToString(CultureInfo.InvariantCulture)) ?? "0", NumberStyles.Float, CultureInfo.InvariantCulture, out value)) return 0;
            return value;
        }

        /// <summary>L2-20: one member's total MaxIntegrity at capture (0 when unknown, as in older manifests).</summary>
        public static double MemberIntegrity(Dictionary<string, object> manifest, long entityId)
        {
            if (manifest == null) return 0;
            string id = entityId.ToString(CultureInfo.InvariantCulture);
            foreach (Dictionary<string, object> member in Vault.List(manifest, "members"))
            {
                double hp;
                if (Vault.Str(member, "sourceEntityId") == id && double.TryParse(Vault.Str(member, MemberIntegrityField) ?? "0", NumberStyles.Float, CultureInfo.InvariantCulture, out hp)) return hp;
            }

            return 0;
        }

        /// <summary>One member's archived block count (0 when unknown).</summary>
        public static int MemberBlocks(Dictionary<string, object> manifest, long entityId)
        {
            if (manifest == null) return 0;
            string id = entityId.ToString(CultureInfo.InvariantCulture);
            foreach (Dictionary<string, object> member in Vault.List(manifest, "members"))
            {
                int blocks;
                if (Vault.Str(member, "sourceEntityId") == id && int.TryParse(Vault.Str(member, "blocks") ?? "0", NumberStyles.Integer, CultureInfo.InvariantCulture, out blocks)) return blocks;
            }

            return 0;
        }

        /// <summary>One departed.json entry.</summary>
        public sealed class Departure
        {
            public string Source;
            public string Kind;
            public double? OwnerGround;
            public double? OwnerGroundHp;
        }

        public const string DescendantState = "descendant";
        public const string DepartedFile = "departed.json";
        public const string DepartedSchema = "heimdall.backup.departed/1";
        public const int MaxLineageIds = 1024;

        /// <summary>The journal id of one lineage report: "d-" and 32 hex of the archive and the sorted ids.</summary>
        public static string DescendantRequestId(string archiveId, IEnumerable<long> ids)
        {
            var sorted = new List<long>(ids);
            sorted.Sort();
            var text = new StringBuilder("heimdall.backup.descendant/1\n").Append(archiveId);
            foreach (long id in sorted) text.Append('\n').Append(id.ToString(CultureInfo.InvariantCulture));
            using (SHA256 sha = SHA256.Create())
            {
                byte[] hash = sha.ComputeHash(Encoding.UTF8.GetBytes(text.ToString()));
                var hex = new StringBuilder("d-", 34);
                for (int i = 0; i < 16; i++) hex.Append(hash[i].ToString("x2", CultureInfo.InvariantCulture));
                return hex.ToString();
            }
        }

        /// <summary>
        /// Record live grids as descendants of an archive. Returns the journal's request
        /// id, or null with <paramref name="refused"/> set (unknown archive, no ids, too
        /// many ids). The same report twice writes the same journal (idempotent).
        /// </summary>
        public static string RecordDescendants(string root, string archiveId, IEnumerable<long> entityIds, string source, long nowMs, out string refused)
        {
            refused = null;
            if (!Vault.IsSafeId(archiveId) || !File.Exists(Vault.ManifestPath(root, archiveId))) { refused = "archive-missing"; return null; }
            var ids = new List<long>();
            if (entityIds != null) foreach (long id in entityIds) if (id != 0 && !ids.Contains(id)) ids.Add(id);
            if (ids.Count == 0) { refused = "no-entity-ids"; return null; }
            if (ids.Count > MaxLineageIds) { refused = "too-many-entity-ids"; return null; }
            string requestId = DescendantRequestId(archiveId, ids);
            string path = Vault.JournalPath(root, archiveId, requestId);
            Dictionary<string, object> journal = Vault.ReadJson(path);
            if (journal != null && Vault.Str(journal, "state") == DescendantState) return requestId;
            Vault.WriteAtomic(path, new JavaScriptSerializer().Serialize(new Dictionary<string, object>
            {
                { "schema", Vault.JournalSchema }, { "requestId", requestId }, { "archiveId", archiveId }, { "state", DescendantState }, { "mode", DescendantState },
                { "source", source ?? "other" }, { "spawnedEntityIds", Ids(ids) }, { "recordedUnixMs", nowMs.ToString(CultureInfo.InvariantCulture) },
            }));
            return requestId;
        }

        /// <summary>Entity ids recorded as departed from this server (departed.json; unreadable = none).</summary>
        public static HashSet<long> ReadDeparted(string root)
        {
            return new HashSet<long>(ReadDepartedSources(root).Keys);
        }

        /// <summary>Departed entity ids and each one's source (transfer, migration, removed-by-owner).</summary>
        public static Dictionary<long, string> ReadDepartedSources(string root)
        {
            var set = new Dictionary<long, string>();
            foreach (KeyValuePair<long, Departure> pair in ReadDepartures(root)) set[pair.Key] = pair.Value.Source;
            return set;
        }

        /// <summary>Every departed.json entry (unreadable = none; an entry without a source is a transfer).</summary>
        public static Dictionary<long, Departure> ReadDepartures(string root)
        {
            var set = new Dictionary<long, Departure>();
            Dictionary<string, object> file = null;
            try
            {
                file = Vault.ReadJson(Path.Combine(root, DepartedFile));
            }
            catch (Exception)
            {
            }

            var grids = file != null && file.ContainsKey("grids") ? file["grids"] as Dictionary<string, object> : null;
            if (grids == null) return set;
            foreach (KeyValuePair<string, object> pair in grids)
            {
                long id;
                if (!long.TryParse(pair.Key, NumberStyles.Integer, CultureInfo.InvariantCulture, out id)) continue;
                var entry = pair.Value as Dictionary<string, object>;
                var departure = new Departure { Source = (entry == null ? null : Vault.Str(entry, "source")) ?? "transfer", Kind = entry == null ? null : Vault.Str(entry, "kind") };
                double ground;
                if (entry != null && double.TryParse(Vault.Str(entry, "ownerGround") ?? string.Empty, NumberStyles.Float, CultureInfo.InvariantCulture, out ground)) departure.OwnerGround = ground;
                double groundHp;
                if (entry != null && double.TryParse(Vault.Str(entry, "ownerGroundHp") ?? string.Empty, NumberStyles.Float, CultureInfo.InvariantCulture, out groundHp)) departure.OwnerGroundHp = groundHp;
                set[id] = departure;
            }

            return set;
        }

        /// <summary>Add entity ids to departed.json (kept; a later departure of the same id overwrites its entry).</summary>
        public static int RecordDeparted(string root, IEnumerable<long> entityIds, string to, string source, long nowMs)
        {
            string path = Path.Combine(root, DepartedFile);
            Dictionary<string, object> file = null;
            try
            {
                file = Vault.ReadJson(path);
            }
            catch (Exception)
            {
                // Unreadable: start a fresh file rather than lose this departure.
            }

            var grids = new Dictionary<string, object>(StringComparer.Ordinal);
            if (file != null && file.ContainsKey("grids") && file["grids"] is Dictionary<string, object>)
            {
                foreach (KeyValuePair<string, object> pair in (Dictionary<string, object>)file["grids"]) grids[pair.Key] = pair.Value;
            }

            int added = 0;
            if (entityIds != null)
            {
                foreach (long id in entityIds)
                {
                    if (id == 0) continue;
                    grids[id.ToString(CultureInfo.InvariantCulture)] = new Dictionary<string, object>
                    {
                        { "to", to ?? string.Empty }, { "source", source ?? "transfer" }, { "unixMs", nowMs.ToString(CultureInfo.InvariantCulture) },
                    };
                    added++;
                }
            }

            if (added > 0) Vault.WriteAtomic(path, new JavaScriptSerializer { MaxJsonLength = int.MaxValue }.Serialize(new Dictionary<string, object> { { "schema", DepartedSchema }, { "grids", grids } }));
            return added;
        }

        /// <summary>
        /// L2-19: record the owner's removal of archived grids: kind "grind" with the tally
        /// at close (each archive is judged against its own baseline), or "merge" (always counts).
        /// </summary>
        public static int RecordOwnerRemoval(string root, IDictionary<long, double> groundById, string kind, long nowMs)
        {
            return RecordOwnerRemoval(root, groundById, null, kind, nowMs);
        }

        /// <summary>L2-20: with the integrity ground at close too (ownerGroundHp).</summary>
        public static int RecordOwnerRemoval(string root, IDictionary<long, double> groundById, IDictionary<long, double> groundHpById, string kind, long nowMs)
        {
            // L2-22: grinding is recorded as player-removal (any player); a merge stays removed-by-owner.
            return RecordRemoval(root, groundById, groundHpById, kind, kind == "merge" ? RemovedByOwner : PlayerRemoval, nowMs);
        }

        /// <summary>Record removals with an explicit source (removed-by-owner or player-removal).</summary>
        public static int RecordRemoval(string root, IDictionary<long, double> groundById, IDictionary<long, double> groundHpById, string kind, string source, long nowMs)
        {
            string path = Path.Combine(root, DepartedFile);
            Dictionary<string, object> file = null;
            try { file = Vault.ReadJson(path); } catch (Exception) { }
            var grids = new Dictionary<string, object>(StringComparer.Ordinal);
            if (file != null && file.ContainsKey("grids") && file["grids"] is Dictionary<string, object>)
            {
                foreach (KeyValuePair<string, object> pair in (Dictionary<string, object>)file["grids"]) grids[pair.Key] = pair.Value;
            }

            int added = 0;
            foreach (KeyValuePair<long, double> pair in groundById)
            {
                if (pair.Key == 0) continue;
                var entry = new Dictionary<string, object>
                {
                    { "to", string.Empty }, { "source", source ?? RemovedByOwner }, { "kind", kind ?? "grind" }, { "unixMs", nowMs.ToString(CultureInfo.InvariantCulture) },
                };
                if (kind != "merge") entry["ownerGround"] = Math.Round(pair.Value, 4);
                double hp;
                if (kind != "merge" && groundHpById != null && groundHpById.TryGetValue(pair.Key, out hp)) entry["ownerGroundHp"] = Math.Round(hp, 2);
                grids[pair.Key.ToString(CultureInfo.InvariantCulture)] = entry;
                added++;
            }

            if (added > 0) Vault.WriteAtomic(path, new JavaScriptSerializer { MaxJsonLength = int.MaxValue }.Serialize(new Dictionary<string, object> { { "schema", DepartedSchema }, { "grids", grids } }));
            return added;
        }

        /// <summary>
        /// Does this departure count against this archive? A transfer, a migration, a merge or
        /// an owner removal recorded before L2-19 (no ownerGround) always does. A grind counts
        /// only when the grinding since the archive was taken reaches a quarter of its blocks.
        /// </summary>
        public static bool CountsAgainst(Departure departure, Dictionary<string, object> manifest, long entityId)
        {
            if (departure == null) return false;
            if ((departure.Source != RemovedByOwner && departure.Source != PlayerRemoval) || departure.Kind != "grind" || !departure.OwnerGround.HasValue) return true;
            if (OwnerRemovedEnough(departure.OwnerGround.Value - Baseline(manifest, entityId), MemberBlocks(manifest, entityId))) return true;
            // L2-20 (N1): or by what the blocks were worth: OwnerShare of the archived integrity
            // (the reactor and thrusters are few blocks but most of the ship).
            return departure.OwnerGroundHp.HasValue
                && OwnerRemovedEnoughHp(departure.OwnerGroundHp.Value - BaselineHp(manifest, entityId), MemberIntegrity(manifest, entityId));
        }

        /// <summary>Every restore journal of an archive (unreadable ones are skipped).</summary>
        public static List<Journal> ReadJournals(string root, string archiveId)
        {
            var list = new List<Journal>();
            string dir = Path.Combine(Vault.ArchiveDir(root, archiveId), "restores");
            if (!Directory.Exists(dir)) return list;
            foreach (string file in Directory.GetFiles(dir, "*.json"))
            {
                Dictionary<string, object> json = Vault.ReadJson(file);
                if (json == null) continue;
                list.Add(new Journal
                {
                    RequestId = Vault.Str(json, "requestId") ?? Path.GetFileNameWithoutExtension(file),
                    State = Vault.Str(json, "state"),
                    Spawned = Vault.Longs(json, "spawnedEntityIds"),
                    Split = Vault.Longs(json, "splitEntityIds"),
                });
            }

            return list;
        }

        /// <summary>
        /// Entity ids of copies still in the world from restores other than this one
        /// (a removed restore no longer counts). splitPieces gives the pieces a
        /// request's grids split into, when known.
        /// </summary>
        public static List<long> LiveCopies(IEnumerable<Journal> journals, string ownRequestId, Func<long, bool> exists, Func<string, IEnumerable<long>> splitPieces)
        {
            var live = new List<long>();
            var seen = new HashSet<long>();
            foreach (Journal journal in journals)
            {
                if (journal.RequestId == ownRequestId || journal.State == "removed") continue;
                var ids = new List<long>(journal.Spawned);
                ids.AddRange(journal.Split);
                if (splitPieces != null)
                {
                    IEnumerable<long> pieces = splitPieces(journal.RequestId);
                    if (pieces != null) ids.AddRange(pieces);
                }

                foreach (long id in ids)
                {
                    if (seen.Add(id) && exists(id)) live.Add(id);
                }
            }

            return live;
        }

        /// <summary>Another request that started or spawned a restore of this archive, or null.</summary>
        public static Journal UsedBy(IEnumerable<Journal> journals, string ownRequestId)
        {
            foreach (Journal journal in journals)
            {
                if (journal.RequestId == ownRequestId) continue;
                if (journal.State == "started" || journal.State == "spawned" || journal.State == "verified" || journal.State == "spawned-mismatch") return journal;
            }

            return null;
        }

        /// <summary>What preflight decided. Outcome null means go on to the engine checks.</summary>
        public sealed class Decision
        {
            public string RequestId;
            public bool Limited;
            public string Steam;
            /// <summary>null (go on), "already-restored" (done, no spawn) or "refused".</summary>
            public string Outcome;
            public string Reason;
            public string Detail;
            public readonly Dictionary<string, object> Fields = new Dictionary<string, object>();
        }

        /// <summary>
        /// The guard's part of restore preflight, in order: the player request id, a
        /// player's repeat (already-restored), lineage copies (every caller), one
        /// restore per archive and the cooldown (players). BackupRunner.Restore calls
        /// this before its own journal, original-exists and placement checks.
        /// </summary>
        public static Decision Preflight(string root, string archiveId, string requestId, string requestedBy, string limit,
            Func<long, bool> exists, Func<string, IEnumerable<long>> splitPieces, long nowMs, int cooldownSeconds)
        {
            return Preflight(root, archiveId, requestId, requestedBy, limit, exists, splitPieces, nowMs, cooldownSeconds, null);
        }

        /// <param name="sourceIds">The archive's original entity ids (for the departure rule), or null.</param>
        public static Decision Preflight(string root, string archiveId, string requestId, string requestedBy, string limit,
            Func<long, bool> exists, Func<string, IEnumerable<long>> splitPieces, long nowMs, int cooldownSeconds, IEnumerable<long> sourceIds)
        {
            var d = new Decision { RequestId = requestId, Limited = IsPlayerLimited(requestedBy, limit) };
            if (d.Limited)
            {
                d.Fields["playerLimited"] = true;
                d.Steam = PlayerSteam(requestedBy);
                if (d.Steam == null || !Vault.IsSafeId(archiveId)) return Refused(d, "request-invalid", "a player restore needs a steam id and an archive id");
                d.Fields["commandRequestId"] = requestId;
                d.RequestId = PlayerRequestId(d.Steam, archiveId);
            }

            List<Journal> journals = ReadJournals(root, archiveId);
            if (d.Limited && !IsStaff(limit) && IsFixArchive(root, archiveId, journals))
            {
                // L2-16: a Fix archive is restored by staff only (checked before the
                // other rules, so the player is told the real reason).
                d.Fields["fixArchive"] = true;
                return Refused(d, "player-restore-fix-archive", "ships fixed with Fix ship can only be restored by staff");
            }

            if (d.Limited)
            {
                Journal own = journals.Find(delegate (Journal j) { return j.RequestId == d.RequestId; });
                if (own != null && own.Spawned.Count > 0)
                {
                    // A player's repeat never spawns, whatever happened to the copy since
                    // (changed, ground away or lost): one restore per backup.
                    int present = 0;
                    foreach (long id in own.Spawned) if (exists(id)) present++;
                    d.Fields["existingEntityIds"] = Ids(own.Spawned);
                    d.Fields["copyGridsPresent"] = present;
                    d.Outcome = "already-restored";
                    return d;
                }
            }

            List<long> lineage = LiveCopies(journals, d.RequestId, exists, splitPieces);
            if (lineage.Count > 0)
            {
                d.Fields["copyEntityIds"] = Ids(lineage);
                return Refused(d, "copy-exists", "a grid restored from this archive is still in the world");
            }

            if (sourceIds != null)
            {
                Dictionary<long, Departure> departed = ReadDepartures(root);
                var gone = new List<long>();
                var playerRemoved = new List<long>();
                string source = null;
                if (departed.Count > 0)
                {
                    Dictionary<string, object> manifest = Vault.IsSafeId(archiveId) ? Vault.ReadJson(Vault.ManifestPath(root, archiveId)) : null;
                    foreach (long id in sourceIds)
                    {
                        Departure departure;
                        if (!departed.TryGetValue(id, out departure) || gone.Contains(id)) continue;
                        // L2-19 (R1): only grinding since this archive was taken, and at least a quarter of it.
                        if (!CountsAgainst(departure, manifest, id))
                        {
                            d.Fields["ownerRemovalBelowShare"] = true;
                            continue;
                        }

                        string from = departure.Source;
                        if (from == PlayerRemoval)
                        {
                            // L2-22: taken apart by a player: staff-only, decided below.
                            if (!playerRemoved.Contains(id)) playerRemoved.Add(id);
                            continue;
                        }

                        gone.Add(id);
                        // The owner's own removal wins: it decides what the player is told.
                        if (source == null || from == RemovedByOwner) source = from;
                    }
                }

                if (playerRemoved.Count > 0)
                {
                    d.Fields["playerRemovedEntityIds"] = Ids(playerRemoved);
                    if (d.Limited && !IsStaff(limit))
                    {
                        return Refused(d, PlayerRemoval, "the archived original was taken apart by a player; only staff can restore it");
                    }
                }

                if (gone.Count > 0)
                {
                    d.Fields["departedEntityIds"] = Ids(gone);
                    d.Fields["departedSource"] = source;
                    if (d.Limited)
                    {
                        return Refused(d, "original-departed", source == RemovedByOwner
                            ? "the archived original was taken apart or merged by its owner; only an admin can restore it"
                            : "the archived original left this server (a transfer or a migration); only an admin can restore it");
                    }
                }
            }

            if (d.Limited)
            {
                Journal used = UsedBy(journals, d.RequestId);
                if (used != null)
                {
                    d.Fields["usedByRequest"] = used.RequestId;
                    d.Fields["usedState"] = used.State;
                    return Refused(d, "player-restore-used", "this archive was already restored once; only an admin can restore it again");
                }

                long wait = CooldownRemainingMs(root, d.Steam, nowMs, cooldownSeconds);
                d.Fields["cooldownSeconds"] = cooldownSeconds;
                if (wait > 0)
                {
                    d.Fields["cooldownRemainingMs"] = wait;
                    return Refused(d, "player-cooldown", "this player restored a backup less than the cooldown ago");
                }
            }

            return d;
        }

        private static Decision Refused(Decision d, string reason, string detail)
        {
            d.Outcome = "refused";
            d.Reason = reason;
            d.Detail = detail;
            return d;
        }

        private static List<object> Ids(IEnumerable<long> ids)
        {
            var list = new List<object>();
            foreach (long id in ids) list.Add(id.ToString(CultureInfo.InvariantCulture));
            return list;
        }

        /// <summary>HEIMDALL_BACKUP_PLAYER_COOLDOWN_SECONDS (0 to 86400), default 600.</summary>
        public static int CooldownSeconds(string value)
        {
            int seconds;
            if (!int.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out seconds)) return DefaultCooldownSeconds;
            return Math.Min(seconds, MaxCooldownSeconds);
        }

        /// <summary>
        /// Milliseconds the player still has to wait, 0 when they may restore. The file
        /// maps steam id to the last time a restore of theirs started.
        /// </summary>
        public static long CooldownRemainingMs(string root, string steam, long nowMs, int cooldownSeconds)
        {
            if (cooldownSeconds <= 0) return 0;
            Dictionary<string, object> file = Vault.ReadJson(Path.Combine(root, CooldownFile));
            Dictionary<string, object> players = file == null ? null : file.ContainsKey("players") ? file["players"] as Dictionary<string, object> : null;
            long last;
            if (players == null || !long.TryParse(Vault.Str(players, steam), NumberStyles.Integer, CultureInfo.InvariantCulture, out last)) return 0;
            long remaining = last + cooldownSeconds * 1000L - nowMs;
            // A clock that went backwards never extends the wait past one full cooldown.
            return Math.Max(0, Math.Min(remaining, cooldownSeconds * 1000L));
        }

        /// <summary>Record that a restore for this player started now.</summary>
        public static void RecordRestore(string root, string steam, long nowMs)
        {
            string path = Path.Combine(root, CooldownFile);
            Dictionary<string, object> file = Vault.ReadJson(path);
            var players = new Dictionary<string, object>(StringComparer.Ordinal);
            if (file != null && file.ContainsKey("players") && file["players"] is Dictionary<string, object>)
            {
                foreach (KeyValuePair<string, object> pair in (Dictionary<string, object>)file["players"]) players[pair.Key] = pair.Value;
            }

            players[steam] = nowMs.ToString(CultureInfo.InvariantCulture);
            Vault.WriteAtomic(path, new JavaScriptSerializer().Serialize(new Dictionary<string, object> { { "schema", CooldownSchema }, { "players", players } }));
        }

        /// <summary>The restore op's result among a job's results, or null.</summary>
        public static Dictionary<string, object> RestoreResult(List<Dictionary<string, object>> results)
        {
            if (results == null) return null;
            foreach (Dictionary<string, object> result in results) if (Vault.Str(result, "op") == "restore") return result;
            return null;
        }

        /// <summary>The restore's own code: its refusal reason, else its outcome.</summary>
        public static string RestoreCode(Dictionary<string, object> restore, string fallback)
        {
            if (restore == null) return fallback;
            string outcome = Vault.Str(restore, "outcome");
            return outcome == "refused" ? (Vault.Str(restore, "reason") ?? outcome) : (outcome ?? fallback);
        }

        /// <summary>L2-16: the plain sentences a player is told (the panel's Backups page shows them too).</summary>
        public const string FixArchiveText = "Ships fixed with Fix ship can only be restored by staff.";
        public const string RemovedByOwnerText = "This ship was taken apart or merged by its owner, so it can't be restored.";
        public const string PlayerRemovalText = "This ship was taken apart by a player, so only staff can restore it.";

        /// <summary>
        /// L2-16: is <paramref name="actor"/> on the owner's side of a grid? The same
        /// identity as one of <paramref name="owners"/>, or in the same faction as one.
        /// Identity 0 (nobody, unknown) is never on anyone's side.
        /// </summary>
        public static bool OwnerSide(long actor, IEnumerable<long> owners, Func<long, long> factionOf)
        {
            if (actor == 0 || owners == null) return false;
            long actorFaction = factionOf == null ? 0 : factionOf(actor);
            foreach (long owner in owners)
            {
                if (owner == 0) continue;
                if (owner == actor) return true;
                if (actorFaction != 0 && factionOf(owner) == actorFaction) return true;
            }

            return false;
        }

        /// <summary>
        /// L2-23 (L9-09 #1): every identity behind a grind, all of which are asked "is this a player?".
        /// A grinder set to Nobody on an NPC grid resolved to the NPC (the grid's big owner) before,
        /// and its builder, the player, was never asked. Now: the block's owner, the block's builder,
        /// every big owner of the grinder's grid, and the tool's or character's identity. Zeros and
        /// repeats are dropped.
        /// </summary>
        public static List<long> AttackerCandidates(long blockOwner, long builtBy, IEnumerable<long> gridOwners, long direct)
        {
            var list = new List<long>(4);
            Action<long> add = delegate (long id) { if (id != 0 && !list.Contains(id)) list.Add(id); };
            add(blockOwner);
            add(builtBy);
            if (gridOwners != null) foreach (long owner in gridOwners) add(owner);
            add(direct);
            return list;
        }

        /// <summary>L2-23: a grind counts when any identity behind it is a real player.</summary>
        public static bool AnyPlayer(IEnumerable<long> identities, Func<long, bool> isPlayer)
        {
            if (identities == null || isPlayer == null) return false;
            foreach (long id in identities) if (id != 0 && isPlayer(id)) return true;
            return false;
        }

        /// <summary>
        /// L2-24 with L9-10 #1 and #2: whose grid this is, for cleanup and scheduled capture.
        ///   "player"  - a big owner has a Steam account, or any block was built by a player
        ///               (owned grids too: merging an NPC grid into a player's ship must not
        ///               make it an NPC's, L9-10 #2);
        ///   "npc"     - owned, and EVERY big owner is a Keen NPC identity (IdentityIsNpc);
        ///   "unowned" - no owner and no player builder;
        ///   "unknown" - anything else, e.g. an owner whose identity Keen removed (no Steam
        ///               mapping, not an NPC: L9-10 #1), or any error. The Controller archives it.
        /// source is "engine.BigOwners" or "engine.BuiltBy".
        /// </summary>
        public static string OwnerKind(IList<long> bigOwners, Func<long, bool> isPlayer, Func<long, bool> isNpc, Func<bool> builtByPlayer, out string source)
        {
            source = "engine.BigOwners";
            try
            {
                bool owned = bigOwners != null && bigOwners.Count > 0;
                if (owned) foreach (long id in bigOwners) if (id != 0 && isPlayer(id)) return "player";
                if (builtByPlayer())
                {
                    source = "engine.BuiltBy";
                    return "player";
                }

                if (!owned) return "unowned";
                foreach (long id in bigOwners) if (id == 0 || !isNpc(id)) return "unknown";
                return "npc";
            }
            catch (Exception)
            {
                return "unknown";
            }
        }

        /// <summary>
        /// L2-24b (L9-10 #3, coordinator's decision): only the station's own grids are protected,
        /// not ships docked to it by connector or landing gear. A cleanup group (grid ids) that
        /// contains an economy station is split into its mechanical parts (rotors, pistons, hinges
        /// keep a part together); each part becomes its own subject. The station's part is held;
        /// a docked ship is judged on its own. A group without a station is returned whole.
        /// mechanicalOf(id) gives the ids of that grid's mechanical group.
        /// </summary>
        public static List<List<long>> SplitAtStations(IList<long> group, Func<long, IList<long>> mechanicalOf, ICollection<long> stations)
        {
            var whole = new List<List<long>> { new List<long>(group) };
            bool hasStation = false;
            foreach (long id in group) if (stations != null && stations.Contains(id)) hasStation = true;
            if (!hasStation) return whole;
            var inGroup = new HashSet<long>(group);
            var seen = new HashSet<long>();
            var parts = new List<List<long>>();
            foreach (long id in group)
            {
                if (seen.Contains(id)) continue;
                var part = new List<long>();
                IList<long> mechanical = mechanicalOf(id);
                if (mechanical == null || !mechanical.Contains(id)) part.Add(id);
                if (mechanical != null) foreach (long other in mechanical) if (inGroup.Contains(other) && !part.Contains(other)) part.Add(other);
                foreach (long other in part) seen.Add(other);
                parts.Add(part);
            }

            return parts;
        }

        /// <summary>What a player is told for a restore outcome.</summary>
        public static string PlayerText(string archiveId, string outcome, Dictionary<string, object> result)
        {
            switch (outcome)
            {
                case "restored":
                case "restored-mismatch":
                    return "Backup " + archiveId + " restored near you.";
                case "already-restored":
                    return "Backup " + archiveId + " was already restored for you. Each backup can be restored once.";
                case "copy-exists":
                    return "Backup " + archiveId + " was not restored: a copy of that grid is still in the world.";
                case "original-exists":
                    return "Backup " + archiveId + " was not restored: the original grid is still in the world.";
                case "original-departed":
                    if (result != null && Vault.Str(result, "departedSource") == RemovedByOwner)
                    {
                        return "Backup " + archiveId + " was not restored. " + RemovedByOwnerText;
                    }

                    return "Backup " + archiveId + " was not restored: that grid moved to another server. Ask an admin if it was lost.";
                case "player-removal":
                    return "Backup " + archiveId + " was not restored. " + PlayerRemovalText;
                case "player-restore-fix-archive":
                    return "Backup " + archiveId + " was not restored. " + FixArchiveText;
                case "player-restore-used":
                    return "Backup " + archiveId + " was not restored: it has already been restored once. Ask an admin if you need it again.";
                case "player-cooldown":
                    long ms = 0;
                    if (result != null) long.TryParse(Vault.Str(result, "cooldownRemainingMs"), NumberStyles.Integer, CultureInfo.InvariantCulture, out ms);
                    long minutes = Math.Max(1, (ms + 59999) / 60000);
                    return "Backup " + archiveId + " was not restored: you can restore again in " + minutes.ToString(CultureInfo.InvariantCulture) + (minutes == 1 ? " minute." : " minutes.");
                default:
                    return "Backup " + archiveId + " was not restored (" + outcome + ").";
            }
        }
    }
}
