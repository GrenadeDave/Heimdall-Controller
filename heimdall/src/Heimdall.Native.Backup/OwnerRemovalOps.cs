using System;
using System.Collections;
using System.Collections.Generic;
using Sandbox.Game.Entities;
using Sandbox.Game.Entities.Cube;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.Utils;
using VRageMath;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-16 lab ops (Test-BackupLive.ps1 -Scenario owner). The lab has no client, so
    /// these drive the same engine paths a player does:
    ///
    ///   owner-grind  {archiveId | spawn | restore:{archiveId,requestId}, identity, via}
    ///                grind every block of the target grids away, as a grinder held by
    ///                <identity>, as MyAngleGrinder.Grind does it: RaiseBeforeDamageApplied
    ///                (Grind), DecreaseMountLevel, RaiseAfterDamageApplied, RazeBlock once
    ///                dismounted; pieces it splits into are ground too (via "damage" uses
    ///                DoDamage(Grind, attacker identity) instead)
    ///   npc-destroy  {archiveId}  weapon damage (Bullet) with no attacker until every
    ///                block of the archive's present originals is destroyed
    ///   owner-grind  also takes leave (blocks left) or leavePercent (share left), to stop
    ///                before the end (L2-18: grind to one block, then remove it another way)
    ///   owner-merge  {archiveId, into:{archiveId,requestId}, survivorOwner:"nobody"?}  absorb the archive's
    ///                present original into a restored copy through
    ///                MyCubeGrid.MergeGrid_MergeBlock (the call a merge block makes;
    ///                no physical merge blocks), the original's id closes
    ///   owner-removal-status  OwnerRemoval's counters and departed.json
    /// </summary>
    internal sealed partial class BackupRunner
    {
        private List<IMyCubeGrid> LabTargets(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            var ids = new List<long>();
            string spawn = Vault.Str(command, "spawn");
            var restore = command.ContainsKey("restore") ? command["restore"] as Dictionary<string, object> : null;
            string archiveId = Vault.Str(command, "archiveId");
            if (spawn != null)
            {
                if (_labSpawns.ContainsKey(spawn)) foreach (object o in (List<object>)_labSpawns[spawn]) ids.Add(long.Parse((string)o));
            }
            else if (restore != null)
            {
                string restoreArchive = Vault.Str(restore, "archiveId");
                ids.AddRange(Vault.Longs(Vault.ReadJson(Vault.JournalPath(_root, restoreArchive, Vault.Str(restore, "requestId"))), "spawnedEntityIds"));
                if (ids.Count == 0 && Vault.IsSafeId(restoreArchive))
                {
                    // A player's or moderator's restore is journaled under its derived id (p-...),
                    // not the request id: take the archive's restore journals whose copies are present.
                    foreach (RestoreGuard.Journal journal in RestoreGuard.ReadJournals(_root, restoreArchive))
                    {
                        if (journal.State == RestoreGuard.DescendantState || journal.State == "removed") continue;
                        ids.AddRange(journal.Spawned);
                    }

                    result["journalFallback"] = true;
                }
            }
            else if (Vault.IsSafeId(archiveId))
            {
                Dictionary<string, object> manifest = Vault.ReadJson(Vault.ManifestPath(_root, archiveId));
                if (manifest != null)
                {
                    ids.AddRange(SourceIds(manifest));
                    ids.AddRange(OwnerRemoval.PiecesOf(SourceIds(manifest)));
                }
            }

            List<IMyCubeGrid> grids = PresentGrids(ids);
            var listed = new List<object>();
            foreach (IMyCubeGrid g in grids) listed.Add(Id(g.EntityId));
            result["targets"] = listed;
            return grids;
        }

        /// <summary>Add every piece a target splits into (grinding or destroying the middle of a ship splits it).</summary>
        private static void FollowSplits(List<IMyCubeGrid> grids)
        {
            Action<IMyCubeGrid, IMyCubeGrid> split = null;
            split = delegate (IMyCubeGrid from, IMyCubeGrid piece)
            {
                if (piece == null || grids.Contains(piece)) return;
                grids.Add(piece);
                piece.OnGridSplit += split;
            };
            foreach (IMyCubeGrid g in grids.ToArray()) g.OnGridSplit += split;
        }

        private static int Blocks(List<IMyCubeGrid> grids)
        {
            int n = 0;
            foreach (IMyCubeGrid g in grids) if (!g.MarkedForClose && !g.Closed) n += ((MyCubeGrid)g).BlocksCount;
            return n;
        }

        private IEnumerator OwnerGrind(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            List<IMyCubeGrid> grids = LabTargets(command, result);
            if (grids.Count == 0) { Refuse(result, "grid-missing", "no target grid present"); yield break; }
            long identity;
            long.TryParse(Vault.Str(command, "identity") ?? "0", out identity);
            string via = Vault.Str(command, "via") ?? "tool";
            FollowSplits(grids);
            int originals = grids.Count;
            int perFrame = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "perFrame", 150), 1, 2000);
            // leave: stop with this many blocks left; leavePercent: stop with this share left.
            int startBlocks = Blocks(grids);
            int leave = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "leave", 0), 0, 1000000);
            double leavePercent = TerrainPlanner.Clamp(TerrainPlanner.Num(command, "leavePercent", 0), 0, 100);
            leave = Math.Max(leave, (int)Math.Ceiling(startBlocks * leavePercent / 100.0));
            int hitsBefore = Convert.ToInt32(OwnerRemoval.Status()["grindHits"]);
            result["blocksBefore"] = Blocks(grids);
            // L2-19 (R2): partial grinds every block down to about 2% of its integrity and never
            // dismounts one (almost all its components back, before L2-19 nothing counted).
            bool partial = Vault.Bool(command, "partial");
            int done = 0, frames = 0;
            if (partial)
            {
                var all = new List<IMySlimBlock>();
                foreach (IMyCubeGrid g in grids) if (!g.MarkedForClose && !g.Closed) g.GetBlocks(all, null);
                int k = 0;
                foreach (IMySlimBlock b in all)
                {
                    var slim = (MySlimBlock)b;
                    // owner06/07: Keen's deconstruct efficiency takes far more integrity than the
                    // amount (a 2% step could empty a block). Probe with a tiny amount, learn the
                    // integrity lost per unit, then aim for about 3% left, staying above zero.
                    float probe = slim.MaxIntegrity * 0.0005f;
                    float rate = 0;
                    for (int step = 0; step < 40 && !slim.IsFullyDismounted; step++)
                    {
                        float before = slim.Integrity;
                        float target = before - slim.MaxIntegrity * 0.03f;
                        if (target <= slim.MaxIntegrity * 0.005f) break;
                        float amount = rate > 0 ? Math.Max(probe, 0.8f * target / rate) : probe;
                        var info = new MyDamageInformation(false, amount, MyDamageType.Grind, identity);
                        if (slim.UseDamageSystem) MyAPIGateway.Session.DamageSystem.RaiseBeforeDamageApplied(slim, ref info);
                        slim.DecreaseMountLevel(info.Amount, null, true, identity, false);
                        if (slim.UseDamageSystem) MyAPIGateway.Session.DamageSystem.RaiseAfterDamageApplied(slim, info);
                        float lost = before - slim.Integrity;
                        if (lost > 0) rate = Math.Max(rate, lost / amount);
                    }

                    done++;
                    if (++k % perFrame == 0) { frames++; yield return null; }
                }

                for (int i = 0; i < 60; i++) yield return null;
                float integrity = 0, max = 0;
                int dismounted = 0;
                var after = new List<IMySlimBlock>();
                foreach (IMyCubeGrid g in grids) if (!g.MarkedForClose && !g.Closed) g.GetBlocks(after, null);
                foreach (IMySlimBlock b in after)
                {
                    integrity += b.Integrity;
                    max += b.MaxIntegrity;
                    if (b.IsFullyDismounted) dismounted++;
                }

                result["partial"] = true;
                result["blocksTouched"] = done;
                result["blocksAfter"] = after.Count;
                result["fullyDismounted"] = dismounted;
                result["integrityLeftPercent"] = max > 0 ? Math.Round(100.0 * integrity / max, 2) : 0;
                result["grindHitsSeen"] = Convert.ToInt32(OwnerRemoval.Status()["grindHits"]) - hitsBefore;
                result["outcome"] = after.Count == done && dismounted == 0 ? "ground-partly" : "unexpected";
                yield break;
            }

            // L2-20 (N1): kinds grinds only blocks whose type matches (Reactor, Thrust, ...): few
            // blocks, most of the ship's worth. The rest is left for a weapon or a ram.
            var kinds = command.ContainsKey("kinds") ? command["kinds"] as System.Collections.IEnumerable : null;
            if (kinds != null)
            {
                var wanted = new List<string>();
                foreach (object k in kinds) wanted.Add(Convert.ToString(k));
                var all = new List<IMySlimBlock>();
                foreach (IMyCubeGrid g in grids) if (!g.MarkedForClose && !g.Closed) g.GetBlocks(all, null);
                double totalHp = 0, groundHp = 0;
                foreach (IMySlimBlock b in all) totalHp += b.MaxIntegrity;
                var picked = all.FindAll(delegate (IMySlimBlock b)
                {
                    string type = b.BlockDefinition.Id.TypeId.ToString();
                    return wanted.Exists(delegate (string w) { return type.IndexOf(w, StringComparison.OrdinalIgnoreCase) >= 0; });
                });
                int k2 = 0;
                foreach (IMySlimBlock b in picked)
                {
                    var slim = (MySlimBlock)b;
                    groundHp += slim.MaxIntegrity;
                    var info = new MyDamageInformation(false, 1e9f, MyDamageType.Grind, identity);
                    if (slim.UseDamageSystem) MyAPIGateway.Session.DamageSystem.RaiseBeforeDamageApplied(slim, ref info);
                    slim.DecreaseMountLevel(info.Amount, null, true, identity, false);
                    if (slim.UseDamageSystem) MyAPIGateway.Session.DamageSystem.RaiseAfterDamageApplied(slim, info);
                    if (slim.IsFullyDismounted && slim.CubeGrid != null && !slim.CubeGrid.MarkedForClose) slim.CubeGrid.RazeBlock(slim.Position);
                    done++;
                    if (++k2 % perFrame == 0) { frames++; yield return null; }
                }

                for (int i = 0; i < 60; i++) yield return null;
                result["kinds"] = wanted.ToArray();
                result["blocksGround"] = done;
                result["blocksTotal"] = all.Count;
                result["blockSharePercent"] = all.Count > 0 ? Math.Round(100.0 * done / all.Count, 2) : 0;
                result["integritySharePercent"] = totalHp > 0 ? Math.Round(100.0 * groundHp / totalHp, 2) : 0;
                result["blocksAfter"] = Blocks(grids);
                result["grindHitsSeen"] = Convert.ToInt32(OwnerRemoval.Status()["grindHits"]) - hitsBefore;
                result["outcome"] = done > 0 ? "ground-valuable" : "nothing-matched";
                yield break;
            }

            while (frames < 3600)
            {
                var blocks = new List<IMySlimBlock>();
                foreach (IMyCubeGrid g in grids) if (!g.MarkedForClose && !g.Closed) g.GetBlocks(blocks, null);
                if (blocks.Count <= leave) break;
                int n = 0;
                int budget = Math.Min(perFrame, blocks.Count - leave);
                foreach (IMySlimBlock b in blocks)
                {
                    if (n++ >= budget) break;
                    var slim = (MySlimBlock)b;
                    if (via == "damage")
                    {
                        slim.DoDamage(1e9f, MyDamageType.Grind, true, null, identity, 0, false, null);
                    }
                    else
                    {
                        // What MyAngleGrinder.Grind and MyShipGrinder.Activate do (IL checked):
                        // RaiseBeforeDamageApplied, DecreaseMountLevel, RaiseAfterDamageApplied.
                        // DecreaseMountLevel alone raises no damage event. The attacker is the
                        // owner's identity (the tools pass their own entity id; the lab has none).
                        var info = new MyDamageInformation(false, 1e9f, MyDamageType.Grind, identity);
                        if (slim.UseDamageSystem) MyAPIGateway.Session.DamageSystem.RaiseBeforeDamageApplied(slim, ref info);
                        slim.DecreaseMountLevel(info.Amount, null, true, identity, false);
                        if (slim.UseDamageSystem) MyAPIGateway.Session.DamageSystem.RaiseAfterDamageApplied(slim, info);
                        if (slim.IsFullyDismounted && slim.CubeGrid != null && !slim.CubeGrid.MarkedForClose) slim.CubeGrid.RazeBlock(slim.Position);
                    }

                    done++;
                }

                frames++;
                yield return null;
            }

            for (int i = 0; i < 60; i++) yield return null;
            result["via"] = via;
            result["identity"] = Id(identity);
            result["blocksGround"] = done;
            result["frames"] = frames;
            result["blocksAfter"] = Blocks(grids);
            result["splitPieces"] = grids.Count - originals;
            result["present"] = PresentGrids(GridIds(grids)).Count;
            result["grindHitsSeen"] = Convert.ToInt32(OwnerRemoval.Status()["grindHits"]) - hitsBefore;
            result["leave"] = leave;
            result["outcome"] = PresentGrids(GridIds(grids)).Count == 0 ? "ground-away" : Blocks(grids) <= leave && leave > 0 ? "ground-down" : "partial";
        }

        private IEnumerator NpcDestroy(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            List<IMyCubeGrid> grids = LabTargets(command, result);
            if (grids.Count == 0) { Refuse(result, "grid-missing", "no target grid present"); yield break; }
            int perFrame = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "perFrame", 150), 1, 2000);
            result["blocksBefore"] = Blocks(grids);
            FollowSplits(grids);
            int originals = grids.Count;
            int frames = 0;
            while (frames < 3600)
            {
                var blocks = new List<IMySlimBlock>();
                foreach (IMyCubeGrid g in grids) if (!g.MarkedForClose && !g.Closed) g.GetBlocks(blocks, null);
                if (blocks.Count == 0) break;
                int n = 0;
                foreach (IMySlimBlock b in blocks)
                {
                    if (n++ >= perFrame) break;
                    ((MySlimBlock)b).DoDamage(1e9f, MyDamageType.Bullet, true, null, 0, 0, false, null);
                }

                frames++;
                yield return null;
            }

            for (int i = 0; i < 60; i++) yield return null;
            result["frames"] = frames;
            result["splitPieces"] = grids.Count - originals;
            result["present"] = PresentGrids(GridIds(grids)).Count;
            result["outcome"] = PresentGrids(GridIds(grids)).Count == 0 ? "destroyed" : "partial";
        }

        private IEnumerator OwnerMerge(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            List<IMyCubeGrid> absorbed = LabTargets(command, result);
            var into = new Dictionary<string, object> { { "restore", command.ContainsKey("into") ? command["into"] : null } };
            var intoResult = new Dictionary<string, object>();
            List<IMyCubeGrid> survivors = LabTargets(into, intoResult);
            result["survivorTargets"] = intoResult["targets"];
            if (absorbed.Count != 1 || survivors.Count < 1) { Refuse(result, "grid-missing", "need one archived grid and a restored copy"); yield break; }
            var gone = (MyCubeGrid)absorbed[0];
            MyCubeGrid keep = null;
            foreach (IMyCubeGrid g in survivors) if (((MyCubeGrid)g).GridSizeEnum == gone.GridSizeEnum && (keep == null || ((MyCubeGrid)g).BlocksCount > keep.BlocksCount)) keep = (MyCubeGrid)g;
            if (keep == null) { Refuse(result, "size-mismatch", "no restored grid of the same size"); yield break; }
            if (Vault.Str(command, "survivorOwner") == "nobody")
            {
                // L9-07 #2: the survivor belongs to no one; the merge must still count.
                ((IMyCubeGrid)keep).ChangeGridOwnership(0, MyOwnershipShareModeEnum.All);
                for (int i = 0; i < 10; i++) yield return null;
                result["survivorBigOwners"] = keep.BigOwners == null ? 0 : keep.BigOwners.Count;
            }
            // Far enough that no rotated block of the absorbed grid lands on a kept one.
            int reach = Math.Max(Math.Max(Math.Abs(gone.Min.X), Math.Abs(gone.Max.X)), Math.Max(Math.Max(Math.Abs(gone.Min.Y), Math.Abs(gone.Max.Y)), Math.Max(Math.Abs(gone.Min.Z), Math.Abs(gone.Max.Z))));
            var offset = new Vector3I(keep.Max.X + reach + 2, 0, 0);
            long goneId = gone.EntityId, keepId = keep.EntityId;
            int keepBefore = keep.BlocksCount, goneBlocks = gone.BlocksCount;
            int mergesBefore = Convert.ToInt32(OwnerRemoval.Status()["merges"]);
            MyCubeGrid merged = keep.MergeGrid_MergeBlock(gone, offset, false);
            for (int i = 0; i < 120; i++) yield return null;
            result["absorbed"] = Id(goneId);
            result["survivor"] = Id(keepId);
            result["mergedInto"] = merged == null ? null : Id(merged.EntityId);
            result["absorbedPresent"] = Exists(goneId);
            result["survivorBlocks"] = new[] { keepBefore, Exists(keepId) ? keep.BlocksCount : -1, goneBlocks };
            result["mergesSeen"] = Convert.ToInt32(OwnerRemoval.Status()["merges"]) - mergesBefore;
            result["outcome"] = !Exists(goneId) && Exists(keepId) ? "merged" : "unexpected";
        }

        /// <summary>
        /// capture-from {restore:{archiveId,requestId}, archiveId, reason?, linkType?}: capture the
        /// largest grid a restore spawned (its id is not known in advance) as a new archive.
        /// </summary>
        private IEnumerator CaptureFrom(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            List<IMyCubeGrid> grids = LabTargets(new Dictionary<string, object> { { "restore", command.ContainsKey("restore") ? command["restore"] : null } }, result);
            IMyCubeGrid pick = null;
            foreach (IMyCubeGrid g in grids) if (pick == null || ((MyCubeGrid)g).BlocksCount > ((MyCubeGrid)pick).BlocksCount) pick = g;
            if (pick == null) { Refuse(result, "grid-missing", "the restore spawned nothing that is still present"); yield break; }
            var capture = new Dictionary<string, object>(command);
            capture["entityId"] = Id(pick.EntityId);
            if (!capture.ContainsKey("linkType")) capture["linkType"] = "Mechanical";
            IEnumerator step = Capture(capture, result);
            while (step.MoveNext()) yield return null;
        }

        private IEnumerator OwnerRemovalStatus(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            result["ownerRemoval"] = OwnerRemoval.Status();
            var departed = new Dictionary<string, object>();
            foreach (KeyValuePair<long, string> pair in RestoreGuard.ReadDepartedSources(_root)) departed[Id(pair.Key)] = pair.Value;
            result["departed"] = departed;
            result["outcome"] = "ok";
            yield break;
        }

        private static List<long> GridIds(List<IMyCubeGrid> grids)
        {
            var ids = new List<long>();
            foreach (IMyCubeGrid g in grids) ids.Add(g.EntityId);
            return ids;
        }
    }
}
