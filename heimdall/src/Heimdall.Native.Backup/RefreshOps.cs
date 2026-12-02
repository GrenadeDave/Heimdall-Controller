using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using Sandbox.Definitions;
using Sandbox.Game;
using Sandbox.Game.Entities;
using Sandbox.Game.EntityComponents;
using Sandbox.ModAPI;
using VRage.Game;
using VRage.Game.Components;
using VRage.Game.ModAPI;
using VRage.ModAPI;
using VRage.ObjectBuilders;
using VRageMath;

namespace Heimdall.Native.Backup
{
    /// <summary>
    /// L2-12 ops (Controller jobs and the lab):
    ///
    ///   refresh-configure  {settings}             install node settings; swaps rechecked against this
    ///                                             server's definitions (refused rules are reported)
    ///   refresh-status     {limit}                patch state, settings, counters per source, recent fixes
    ///   refresh-catalog                           every block definition: id, size, mount key, inventory
    ///   refresh-sweep      {mode, grids?}         live grids: preview (default) or apply the capacity fix
    ///   refresh-log        {limit}                the newest lines of refresh/fixes.jsonl
    ///
    /// Lab only (Test-BackupLive.ps1 -Scenario refresh):
    ///   refresh-resolver-check {entityId}         Keen's own capacity (saved values cleared) vs the resolver
    ///   refresh-lab-mod    {entityId, grow, shrink}  change block definitions in memory (the "mod")
    ///   refresh-spawn-copy {entityId, offsetM, tag?, applySlot?, npc}  copy a live group and spawn it the MES way
    ///   refresh-lab-swap   {entityId, settings}   install settings plus one compatible swap found on the group
    ///   refresh-inspect    {entityIds | spawn}    live capacity and item totals per inventory, group links
    /// </summary>
    internal sealed partial class BackupRunner
    {
        private static readonly Dictionary<string, object> _labSpawns = new Dictionary<string, object>(StringComparer.Ordinal);
        private static readonly List<Action> _labUndo = new List<Action>();

        private IEnumerator RefreshConfigure(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            var given = command.ContainsKey("settings") ? command["settings"] as Dictionary<string, object> : null;
            if (given == null) { Refuse(result, "settings-missing", "refresh-configure needs settings"); yield break; }
            var refused = new List<string>();
            RefreshPlanner.Settings settings = RefreshPlanner.Settings.From(given, refused);
            List<Dictionary<string, object>> verdicts = BlockRefresh.Install(settings, null);
            string path = BlockRefresh.SettingsPath;
            if (path != null) Vault.WriteAtomic(path, BackupPlugin.Json(settings.ToDictionary()));
            result["refused"] = refused;
            result["swaps"] = verdicts;
            result["status"] = BlockRefresh.Status();
            result["outcome"] = "installed";
            _log("refresh-configure", new[] { "enabled", settings.Enabled ? "true" : "false", "mode", settings.Mode, "revision", settings.Revision.ToString(CultureInfo.InvariantCulture) });
        }

