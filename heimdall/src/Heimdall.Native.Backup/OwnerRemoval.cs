using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Character;
using Sandbox.Game.Entities.Cube;
using Sandbox.Game.Weapons;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.Entity;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRageMath;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-16, hardened in L2-18 (L9-07): the owner's own removal of an archived original
    /// is a departure with source removed-by-owner, so a player restore of that archive is
    /// refused (original-departed, RestoreGuard).
    ///
    ///   grind  what the owner's side grinds off an archived original (or a piece it split
    ///          into) is counted per original, on disk (owner-grind.json), in blocks: each
    ///          hit adds the share of the block's integrity it took, at most 1 per block
    ///          (L2-19 R2). When the grid closes, by ANY cause and at any time later (a shot
    ///          at the last block, cleanup, after a restart), departed.json records the
    ///          tally at close; each archive is refused only when the grinding since it was
    ///          taken (its ownerGroundAtCapture baseline) reaches a quarter of its blocks
    ///          (L9-07 #1; L2-19 R1).
    ///          The owner's side comes from the ARCHIVE's owner only (their identity and
    ///          their faction), never the grid's live owners, which anyone can weld onto
    ///          (L9-07 #4). The grinder is its block's owner, else its grid's big owner,
    ///          else its builder (BuiltBy, L9-07 #3); a grind by no one counts too (NPCs do
    ///          not grind).
    ///   merge  any merge that absorbs an archived original (or a piece of one) records it,
    ///          whoever owns the surviving grid: a merge destroys nothing, so the blocks
    ///          live on in the survivor (L9-07 #2).
    ///   split  pieces an archived original splits into are followed (in memory, flushed to
    ///          archived-pieces.json with the tally, at most 20,000, a piece dropped when it
    ///          closes): they count as the original for grinding and merging, and for
    ///          original-exists once they hold a quarter of the archive's blocks (L9-07 #8;
    ///          L2-19 R3).
    /// Enemy fire, NPCs, cleanup, a disconnect, a bug, an admin delete and Fix ship close
    /// a grid without an owner-side tally: that ship stays restorable.
    ///
    /// Engine handlers never throw; a failure is logged and the removal stays restorable.
    /// </summary>
    internal static class OwnerRemoval
    {
        internal const string HarmonyId = "heimdall.native.backup.owner-removal";
        private const long MergeWindowMs = 2000;
        private const int DamagePriority = 1000;

        private sealed class Archived
        {
            public readonly List<string> Owners = new List<string>(1);
            public int Blocks;
        }

        private static readonly object Gate = new object();
        // Archived original entity id -> its archives' owners and its archived block count.
        private static Dictionary<long, Archived> _archived = new Dictionary<long, Archived>();
        // Split piece -> the archived original (archived-pieces.json).
        private static Dictionary<long, long> _pieces = new Dictionary<long, long>();
        // Archived original -> blocks the owner's side ground off it (owner-grind.json).
        private static Dictionary<long, double> _tally = new Dictionary<long, double>();
        // L2-20 (N1): the same in integrity (hit points), so valuable blocks weigh more.
        private static Dictionary<long, double> _tallyHp = new Dictionary<long, double>();
        // Per grid, per block position: the share of that block already counted (at most 1).
        private static readonly Dictionary<long, Dictionary<Vector3I, double>> _counted = new Dictionary<long, Dictionary<Vector3I, double>>();
        // Before-damage integrity of the block being ground (grinding runs on the game thread).
        private static IMySlimBlock _beforeBlock;
        private static float _beforeIntegrity;
        // Grids a merge is absorbing right now -> when (the close follows in the same frame).
        private static readonly Dictionary<long, long> _merging = new Dictionary<long, long>();
        private static readonly HashSet<long> _watched = new HashSet<long>();
        private static string _root;
        private static Action<string, string[]> _log;
        private static string _state = "off";
        private static int _recorded, _kept, _grindHits, _ownerBlocks, _merges, _splits, _errors;
        private static bool _indexed, _dirty, _piecesDirty;
        private static Timer _flush;

        internal static Dictionary<string, object> Status()
        {
            lock (Gate)
            {
                var tally = new Dictionary<string, object>();
                foreach (KeyValuePair<long, double> pair in _tally) tally[pair.Key.ToString(CultureInfo.InvariantCulture)] = Math.Round(pair.Value, 3);
                var tallyHp = new Dictionary<string, object>();
                foreach (KeyValuePair<long, double> pair in _tallyHp) tallyHp[pair.Key.ToString(CultureInfo.InvariantCulture)] = Math.Round(pair.Value, 1);
                return new Dictionary<string, object>
                {
                    { "state", _state }, { "indexed", _indexed }, { "archivedGrids", _archived.Count }, { "pieces", _pieces.Count },
                    { "recorded", _recorded }, { "kept", _kept }, { "grindHits", _grindHits }, { "ownerBlocks", _ownerBlocks },
                    { "merges", _merges }, { "splits", _splits }, { "errors", _errors }, { "tally", tally }, { "tallyHp", tallyHp },
                };
            }
        }

        /// <summary>Game thread, once at session ready: handlers, the merge prefix, the index.</summary>
        internal static void Start(string root, Action<string, string[]> log)
        {
            _root = root;
            _log = log;
            lock (Gate)
            {
                _tally = RestoreGuard.ReadTally(root);
                _tallyHp = RestoreGuard.ReadTallyHp(root);
                _pieces = RestoreGuard.ReadPieces(root);
            }

            var parts = new List<string>();
            try
            {
                MyAPIGateway.Session.DamageSystem.RegisterBeforeDamageHandler(DamagePriority, BeforeDamage);
                MyAPIGateway.Session.DamageSystem.RegisterAfterDamageHandler(DamagePriority, AfterDamage);
                parts.Add("damage");
            }
            catch (Exception error)
            {
                parts.Add("damage-refused:" + error.GetType().Name);
            }

            try
            {
                MyAPIGateway.Entities.OnEntityRemove += EntityRemoved;
                parts.Add("remove");
            }
            catch (Exception error)
            {
                parts.Add("remove-refused:" + error.GetType().Name);
            }

            try
            {
                // L2-20 (owner07): the tally must be on disk no later than the world that holds the
                // ground-down ship. Written while the world snapshot is taken, on the game thread;
                // a crash or kill before the next save loses the grinding and the world change together.
                Sandbox.Game.World.MySession.Static.OnSavingCheckpoint += SavingCheckpoint;
                parts.Add("save");
            }
            catch (Exception error)
            {
                parts.Add("save-refused:" + error.GetType().Name);
            }

            try
            {
                parts.Add(MergePatchInstaller.Install());
            }
            catch (Exception error)
            {
                parts.Add("merge-refused:" + BackupPlugin.Describe(error));
            }

            _state = string.Join("+", parts.ToArray());
            _flush = new Timer(delegate { Flush(); }, null, 2000, 2000);
            Log("owner-removal-start", "state", _state, "tally", _tally.Count.ToString(CultureInfo.InvariantCulture), "pieces", _pieces.Count.ToString(CultureInfo.InvariantCulture));
            Task.Run(delegate { BuildIndex(); });
        }

        /// <summary>A new archive (after capture, game thread): watch its members from now on.</summary>
        internal static void NoteArchive(Dictionary<string, object> manifest)
        {
            if (manifest == null) return;
            var ids = new List<long>();
            lock (Gate) ids.AddRange(AddManifest(_archived, manifest));
            WatchSplits(ids);
        }

        private static void BuildIndex()
        {
            var index = new Dictionary<long, Archived>();
            int archives = 0;
            try
            {
                string vault = Path.Combine(_root, "vault");
                if (Directory.Exists(vault))
                {
                    foreach (string dir in Directory.GetDirectories(vault))
                    {
                        string archiveId = Path.GetFileName(dir);
                        if (!Vault.IsSafeId(archiveId)) continue;
                        Dictionary<string, object> manifest = Vault.ReadJson(Vault.ManifestPath(_root, archiveId));
                        if (manifest == null) continue;
                        AddManifest(index, manifest);
                        archives++;
                    }
                }
            }
            catch (Exception error)
            {
                lock (Gate) _errors++;
                Log("owner-removal-error", "index", "true", "error", BackupPlugin.Describe(error));
            }

            var watch = new List<long>();
            lock (Gate)
            {
                // Archives captured while the index was built are kept.
                foreach (KeyValuePair<long, Archived> pair in _archived)
                {
                    Archived entry;
                    if (!index.TryGetValue(pair.Key, out entry)) { index[pair.Key] = pair.Value; continue; }
                    foreach (string owner in pair.Value.Owners) if (!entry.Owners.Contains(owner)) entry.Owners.Add(owner);
                    entry.Blocks = Math.Max(entry.Blocks, pair.Value.Blocks);
                }

                _archived = index;
                _indexed = true;
                watch.AddRange(index.Keys);
                watch.AddRange(_pieces.Keys);
            }

            Log("owner-removal-indexed", "archives", archives.ToString(CultureInfo.InvariantCulture), "grids", index.Count.ToString(CultureInfo.InvariantCulture));
            if (MyAPIGateway.Utilities != null) MyAPIGateway.Utilities.InvokeOnGameThread(delegate { WatchSplits(watch); });
        }

        private static List<long> AddManifest(Dictionary<long, Archived> index, Dictionary<string, object> manifest)
        {
            var added = new List<long>();
            string owner = Vault.Str(manifest, "owner") ?? "nobody";
            foreach (Dictionary<string, object> member in Vault.List(manifest, "members"))
            {
                long id;
                if (!long.TryParse(Vault.Str(member, "sourceEntityId"), NumberStyles.Integer, CultureInfo.InvariantCulture, out id) || id == 0) continue;
                int blocks;
                int.TryParse(Vault.Str(member, "blocks") ?? "0", NumberStyles.Integer, CultureInfo.InvariantCulture, out blocks);
                Archived entry;
                if (!index.TryGetValue(id, out entry)) index[id] = entry = new Archived();
                if (!entry.Owners.Contains(owner)) entry.Owners.Add(owner);
                entry.Blocks = Math.Max(entry.Blocks, blocks);
                added.Add(id);
            }

            return added;
        }

        /// <summary>The archived original a grid is (itself, or the original of a recorded piece), or 0.</summary>
        private static long OriginalOf(long gridId, out Archived entry)
        {
            lock (Gate)
            {
                long original;
                if (!_pieces.TryGetValue(gridId, out original)) original = gridId;
                return _archived.TryGetValue(original, out entry) ? original : 0;
            }
        }

        // ---- splits (game thread) -------------------------------------------------------

        private static void WatchSplits(IEnumerable<long> ids)
        {
            try
            {
                foreach (long id in ids)
                {
                    IMyEntity entity;
                    if (!MyAPIGateway.Entities.TryGetEntityById(id, out entity)) continue;
                    var grid = entity as IMyCubeGrid;
                    if (grid == null || grid.MarkedForClose) continue;
                    lock (Gate) if (!_watched.Add(id)) continue;
                    grid.OnGridSplit += Split;
                }
            }
            catch (Exception error)
            {
                lock (Gate) _errors++;
                Log("owner-removal-error", "watch", "true", "error", BackupPlugin.Describe(error));
            }
        }

        private static void Split(IMyCubeGrid from, IMyCubeGrid piece)
        {
            try
            {
                if (from == null || piece == null) return;
                Archived entry;
                long original = OriginalOf(from.EntityId, out entry);
                if (original == 0) return;
                long recorded;
                lock (Gate)
                {
                    recorded = RestoreGuard.AddPiece(_pieces, piece.EntityId, from.EntityId);
                    _splits++;
                    _piecesDirty = true;
                }

                if (recorded == 0)
                {
                    Log("owner-removal-error", "pieces", "full", "max", RestoreGuard.MaxPieces.ToString(CultureInfo.InvariantCulture));
                    return;
                }

                Log("owner-removal-split", "original", Num(recorded), "from", Num(from.EntityId), "piece", Num(piece.EntityId),
                    "blocksFrom", ((MyCubeGrid)from).BlocksCount.ToString(CultureInfo.InvariantCulture), "blocksPiece", ((MyCubeGrid)piece).BlocksCount.ToString(CultureInfo.InvariantCulture));
                WatchSplits(new[] { piece.EntityId });
            }
            catch (Exception)
            {
                lock (Gate) _errors++;
            }
        }

        // ---- grind -----------------------------------------------------------------------

        private static void BeforeDamage(object target, ref MyDamageInformation info)
        {
            try
            {
                if (info.Type != MyDamageType.Grind) return;
                var slim = target as IMySlimBlock;
                if (slim == null) return;
                _beforeBlock = slim;
                _beforeIntegrity = slim.Integrity;
            }
            catch (Exception)
            {
                lock (Gate) _errors++;
            }
        }

        private static void AfterDamage(object target, MyDamageInformation info)
        {
            try
            {
                if (info.Type != MyDamageType.Grind) return;
                var slim = target as IMySlimBlock;
                var grid = slim == null ? null : slim.CubeGrid as MyCubeGrid;
                if (grid == null) return;
                Archived entry;
                long original = OriginalOf(grid.EntityId, out entry);
                if (original == 0) return;
                // L2-22 (L9-07 #5, owner decision): grinding by ANY player counts (the owner, a friend,
                // an alt, an enemy). NPCs, the environment and unknown causes (identity 0) do not.
                // L2-23 (L9-09 #1): every identity behind the grinder is asked, so a Nobody grinder a
                // player built on an NPC grid still counts (its builder is a player).
                bool side = RestoreGuard.AnyPlayer(AttackerIdentities(info.AttackerId), IsPlayer);
                // R2: the share of the block this hit took (integrity lost / max), the rest of it
                // once it is fully dismounted; at most 1 per block in all.
                double share;
                if (slim.IsFullyDismounted) share = 1;
                else if (ReferenceEquals(_beforeBlock, slim) && slim.MaxIntegrity > 0) share = Math.Max(0, _beforeIntegrity - slim.Integrity) / slim.MaxIntegrity;
                else share = slim.MaxIntegrity > 0 ? Math.Min(1, info.Amount / slim.MaxIntegrity) : 0;
                _beforeBlock = null;
                lock (Gate)
                {
                    _grindHits++;
                    if (side && share > 0)
                    {
                        Dictionary<Vector3I, double> blocks;
                        if (!_counted.TryGetValue(grid.EntityId, out blocks)) _counted[grid.EntityId] = blocks = new Dictionary<Vector3I, double>();
                        double already;
                        blocks.TryGetValue(slim.Position, out already);
                        double add = Math.Min(slim.IsFullyDismounted ? 1 - already : share, 1 - already);
                        if (add > 0)
                        {
                            blocks[slim.Position] = already + add;
                            double n;
                            _tally.TryGetValue(original, out n);
                            _tally[original] = n + add;
                            double hp;
                            _tallyHp.TryGetValue(original, out hp);
                            _tallyHp[original] = hp + add * slim.MaxIntegrity;
                            _dirty = true;
                        }

                        if (slim.IsFullyDismounted)
                        {
                            blocks.Remove(slim.Position);
                            _ownerBlocks++;
                        }
                    }
                }
            }
            catch (Exception)
            {
                lock (Gate) _errors++;
            }
        }

        /// <summary>
        /// The identity behind a damage attacker (L5's PvE attribution): a block's owner,
        /// else its grid's big owner, else the block's builder (L9-07 #3: a rig set to
        /// Nobody); a grid's big owner; a character; a hand tool's owner; or the id itself
        /// when the engine passed an identity. 0 when no one.
        /// </summary>
        /// <summary>L2-23: every identity behind a damage attacker (RestoreGuard.AttackerCandidates).</summary>
        internal static List<long> AttackerIdentities(long attackerId)
        {
            if (attackerId == 0) return new List<long>();
            MyEntity entity;
            if (!MyEntities.TryGetEntityById(attackerId, out entity, true) || entity == null)
            {
                // Some paths pass an identity, not an entity.
                return RestoreGuard.AttackerCandidates(0, 0, null, attackerId);
            }

            var block = entity as MyCubeBlock;
            if (block != null) return RestoreGuard.AttackerCandidates(block.OwnerId, block.BuiltBy, block.CubeGrid == null ? null : block.CubeGrid.BigOwners, 0);
            var grid = entity as MyCubeGrid;
            if (grid != null) return RestoreGuard.AttackerCandidates(0, 0, grid.BigOwners, 0);
            var character = entity as MyCharacter;
            if (character != null) return RestoreGuard.AttackerCandidates(0, 0, null, character.GetPlayerIdentityId());
            var held = entity as IMyHandheldGunObject<MyDeviceBase>;
            if (held != null) return RestoreGuard.AttackerCandidates(0, 0, null, held.OwnerIdentityId);
            return new List<long>();
        }

        internal static long AttackerIdentity(long attackerId)
        {
            if (attackerId == 0) return 0;
            MyEntity entity;
            if (!MyEntities.TryGetEntityById(attackerId, out entity, true) || entity == null)
            {
                return MyAPIGateway.Players != null && MyAPIGateway.Players.TryGetIdentityId(attackerId) != null ? attackerId : IdentityIfKnown(attackerId);
            }

            var block = entity as MyCubeBlock;
            if (block != null)
            {
                if (block.OwnerId != 0) return block.OwnerId;
                long gridOwner = GridOwner(block.CubeGrid);
                return gridOwner != 0 ? gridOwner : block.BuiltBy;
            }

            var grid = entity as MyCubeGrid;
            if (grid != null) return GridOwner(grid);
            var character = entity as MyCharacter;
            if (character != null) return character.GetPlayerIdentityId();
            var held = entity as IMyHandheldGunObject<MyDeviceBase>;
            if (held != null) return held.OwnerIdentityId;
            return 0;
        }

        /// <summary>A real player's identity (one with a Steam account), not an NPC's and not 0.</summary>
        private static bool IsPlayer(long identity)
        {
            if (identity == 0 || MyAPIGateway.Players == null) return false;
            try
            {
                return MyAPIGateway.Players.TryGetSteamId(identity) != 0;
            }
            catch (Exception)
            {
                return false;
            }
        }

        private static long IdentityIfKnown(long id)
        {
            try
            {
                var identities = new List<IMyIdentity>();
                MyAPIGateway.Players.GetAllIdentites(identities, delegate (IMyIdentity i) { return i.IdentityId == id; });
                return identities.Count > 0 ? id : 0;
            }
            catch (Exception)
            {
                return 0;
            }
        }

        private static long GridOwner(MyCubeGrid grid)
        {
            return grid != null && grid.BigOwners != null && grid.BigOwners.Count > 0 ? grid.BigOwners[0] : 0;
        }

        private static long FactionOf(long identity)
        {
            if (identity == 0 || MyAPIGateway.Session == null || MyAPIGateway.Session.Factions == null) return 0;
            IMyFaction faction = MyAPIGateway.Session.Factions.TryGetPlayerFaction(identity);
            return faction == null ? 0 : faction.FactionId;
        }

        /// <summary>The identities of the archive's recorded owners ("steam:..."); never the grid's live owners.</summary>
        private static List<long> ArchiveOwnerIdentities(Archived entry)
        {
            var identities = new List<long>();
            List<string> owners;
            lock (Gate) owners = new List<string>(entry.Owners);
            foreach (string owner in owners)
            {
                ulong steam;
                if (owner == null || !owner.StartsWith("steam:", StringComparison.Ordinal)) continue;
                if (!ulong.TryParse(owner.Substring(6), NumberStyles.None, CultureInfo.InvariantCulture, out steam)) continue;
                long identity = MyAPIGateway.Players.TryGetIdentityId(steam);
                if (identity != 0) identities.Add(identity);
            }

            return identities;
        }

        // ---- merge (the prefix, game thread) ------------------------------------------

        internal static void BeforeMerge(MyCubeGrid survivor, MyCubeGrid absorbed)
        {
            try
            {
                if (survivor == null || absorbed == null) return;
                // Either id may close (the engine decides which grid is kept), so both are noted;
                // only the one that closes right after is recorded. Whoever owns the other grid.
                long now = NowMs();
                lock (Gate)
                {
                    _merges++;
                    // R4: the id that survives never closes, so drop entries past the window.
                    var old = new List<long>();
                    foreach (KeyValuePair<long, long> pair in _merging) if (now - pair.Value > MergeWindowMs) old.Add(pair.Key);
                    foreach (long id in old) _merging.Remove(id);
                    _merging[absorbed.EntityId] = now;
                    _merging[survivor.EntityId] = now;
                }
            }
            catch (Exception)
            {
                lock (Gate) _errors++;
            }
        }

        // ---- removal ------------------------------------------------------------------

        private static void EntityRemoved(IMyEntity entity)
        {
            try
            {
                if (!(entity is IMyCubeGrid)) return;
                long id = entity.EntityId;
                Archived entry;
                long original = OriginalOf(id, out entry);
                long mergedAt = 0;
                lock (Gate)
                {
                    if (_merging.TryGetValue(id, out mergedAt)) _merging.Remove(id);
                }

                lock (Gate)
                {
                    _counted.Remove(id);
                    if (_pieces.Remove(id)) _piecesDirty = true;
                }

                if (original == 0) return;
                bool merged = mergedAt != 0 && NowMs() - mergedAt <= MergeWindowMs;
                double ground, groundHp;
                lock (Gate)
                {
                    _tally.TryGetValue(original, out ground);
                    _tallyHp.TryGetValue(original, out groundHp);
                }
                // R1: any owner grinding is recorded with the tally at close; each archive is then
                // judged against its own baseline (RestoreGuard.CountsAgainst).
                bool owner = ground > 0;
                string kind = merged ? "merge" : owner ? "grind" : "other";
                if (merged || owner)
                {
                    var ids = new Dictionary<long, double> { { original, ground } };
                    var hps = new Dictionary<long, double> { { original, groundHp } };
                    if (id != original)
                    {
                        ids[id] = ground;
                        hps[id] = groundHp;
                    }

                    int added = RestoreGuard.RecordOwnerRemoval(_root, ids, hps, kind, NowMs());
                    lock (Gate) _recorded += added;
                    Log("owner-removal", "grid", Num(id), "original", Num(original), "kind", kind, "ownerGround", Share(ground),
                        "ownerGroundHp", Share(groundHp), "archivedBlocks", Num(entry.Blocks), "recorded", "true");
                }
                else
                {
                    lock (Gate) _kept++;
                    // Not the owner's doing (or too little of it): it stays restorable.
                    Log("owner-removal", "grid", Num(id), "original", Num(original), "kind", kind, "ownerGround", Share(ground),
                        "archivedBlocks", Num(entry.Blocks), "recorded", "false");
                }
            }
            catch (Exception error)
            {
                lock (Gate) _errors++;
                Log("owner-removal-error", "remove", "true", "error", BackupPlugin.Describe(error));
            }
        }

        private static void SavingCheckpoint(VRage.Game.MyObjectBuilder_Checkpoint checkpoint)
        {
            Flush();
        }

        /// <summary>Write the tally and pieces when they changed (timer, every 2 s; at every world save; on unload).</summary>
        internal static void Flush()
        {
            lock (FlushGate) FlushNow();
        }

        // One writer at a time, so an older copy never lands after a newer one.
        private static readonly object FlushGate = new object();

        private static void FlushNow()
        {
            try
            {
                Dictionary<long, double> copy = null, copyHp = null;
                Dictionary<long, long> pieces = null;
                lock (Gate)
                {
                    if (_root == null) return;
                    if (_dirty)
                    {
                        copy = new Dictionary<long, double>(_tally);
                        copyHp = new Dictionary<long, double>(_tallyHp);
                    }

                    if (_piecesDirty) pieces = new Dictionary<long, long>(_pieces);
                    _dirty = false;
                    _piecesDirty = false;
                }

                if (copy != null) RestoreGuard.WriteTally(_root, copy, copyHp);
                if (pieces != null) RestoreGuard.WritePieces(_root, pieces);
            }
            catch (Exception error)
            {
                lock (Gate)
                {
                    _errors++;
                    _dirty = true;
                    _piecesDirty = true;
                }

                Log("owner-removal-error", "flush", "true", "error", BackupPlugin.Describe(error));
            }
        }

        /// <summary>For the capture's manifest: each member's tally now (its archive baseline).</summary>
        internal static Dictionary<string, object> Baseline(IEnumerable<long> memberIds)
        {
            var baseline = new Dictionary<string, object>(StringComparer.Ordinal);
            lock (Gate)
            {
                foreach (long id in memberIds)
                {
                    long original;
                    if (!_pieces.TryGetValue(id, out original)) original = id;
                    double ground;
                    if (_tally.TryGetValue(original, out ground) && ground > 0) baseline[Num(id)] = Math.Round(ground, 4);
                }
            }

            return baseline;
        }

        /// <summary>L2-20: each member's integrity tally now (its archive's HP baseline).</summary>
        internal static Dictionary<string, object> BaselineHp(IEnumerable<long> memberIds)
        {
            var baseline = new Dictionary<string, object>(StringComparer.Ordinal);
            lock (Gate)
            {
                foreach (long id in memberIds)
                {
                    long original;
                    if (!_pieces.TryGetValue(id, out original)) original = id;
                    double hp;
                    if (_tallyHp.TryGetValue(original, out hp) && hp > 0) baseline[Num(id)] = Math.Round(hp, 2);
                }
            }

            return baseline;
        }

        /// <summary>The live split pieces of these archived originals (game thread; for original-exists).</summary>
        internal static List<long> PiecesOf(IEnumerable<long> sourceIds)
        {
            lock (Gate) return RestoreGuard.PiecesOf(_pieces, sourceIds);
        }

        private static string Share(double value)
        {
            return value.ToString("0.###", CultureInfo.InvariantCulture);
        }

        private static string Num(long value)
        {
            return value.ToString(CultureInfo.InvariantCulture);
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

    /// <summary>HarmonyLib types only here, called from a non-inlined method inside a try (as RefreshPatch).</summary>
    internal static class MergePatchInstaller
    {
        [MethodImpl(MethodImplOptions.NoInlining)]
        internal static string Install()
        {
            return MergePatch.Install();
        }
    }

    internal static class MergePatch
    {
        internal static string Install()
        {
            MethodInfo merge = typeof(MyCubeGrid).GetMethod("MergeGridInternal", BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic);
            if (merge == null) return "merge-refused:target-missing:MyCubeGrid.MergeGridInternal";
            var harmony = new HarmonyLib.Harmony(OwnerRemoval.HarmonyId);
            harmony.Patch(merge, prefix: new HarmonyLib.HarmonyMethod(typeof(MergePatch).GetMethod("Prefix", BindingFlags.Static | BindingFlags.Public)));
            return "merge";
        }

        public static void Prefix(MyCubeGrid __instance, MyCubeGrid gridToMerge)
        {
            OwnerRemoval.BeforeMerge(__instance, gridToMerge);
        }
    }
}
