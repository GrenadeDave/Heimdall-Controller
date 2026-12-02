using System;
using System.Collections;
using System.Collections.Generic;
using Sandbox.Game.Entities;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.ObjectBuilders;
using VRageMath;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-13 lab ops (Test-BackupLive.ps1 -Scenario lineage), the Fix ship dupe:
    ///
    ///   lineage-fix   {archiveId, name, record}  what L7's Fix ship does after archiving:
    ///                 close the archive's original group and re-add it from its own
    ///                 builders under NEW entity ids; record=true then calls the
    ///                 heimdall.backup.v1.lineage slot from the AppDomain, as the panel does
    ///   lineage-grind {spawn}                    the player changes one block: remove an
    ///                 armor block from the re-added ship (its structure differs now)
    ///   lineage-status                           the slots' counters
    /// </summary>
    internal sealed partial class BackupRunner
    {
        private IEnumerator LineageFix(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string archiveId = Vault.Str(command, "archiveId");
            Dictionary<string, object> manifest = Vault.IsSafeId(archiveId) ? Vault.ReadJson(Vault.ManifestPath(_root, archiveId)) : null;
            if (manifest == null) { Refuse(result, "archive-missing", archiveId ?? "?"); yield break; }
            List<IMyCubeGrid> originals = PresentGrids(SourceIds(manifest));
            if (originals.Count == 0) { Refuse(result, "original-missing", "the archived group is not in the world"); yield break; }
            // L2-33: hold the originals against concealment (no reveal) while they are read and
            // closed; the lease ends when they close. Concealment absent: nothing changes.
            var holds = new List<ConcealLink.Hold>();
            foreach (IMyCubeGrid grid in originals)
            {
                ConcealLink.Hold hold = ConcealLink.Current.Lease(grid.EntityId, "lineage-fix " + archiveId, 60, false);
                if (hold.Failed)
                {
                    ConcealLink.Current.ReleaseAll(holds);
                    Refuse(result, ConcealLink.LeaseFailedReason, "concealment would not hold " + Id(grid.EntityId));
                    yield break;
                }

                if (hold.Held) holds.Add(hold);
            }

            var builders = new List<MyObjectBuilder_EntityBase>();
            var oldIds = new List<object>();
            foreach (IMyCubeGrid grid in originals)
            {
                var builder = (MyObjectBuilder_CubeGrid)grid.GetObjectBuilder(true);
                builder.LinearVelocity = Vector3.Zero;
                builder.AngularVelocity = Vector3.Zero;
                oldIds.Add(Id(grid.EntityId));
                builders.Add(builder);
            }

            foreach (IMyCubeGrid grid in originals) grid.Close();
            ConcealLink.Current.ReleaseAll(holds);
            yield return null;
            yield return null;
            MyAPIGateway.Entities.RemapObjectBuilderCollection(builders);
            var done = new bool[builders.Count];
            for (int i = 0; i < builders.Count; i++)
            {
                int index = i;
                MyAPIGateway.Entities.CreateFromObjectBuilderParallel(builders[i], true, delegate (IMyEntity entity) { done[index] = true; });
            }

            int frames = 0;
            while (frames < 1800)
            {
                bool all = true;
                foreach (bool d in done) all &= d;
                if (all) break;
                frames++;
                yield return null;
            }

            int settle = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "settleFrames", 300), 0, 1800);
            for (int i = 0; i < settle; i++) yield return null;
            var newIds = new List<long>();
            foreach (MyObjectBuilder_EntityBase b in builders) newIds.Add(b.EntityId);
            var idList = new List<object>();
            foreach (long id in newIds) idList.Add(Id(id));
            _labSpawns[Vault.Str(command, "name") ?? "fixed"] = idList;
            result["oldEntityIds"] = oldIds;
            result["spawned"] = idList;
            result["present"] = PresentGrids(newIds).Count;
            result["frames"] = frames;
            if (Vault.Bool(command, "record"))
            {
                var slot = AppDomain.CurrentDomain.GetData(BackupLineage.LineageSlot) as Action<string, long[]>;
                if (slot == null) { Refuse(result, "slot-missing", BackupLineage.LineageSlot); yield break; }
                slot(archiveId, newIds.ToArray());
                result["recorded"] = true;
                result["lineage"] = BackupLineage.Status();
                result["journals"] = RestoreGuard.ReadJournals(_root, archiveId).Count;
            }

            result["outcome"] = PresentGrids(newIds).Count == newIds.Count ? "ok" : "partial";
        }

        private IEnumerator LineageGrind(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            string name = Vault.Str(command, "spawn") ?? "fixed";
            if (!_labSpawns.ContainsKey(name)) { Refuse(result, "spawn-missing", name); yield break; }
            var ids = new List<long>();
            foreach (object o in (List<object>)_labSpawns[name]) ids.Add(long.Parse((string)o));
            List<IMyCubeGrid> grids = PresentGrids(ids);
            IMyCubeGrid target = null;
            foreach (IMyCubeGrid g in grids) if (target == null || ((MyCubeGrid)g).BlocksCount > ((MyCubeGrid)target).BlocksCount) target = g;
            if (target == null) { Refuse(result, "grid-missing", name); yield break; }
            var blocks = new List<IMySlimBlock>();
            target.GetBlocks(blocks, delegate (IMySlimBlock b) { return b.FatBlock == null; });
            if (blocks.Count == 0) { Refuse(result, "no-armor-block", name); yield break; }
            // An outer armor block (fewest neighbours) so the ship does not split.
            IMySlimBlock pick = blocks[0];
            int fewest = int.MaxValue;
            var around = new List<IMySlimBlock>();
            foreach (IMySlimBlock b in blocks)
            {
                around.Clear();
                b.GetNeighbours(around);
                int n = around.Count;
                if (n > 0 && n < fewest) { fewest = n; pick = b; }
            }

            int before = ((MyCubeGrid)target).BlocksCount;
            Vector3I at = pick.Position;
            target.RazeBlock(at);
            yield return null;
            yield return null;
            result["grid"] = Id(target.EntityId);
            result["removedAt"] = new[] { at.X, at.Y, at.Z };
            result["blocksBefore"] = before;
            result["blocksAfter"] = ((MyCubeGrid)target).BlocksCount;
            // Razing one block can split pieces off (they get new ids): still "one change".
            result["outcome"] = ((MyCubeGrid)target).BlocksCount < before ? "ok" : "unchanged";
        }

        private IEnumerator LineageStatus(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            result["lineage"] = BackupLineage.Status();
            string archiveId = Vault.Str(command, "archiveId");
            if (Vault.IsSafeId(archiveId))
            {
                var journals = new List<object>();
                foreach (RestoreGuard.Journal j in RestoreGuard.ReadJournals(_root, archiveId))
                {
                    journals.Add(new Dictionary<string, object> { { "requestId", j.RequestId }, { "state", j.State }, { "spawned", j.Spawned.Count }, { "split", j.Split.Count } });
                }

                result["journals"] = journals;
            }

            result["outcome"] = "ok";
            yield break;
        }
    }
}