        private IEnumerator RefreshStatus(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            int limit = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "limit", 20), 0, 200);
            result["status"] = BlockRefresh.Status();
            result["recent"] = BlockRefresh.RecentRows(limit);
            result["outcome"] = "ok";
            yield break;
        }

        private IEnumerator RefreshCatalog(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            var rows = new List<object>();
            BlockRefresh.Catalog(rows);
            result["catalog"] = new Dictionary<string, object> { { "schema", RefreshPlanner.CatalogSchema }, { "blocks", rows } };
            result["blocks"] = rows.Count;
            result["outcome"] = "ok";
            yield break;
        }

        private IEnumerator RefreshLog(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            int limit = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "limit", 100), 1, 500);
            var rows = new List<object>();
            string path = BlockRefresh.LogPath;
            if (path != null && File.Exists(path))
            {
                var lines = new List<string>();
                using (var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite))
                using (var reader = new StreamReader(stream))
                {
                    string line;
                    while ((line = reader.ReadLine()) != null)
                    {
                        lines.Add(line);
                        if (lines.Count > limit) lines.RemoveAt(0);
                    }
                }

                var json = new System.Web.Script.Serialization.JavaScriptSerializer { MaxJsonLength = int.MaxValue };
                for (int i = lines.Count - 1; i >= 0; i--)
                {
                    try
                    {
                        rows.Add(json.DeserializeObject(lines[i]));
                    }
                    catch (Exception)
                    {
                        rows.Add(new Dictionary<string, object> { { "unreadable", true } });
                    }
                }
            }

            result["fixes"] = rows;
            result["status"] = BlockRefresh.Status();
            result["outcome"] = "ok";
            yield break;
        }

        /// <summary>
        /// The one-time sweep of grids already in the world. Preview changes nothing.
        /// Apply sets each live capacity (never below the contents) and needs refresh
        /// enabled on this node; the world save that follows makes it permanent.
        /// </summary>
        private IEnumerator RefreshSweep(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            bool apply = Vault.Str(command, "mode") == "apply";
            if (!BlockRefresh.CanSweep) { Refuse(result, "sweep-unavailable", "MyInventory capacity fields not found"); yield break; }
            if (apply && !BlockRefresh.Current.Enabled) { Refuse(result, "refresh-disabled", "enable block refresh on this node first"); yield break; }
            HashSet<long> only = null;
            if (command.ContainsKey("grids") && command["grids"] != null)
            {
                only = new HashSet<long>(Vault.Longs(command, "grids"));
                if (only.Count == 0) { Refuse(result, "grids-empty", "no grids given"); yield break; }
            }

            var started = System.Diagnostics.Stopwatch.StartNew();
            var rows = new List<object>();
            int grids = 0, inventories = 0, fixedCount = 0, overfills = 0, unknown = 0, slice = 0, leaseFailed = 0;
            ConcealLink conceal = ConcealLink.Current;
            foreach (IMyCubeGrid g in AllGrids())
            {
                var grid = g as MyCubeGrid;
                if (grid == null || (only != null && !only.Contains(grid.EntityId))) continue;
                // L2-33: apply holds each grid against concealment (no reveal) while its
                // capacities are set. A grid concealment won't hold is left for the next sweep.
                // Concealment absent, or a preview: nothing changes.
                ConcealLink.Hold hold = apply ? conceal.Lease(grid.EntityId, "refresh-sweep", 30, false) : new ConcealLink.Hold(0, true);
                if (hold.Failed)
                {
                    leaseFailed++;
                    continue;
                }

                grids++;
                Dictionary<string, object> row;
                try
                {
                    row = BlockRefresh.SweepGrid(grid, apply);
                }
                finally
                {
                    conceal.Release(hold);
                }

                inventories += (int)row["inventoriesChecked"];
                fixedCount += (int)row["inventoriesFixed"];
                overfills += (int)row["overfills"];
                unknown += (int)row["definitionUnknown"];
                if ((int)row["inventoriesFixed"] > 0 || (int)row["overfills"] > 0)
                {
                    if (rows.Count < 500) rows.Add(row);
                    if (apply) BlockRefresh.Append(row);
                }

                slice += grid.BlocksCount;
                if (slice > 4000)
                {
                    slice = 0;
                    yield return null;
                }
            }

            result["sweep"] = new Dictionary<string, object>
            {
                { "schema", RefreshPlanner.SweepSchema }, { "mode", apply ? "apply" : "preview" },
                { "counts", new Dictionary<string, object> { { "grids", grids }, { "inventories", inventories }, { "inventoriesFixed", fixedCount }, { "overfills", overfills }, { "definitionUnknown", unknown }, { "gridsWithFindings", rows.Count } } },
                { "grids", rows }, { "scanMs", started.Elapsed.TotalMilliseconds }, { "settingsRevision", BlockRefresh.Current.Revision },
            };
            if (leaseFailed > 0) result["concealLeaseFailed"] = leaseFailed;
            result["outcome"] = apply ? "applied" : "previewed";
            _log("refresh-sweep", new[] { "mode", apply ? "apply" : "preview", "grids", grids.ToString(CultureInfo.InvariantCulture), "fixed", fixedCount.ToString(CultureInfo.InvariantCulture), "overfills", overfills.ToString(CultureInfo.InvariantCulture) });
        }

        // ------------------------------------------------------------------
        // Lab ops
        // ------------------------------------------------------------------

        /// <summary>
        /// Is the resolver right? Copy the group, clear every saved capacity (so Keen
        /// builds each inventory from its definition alone), create the grids without
        /// adding them, and compare Keen's capacity with the resolver's, block by block.
        /// </summary>
        private IEnumerator RefreshResolverCheck(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            long root;
            List<IMyCubeGrid> group = long.TryParse(Vault.Str(command, "entityId"), out root) ? Group(root, GridLinkTypeEnum.Mechanical) : null;
            if (group == null) { Refuse(result, "grid-missing", "entityId"); yield break; }
            var builders = new List<MyObjectBuilder_EntityBase>();
            foreach (IMyCubeGrid grid in group)
            {
                var builder = (MyObjectBuilder_CubeGrid)grid.GetObjectBuilder(true);
                // A freshly welded block has no saved inventory at all: take the inventory
                // out of the builder, so the block's Init (or its container definition)
                // builds it from the definition. (Clearing only the saved Volume is not
                // the same: Keen then rebuilds the saved component with no limit, which
                // run refresh01 showed for reactors, refineries, assemblers and tanks.)
                foreach (MyObjectBuilder_CubeBlock block in builder.CubeBlocks) BlockRefresh.StripInventories(block);

                builders.Add(builder);
            }

            MyAPIGateway.Entities.RemapObjectBuilderCollection(builders);
            var byType = new Dictionary<string, Dictionary<string, object>>(StringComparer.Ordinal);
            int matched = 0, mismatched = 0, unknown = 0;
            foreach (MyObjectBuilder_EntityBase b in builders)
            {
                IMyEntity entity = MyAPIGateway.Entities.CreateFromObjectBuilder(b);
                var grid = entity as MyCubeGrid;
                if (grid == null) continue;
                try
                {
                    foreach (MyCubeBlock block in grid.GetFatBlocks())
                    {
                        if (block == null || !block.HasInventory) continue;
                        string id = BlockRefresh.BlockId(block.BlockDefinition.Id);
                        RefreshPlanner.Capacity capacity = BlockRefresh.DefinitionCapacity(block.BlockDefinition, null, grid.GridSize);
                        for (int i = 0; i < block.InventoryCount; i++)
                        {
                            MyInventory inventory = block.GetInventory(i);
                            if (inventory == null) continue;
                            double volume, mass;
                            long items;
                            BlockRefresh.Raw(inventory, out volume, out mass, out items);
                            string verdict;
                            if (capacity == null)
                            {
                                verdict = "resolver-unknown";
                                unknown++;
                            }
                            else if (RefreshPlanner.Same(volume, capacity.Volume) && RefreshPlanner.Same(mass, capacity.Mass) && (items == capacity.Items || (items >= int.MaxValue && capacity.Items >= int.MaxValue)))
                            {
                                verdict = "match";
                                matched++;
                            }
                            else
                            {
                                verdict = "mismatch";
                                mismatched++;
                            }

                            string key = id + "#" + i;
                            if (!byType.ContainsKey(key))
                            {
                                byType[key] = new Dictionary<string, object>
                                {
                                    { "block", id }, { "inventory", i }, { "verdict", verdict },
                                    { "keen", new Dictionary<string, object> { { "volume", RefreshPlanner.Num(volume) }, { "mass", RefreshPlanner.Num(mass) }, { "items", items >= int.MaxValue ? null : (object)items } } },
                                    { "resolver", capacity == null ? null : new Dictionary<string, object> { { "volume", RefreshPlanner.Num(capacity.Volume) }, { "mass", RefreshPlanner.Num(capacity.Mass) }, { "items", capacity.Items >= int.MaxValue ? null : (object)capacity.Items } } },
                                    { "count", 0 },
                                };
                            }

                            byType[key]["count"] = (int)byType[key]["count"] + 1;
                        }
                    }
                }
                finally
                {
                    grid.Close();
                }

                yield return null;
            }

            result["inventories"] = new Dictionary<string, object> { { "match", matched }, { "mismatch", mismatched }, { "resolverUnknown", unknown } };
            result["types"] = new List<object>(byType.Values);
            result["outcome"] = mismatched == 0 ? "ok" : "mismatch";
        }

        /// <summary>
        /// The modded definition: grow the inventory definitions of the blocks on the
        /// group by <c>grow</c>, and shrink the one whose contents are largest to
        /// <c>shrink</c> of its contents (so its saved items no longer fit). In memory
        /// only; the world files and the Keen install are not touched.
        /// </summary>
        /// <summary>
        /// Find a COMPATIBLE swap for a block type on the group (same type, grid size, size
        /// and mount points, the target public) and install <c>settings</c> with that one
        /// rule added. Blocks with an inventory are tried first. Swaps then rewrite every
        /// later spawn whose source the rule covers (not fix-ship, restore, transfer).
        /// </summary>
        private IEnumerator RefreshLabSwap(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            long root;
            List<IMyCubeGrid> group = long.TryParse(Vault.Str(command, "entityId"), out root) ? Group(root, GridLinkTypeEnum.Mechanical) : null;
            var given = command.ContainsKey("settings") ? command["settings"] as Dictionary<string, object> : null;
            if (group == null || given == null) { Refuse(result, "grid-missing", "entityId and settings"); yield break; }
            Dictionary<string, RefreshPlanner.BlockInfo> catalog = BlockRefresh.Catalog(null);
            var withInventory = new List<string>();
            var others = new List<string>();
            foreach (IMyCubeGrid g in group)
            {
                foreach (Sandbox.Game.Entities.Cube.MySlimBlock slim in ((MyCubeGrid)g).GetBlocks())
                {
                    string id = RefreshPlanner.NormalizeId(BlockRefresh.BlockId(slim.BlockDefinition.Id));
                    bool inv = slim.FatBlock != null && slim.FatBlock.HasInventory;
                    if (withInventory.Contains(id) || others.Contains(id)) continue;
                    (inv ? withInventory : others).Add(id);
                }
            }

            string from = null, to = null;
            var tried = new List<string>(withInventory);
            tried.AddRange(others);
            foreach (string id in tried)
            {
                RefreshPlanner.BlockInfo a;
                if (!catalog.TryGetValue(id, out a)) continue;
                foreach (KeyValuePair<string, RefreshPlanner.BlockInfo> pair in catalog)
                {
                    RefreshPlanner.BlockInfo b = pair.Value;
                    if (pair.Key == id || !b.Public || b.TypeId != a.TypeId || b.CubeSize != a.CubeSize || b.MountKey != a.MountKey) continue;
                    if (b.Size == null || a.Size == null || b.Size.Length != 3 || b.Size[0] != a.Size[0] || b.Size[1] != a.Size[1] || b.Size[2] != a.Size[2]) continue;
                    from = a.Id; to = b.Id;
                    break;
                }

                if (from != null) break;
            }

            if (from == null) { Refuse(result, "no-compatible-swap", tried.Count + " block types tried"); yield break; }
            var refused = new List<string>();
            RefreshPlanner.Settings settings = RefreshPlanner.Settings.From(given, refused);
            settings.Swaps.Add(new RefreshPlanner.SwapRule { From = from, To = to });
            List<Dictionary<string, object>> verdicts = BlockRefresh.Install(settings, catalog);
            result["from"] = from;
            result["to"] = to;
            result["inventory"] = withInventory.Contains(RefreshPlanner.NormalizeId(from));
            result["swaps"] = verdicts;
            result["refused"] = refused;
            result["outcome"] = "installed";
        }

        private IEnumerator RefreshLabMod(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            long root;
            List<IMyCubeGrid> group = long.TryParse(Vault.Str(command, "entityId"), out root) ? Group(root, GridLinkTypeEnum.Mechanical) : null;
            if (group == null) { Refuse(result, "grid-missing", "entityId"); yield break; }
            double grow = TerrainPlanner.Clamp(TerrainPlanner.Num(command, "grow", 2), 1.01, 100);
            double shrink = TerrainPlanner.Clamp(TerrainPlanner.Num(command, "shrink", 0.5), 0.01, 0.99);
            var definitions = new Dictionary<string, MyCubeBlockDefinition>(StringComparer.Ordinal);
            var fullest = new Dictionary<string, double>(StringComparer.Ordinal);
            foreach (IMyCubeGrid g in group)
            {
                foreach (MyCubeBlock block in ((MyCubeGrid)g).GetFatBlocks())
                {
                    if (block == null || !block.HasInventory) continue;
                    string id = BlockRefresh.BlockId(block.BlockDefinition.Id);
                    definitions[id] = block.BlockDefinition;
                    double most;
                    fullest.TryGetValue(id, out most);
                    for (int i = 0; i < block.InventoryCount; i++)
                    {
                        MyInventory inventory = block.GetInventory(i);
                        if (inventory != null) most = Math.Max(most, (double)inventory.CurrentVolume);
                    }

                    fullest[id] = most;
                }
            }

            string shrunk = null;
            double shrunkContent = 0;
            foreach (KeyValuePair<string, double> pair in fullest)
            {
                // Only a type the resolver understands and a component-free definition.
                if (pair.Value > shrunkContent && ScaleTarget(definitions[pair.Key]) != null)
                {
                    shrunk = pair.Key;
                    shrunkContent = pair.Value;
                }
            }

            var changes = new List<object>();
            foreach (KeyValuePair<string, MyCubeBlockDefinition> pair in definitions)
            {
                RefreshPlanner.Capacity before = BlockRefresh.DefinitionCapacity(pair.Value, null, MyDefinitionManager.Static.GetCubeSize(pair.Value.CubeSize));
                if (before == null) continue;
                double target = pair.Key == shrunk
                    ? Math.Max(0.0001, shrunkContent * shrink / Math.Max(0.0001, MySessionMultiplier()))
                    : before.Volume * grow;
                string how = SetDefinitionVolume(pair.Value, target);
                if (how == null) continue;
                RefreshPlanner.Capacity after = BlockRefresh.DefinitionCapacity(pair.Value, null, MyDefinitionManager.Static.GetCubeSize(pair.Value.CubeSize));
                changes.Add(new Dictionary<string, object>
                {
                    { "block", pair.Key }, { "how", how }, { "from", RefreshPlanner.Num(before.Volume) }, { "to", after == null ? null : RefreshPlanner.Num(after.Volume) },
                    { "role", pair.Key == shrunk ? "shrunk-below-contents" : "grown" }, { "largestContentM3", RefreshPlanner.Num(fullest[pair.Key]) },
                });
            }

            result["changes"] = changes;
            result["shrunk"] = shrunk;
            result["outcome"] = changes.Count > 0 ? "ok" : "nothing-changed";
            yield break;
        }

        private static double MySessionMultiplier()
        {
            return Sandbox.Game.World.MySession.Static != null ? Sandbox.Game.World.MySession.Static.BlocksInventorySizeMultiplier : 1.0;
        }

        private static string ScaleTarget(MyCubeBlockDefinition definition)
        {
            MyContainerDefinition container;
            if (MyComponentContainerExtension.TryGetContainerDefinition(definition.Id.TypeId, definition.Id.SubtypeId, out container) && container != null && container.DefaultComponents != null)
            {
                foreach (MyContainerDefinition.DefaultComponent component in container.DefaultComponents)
                {
                    if (component.BuilderType == typeof(MyObjectBuilder_Inventory)) return "component";
                }
            }

            if (definition.GetType().GetField("InventoryMaxVolume") != null) return "InventoryMaxVolume";
            if (definition.GetType().GetField("InventorySize") != null) return "InventorySize";
            return null;
        }

        /// <summary>Set the definition's inventory volume (remembered, so the lab can undo it).</summary>
        private static string SetDefinitionVolume(MyCubeBlockDefinition definition, double volume)
        {
            string how = ScaleTarget(definition);
            if (how == "component")
            {
                MyContainerDefinition container;
                MyComponentContainerExtension.TryGetContainerDefinition(definition.Id.TypeId, definition.Id.SubtypeId, out container);
                foreach (MyContainerDefinition.DefaultComponent component in container.DefaultComponents)
                {
                    if (component.BuilderType != typeof(MyObjectBuilder_Inventory)) continue;
                    MyComponentDefinitionBase componentDefinition;
                    MyVRageHash(component, definition, out componentDefinition);
                    var inventory = componentDefinition as MyInventoryComponentDefinition;
                    if (inventory == null) return null;
                    float old = inventory.Volume;
                    _labUndo.Add(delegate { inventory.Volume = old; });
                    inventory.Volume = (float)volume;
                    return how;
                }

                return null;
            }

            if (how == "InventoryMaxVolume")
            {
                System.Reflection.FieldInfo field = definition.GetType().GetField("InventoryMaxVolume");
                object old = field.GetValue(definition);
                _labUndo.Add(delegate { field.SetValue(definition, old); });
                field.SetValue(definition, (float)volume);
                return how;
            }

            if (how == "InventorySize")
            {
                System.Reflection.FieldInfo field = definition.GetType().GetField("InventorySize");
                var size = (Vector3)field.GetValue(definition);
                object old = size;
                double scale = Math.Pow(volume / Math.Max(1e-9, size.Volume), 1.0 / 3.0);
                _labUndo.Add(delegate { field.SetValue(definition, old); });
                field.SetValue(definition, size * (float)scale);
                return how;
            }

            return null;
        }

        private static void MyVRageHash(MyContainerDefinition.DefaultComponent component, MyCubeBlockDefinition definition, out MyComponentDefinitionBase componentDefinition)
        {
            VRage.Utils.MyStringHash subtype = component.SubtypeId.HasValue ? component.SubtypeId.Value : definition.Id.SubtypeId;
            MyComponentContainerExtension.TryGetComponentDefinition(component.BuilderType, subtype, out componentDefinition);
        }

        /// <summary>
        /// Spawn a copy of a live group the way MES and Keen's prefab spawner do it:
        /// object builders, remapped ids, CreateFromObjectBuilderParallel (block init on a
        /// worker thread). Untagged unless <c>tag</c> is given, so the hook classifies it.
        /// </summary>
        private IEnumerator RefreshSpawnCopy(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            long root;
            string rootText = Vault.Str(command, "entityId");
            string fromSpawn = Vault.Str(command, "fromSpawn");
            if (fromSpawn != null && _labSpawns.ContainsKey(fromSpawn)) rootText = (string)((List<object>)_labSpawns[fromSpawn])[0];
            List<IMyCubeGrid> group = long.TryParse(rootText, out root) ? Group(root, GridLinkTypeEnum.Mechanical) : null;
            if (group == null) { Refuse(result, "grid-missing", "entityId or fromSpawn"); yield break; }
            string name = Vault.Str(command, "name") ?? "copy";
            double offset = TerrainPlanner.Num(command, "offsetM", 400);
            string tag = Vault.Str(command, "tag");
            var builders = new List<MyObjectBuilder_EntityBase>();
            var oldIds = new List<long>();
            Vector3D delta = Vector3D.Zero;
            foreach (IMyCubeGrid grid in group)
            {
                if (delta == Vector3D.Zero) delta = new Vector3D(grid.WorldAABB.Size.X + offset, 0, 0);
                var builder = (MyObjectBuilder_CubeGrid)grid.GetObjectBuilder(true);
                oldIds.Add(builder.EntityId);
                builder.LinearVelocity = Vector3.Zero;
                builder.AngularVelocity = Vector3.Zero;
                builder.IsNpcSpawnedGrid = Vault.Bool(command, "npc");
                if (builder.PositionAndOrientation.HasValue)
                {
                    VRage.MyPositionAndOrientation pose = builder.PositionAndOrientation.Value;
                    pose.Position = (Vector3D)pose.Position + delta;
                    builder.PositionAndOrientation = pose;
                }

                builders.Add(builder);
            }

            MyAPIGateway.Entities.RemapObjectBuilderCollection(builders);
            if (tag != null) foreach (MyObjectBuilder_EntityBase b in builders) BlockRefresh.Tag(b, tag);
            // applySlot: call heimdall.refresh.apply.v1 from the AppDomain exactly as L7's Fix
            // ship does (after remap, before the add), so the Init hook's second pass is live.
            string applySlot = Vault.Str(command, "applySlot");
            if (applySlot != null)
            {
                var apply = AppDomain.CurrentDomain.GetData(BlockRefresh.ApplySlot) as Func<object, string, IDictionary<string, object>>;
                if (apply == null) { Refuse(result, "slot-missing", BlockRefresh.ApplySlot); yield break; }
                var applied = new List<object>();
                foreach (MyObjectBuilder_EntityBase b in builders) applied.Add(new Dictionary<string, object>(apply(b, applySlot)));
                result["applied"] = applied;
            }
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

            // Rotor and piston tops attach to their bases a few frames after the add.
            int settle = (int)TerrainPlanner.Clamp(TerrainPlanner.Num(command, "settleFrames", 300), 0, 1800);
            for (int i = 0; i < settle; i++) yield return null;
            var ids = new List<object>();
            foreach (MyObjectBuilder_EntityBase b in builders) ids.Add(Id(b.EntityId));
            _labSpawns[name] = ids;
            int added = 0;
            foreach (bool d in done) if (d) added++;
            result["spawned"] = ids;
            result["grids"] = builders.Count;
            result["added"] = added;
            result["frames"] = frames;
            result["outcome"] = added == builders.Count ? "ok" : "partial";
        }

        /// <summary>Per inventory: Keen's live capacity (raw), its item count and an item
        /// total; per group: grids and whether they are still one mechanical group.</summary>
        private IEnumerator RefreshInspect(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            var ids = new List<long>();
            string spawn = Vault.Str(command, "spawn");
            if (spawn != null && _labSpawns.ContainsKey(spawn))
            {
                foreach (object o in (List<object>)_labSpawns[spawn]) ids.Add(long.Parse((string)o, CultureInfo.InvariantCulture));
            }
            else
            {
                long root;
                List<IMyCubeGrid> group = long.TryParse(Vault.Str(command, "entityId"), out root) ? Group(root, GridLinkTypeEnum.Mechanical) : null;
                if (group != null) foreach (IMyCubeGrid g in group) ids.Add(g.EntityId);
            }

            if (ids.Count == 0) { Refuse(result, "grid-missing", "spawn or entityId"); yield break; }
            var inventories = new List<object>();
            var groups = new HashSet<string>(StringComparer.Ordinal);
            long blocks = 0;
            int live = 0;
            foreach (long id in ids)
            {
                IMyEntity entity;
                if (!MyAPIGateway.Entities.TryGetEntityById(id, out entity) || !(entity is MyCubeGrid)) continue;
                var grid = (MyCubeGrid)entity;
                live++;
                blocks += grid.BlocksCount;
                var members = new List<IMyCubeGrid>();
                MyAPIGateway.GridGroups.GetGroup(grid, GridLinkTypeEnum.Mechanical, members);
                var memberIds = new List<long>();
                foreach (IMyCubeGrid m in members) memberIds.Add(m.EntityId);
                memberIds.Sort();
                groups.Add(string.Join(",", memberIds.ConvertAll(x => x.ToString(CultureInfo.InvariantCulture)).ToArray()));
                foreach (MyCubeBlock block in grid.GetFatBlocks())
                {
                    if (block == null || !block.HasInventory) continue;
                    for (int i = 0; i < block.InventoryCount; i++)
                    {
                        MyInventory inventory = block.GetInventory(i);
                        if (inventory == null) continue;
                        double volume, mass;
                        long items;
                        BlockRefresh.Raw(inventory, out volume, out mass, out items);
                        long raw = 0;
                        foreach (VRage.Game.ModAPI.Ingame.MyInventoryItem item in GetItems(inventory)) raw += item.Amount.RawValue;
                        inventories.Add(new Dictionary<string, object>
                        {
                            { "block", BlockRefresh.BlockId(block.BlockDefinition.Id) }, { "at", new[] { block.Position.X, block.Position.Y, block.Position.Z } }, { "inventory", i },
                            { "volume", RefreshPlanner.Num(volume) }, { "contentM3", Math.Round((double)inventory.CurrentVolume, 6) }, { "entries", inventory.ItemCount }, { "rawAmount", raw },
                        });
                    }
                }
            }

            result["grids"] = live;
            result["blocks"] = blocks;
            result["mechanicalGroups"] = groups.Count;
            result["inventories"] = inventories;
            result["outcome"] = live == ids.Count ? "ok" : "grid-missing";
            yield break;
        }

        private static List<VRage.Game.ModAPI.Ingame.MyInventoryItem> GetItems(MyInventory inventory)
        {
            var items = new List<VRage.Game.ModAPI.Ingame.MyInventoryItem>();
            ((VRage.Game.ModAPI.Ingame.IMyInventory)inventory).GetItems(items);
            return items;
        }

        /// <summary>Lab: close the grids of earlier spawns (a restore refuses while copies exist).</summary>
        private IEnumerator RefreshLabClose(Dictionary<string, object> command, Dictionary<string, object> result)
        {
            int closed = 0;
            foreach (object name in command.ContainsKey("spawns") && command["spawns"] is System.Collections.IEnumerable ? (System.Collections.IEnumerable)command["spawns"] : new object[0])
            {
                string key = Convert.ToString(name, CultureInfo.InvariantCulture);
                if (!_labSpawns.ContainsKey(key)) continue;
                foreach (object o in (List<object>)_labSpawns[key])
                {
                    IMyEntity entity;
                    if (MyAPIGateway.Entities.TryGetEntityById(long.Parse((string)o, CultureInfo.InvariantCulture), out entity) && !entity.MarkedForClose)
                    {
                        entity.Close();
                        closed++;
                    }
                }
            }

            for (int i = 0; i < CloseWaitFrames / 10; i++) yield return null;
            result["closed"] = closed;
            result["outcome"] = "ok";
        }

        /// <summary>Undo the lab's definition changes (end of the lab run).</summary>
        private IEnumerator RefreshLabUndo(Dictionary<string, object> result)
        {
            for (int i = _labUndo.Count - 1; i >= 0; i--) _labUndo[i]();
            result["undone"] = _labUndo.Count;
            _labUndo.Clear();
            result["outcome"] = "ok";
            yield break;
        }
    }
}
